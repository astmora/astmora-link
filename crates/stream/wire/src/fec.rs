//! GF(256) Reed-Solomon 前向纠错，基于 reed-solomon-erasure。
//! M0 策略：每帧单分组——k = 该帧数据分片数，m = 可配置校验数（默认 8）。
//! k + m ≤ 255。分组内分片等长（由 video 层补零对齐）。

use crate::WireError;
use reed_solomon_erasure::galois_8::ReedSolomon;
use std::collections::VecDeque;

const ENCODE_CACHE_CAPACITY: usize = 16;

pub struct FecCodec {
    cached: VecDeque<(usize, usize, ReedSolomon)>,
    // Keep recovery on one stable shape so encoder-cache churn cannot evict it.
    // reed-solomon-erasure also creates an empty recovery cache in each encoder.
    decoder: Option<(usize, usize, ReedSolomon)>,
}

impl FecCodec {
    pub fn new() -> Self {
        Self {
            cached: VecDeque::with_capacity(ENCODE_CACHE_CAPACITY),
            decoder: None,
        }
    }

    fn create_rs(k: usize, m: usize) -> Result<ReedSolomon, WireError> {
        if k == 0 || k > 255 || m == 0 || m > 255 - k {
            return Err(WireError::FecInvalid("k/m 越界 (需 0 < k, m; k+m ≤ 255)"));
        }
        ReedSolomon::new(k, m).map_err(|_| WireError::FecInvalid("构造失败"))
    }

    fn rs(&mut self, k: usize, m: usize) -> Result<&ReedSolomon, WireError> {
        let entry = if let Some(index) = self.cached.iter().position(|(a, b, _)| *a == k && *b == m)
        {
            self.cached.remove(index).expect("cached encode shape")
        } else {
            let rs = Self::create_rs(k, m)?;
            if self.cached.len() == ENCODE_CACHE_CAPACITY {
                self.cached.pop_front();
            }
            (k, m, rs)
        };
        self.cached.push_back(entry);
        Ok(&self.cached.back().expect("cached encode shape").2)
    }

    fn recovery_rs(&mut self, k: usize, m: usize) -> Result<&ReedSolomon, WireError> {
        if !matches!(&self.decoder, Some((a, b, _)) if *a == k && *b == m) {
            self.decoder = Some((k, m, Self::create_rs(k, m)?));
        }
        Ok(&self.decoder.as_ref().expect("cached recovery shape").2)
    }

    /// 输入 k 个等长数据分片，输出 m 个校验分片。
    pub fn encode(&mut self, data: &[Vec<u8>], m: usize) -> Result<Vec<Vec<u8>>, WireError> {
        self.encode_inner(data, m)
    }

    /// 借用等长数据分片，避免编码前复制完整 AU。
    pub fn encode_slices(&mut self, data: &[&[u8]], m: usize) -> Result<Vec<Vec<u8>>, WireError> {
        let mut parity = Vec::new();
        self.encode_slices_into(data, m, &mut parity)?;
        parity.truncate(m);
        Ok(parity)
    }

    /// Encode into retained parity buffers. Slots beyond `m` stay available for reuse.
    pub fn encode_slices_into(
        &mut self,
        data: &[&[u8]],
        m: usize,
        parity: &mut Vec<Vec<u8>>,
    ) -> Result<(), WireError> {
        if m == 0 {
            return Ok(());
        }
        let k = data.len();
        if k == 0 || k > 255 || m > 255 - k {
            return Err(WireError::FecInvalid("分组越界"));
        }
        let len = data.first().map(|d| d.len()).unwrap_or(0);
        if len == 0 || data.iter().any(|d| d.len() != len) {
            return Err(WireError::FecInvalid("数据分片为空或不等长"));
        }
        let rs = self.rs(k, m)?;
        let slots = m.max(parity.len());
        parity.resize_with(slots, Vec::new);
        for shard in &mut parity[..m] {
            shard.resize(len, 0);
        }
        rs.encode_sep(data, &mut parity[..m])
            .map_err(|_| WireError::FecInvalid("编码失败"))
    }

    fn encode_inner<T: AsRef<[u8]>>(
        &mut self,
        data: &[T],
        m: usize,
    ) -> Result<Vec<Vec<u8>>, WireError> {
        if m == 0 {
            return Ok(Vec::new());
        }
        let k = data.len();
        if k == 0 || k > 255 || m > 255 - k {
            return Err(WireError::FecInvalid("分组越界"));
        }
        let len = data.first().map(|d| d.as_ref().len()).unwrap_or(0);
        if len == 0 || data.iter().any(|d| d.as_ref().len() != len) {
            return Err(WireError::FecInvalid("数据分片为空或不等长"));
        }
        let rs = self.rs(k, m)?;
        let mut parity: Vec<Vec<u8>> = (0..m).map(|_| vec![0u8; len]).collect();
        rs.encode_sep(data, &mut parity)
            .map_err(|_| WireError::FecInvalid("编码失败"))?;
        Ok(parity)
    }

    /// pieces 长度 = k + m；丢失位为 None。存活数 ≥ k 时重建数据分片。
    /// 返回前 k 个分片（重建后），分片保持等长（尾部补零由调用方按需裁剪）。
    pub fn recover(
        &mut self,
        mut pieces: Vec<Option<Vec<u8>>>,
        k: usize,
        m: usize,
    ) -> Result<Vec<Vec<u8>>, WireError> {
        if m == 0 {
            return Ok(pieces
                .into_iter()
                .map(|s| s.expect("无 FEC 时不应有缺失"))
                .collect());
        }
        if k == 0 || k > 255 || m > 255 - k {
            return Err(WireError::FecInvalid("分组越界"));
        }
        if pieces.len() != k + m {
            return Err(WireError::FecInvalid("分组长度不符"));
        }
        let len = pieces.iter().flatten().map(|s| s.len()).max().unwrap_or(0);
        // 已存活的分片补齐到分组等长（编码时同规则）
        for p in pieces.iter_mut().flatten() {
            p.resize(len, 0);
        }
        let present = pieces.iter().filter(|p| p.is_some()).count();
        if present < k {
            return Err(WireError::FecInvalid("存活分片不足 k"));
        }
        let rs = self.recovery_rs(k, m)?;
        rs.reconstruct_data(&mut pieces)
            .map_err(|_| WireError::FecInvalid("重建失败"))?;
        Ok(pieces
            .into_iter()
            .take(k)
            .map(|s| s.expect("数据位已重建"))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_encode_shapes_keep_both_codecs() {
        let mut fec = FecCodec::new();
        for k in [4, 8, 4, 8] {
            let data = vec![vec![7; 64]; k];
            assert_eq!(fec.encode(&data, 2).unwrap().len(), 2);
        }
        assert_eq!(
            fec.cached.iter().count(),
            2,
            "alternating AU sizes evicted a reusable codec"
        );
    }

    #[test]
    fn encode_cache_is_bounded_lru_and_keys_include_parity() {
        let mut fec = FecCodec::new();
        for k in 1..=ENCODE_CACHE_CAPACITY {
            fec.encode(&vec![vec![7; 16]; k], 2).unwrap();
        }
        fec.encode(&[vec![7; 16]], 2).unwrap();
        fec.encode(&[vec![7; 16]], 3).unwrap();
        assert_eq!(fec.cached.len(), ENCODE_CACHE_CAPACITY);
        assert!(fec.cached.iter().any(|(k, m, _)| (*k, *m) == (1, 2)));
        assert!(!fec.cached.iter().any(|(k, m, _)| (*k, *m) == (2, 2)));
        assert_eq!(fec.cached.back().map(|(k, m, _)| (*k, *m)), Some((1, 3)));
        assert!(fec.decoder.is_none());
    }

    #[test]
    fn separate_parity_matches_reference_and_preserves_data() {
        let mut fec = FecCodec::new();
        for (k, m) in [(1, 8), (2, 1), (7, 8), (16, 32), (32, 8), (223, 32)] {
            let data: Vec<Vec<u8>> = (0..k)
                .map(|i| (0..31).map(|j| ((i * 17 + j * 31) % 251) as u8).collect())
                .collect();
            let original = data.clone();
            let mut reference = data.clone();
            reference.extend((0..m).map(|_| vec![0; 31]));
            ReedSolomon::new(k, m)
                .unwrap()
                .encode(&mut reference)
                .unwrap();
            let parity = fec.encode(&data, m).unwrap();
            assert_eq!(parity, reference[k..]);
            assert_eq!(data, original);
            let mut pieces: Vec<_> = data.into_iter().chain(parity).map(Some).collect();
            for shard in pieces.iter_mut().take(m.min(k)) {
                *shard = None;
            }
            assert_eq!(fec.recover(pieces, k, m).unwrap(), original);
        }
    }

    #[test]
    fn encode_slices_into_reuses_parity_buffers_and_matches_encode() {
        let mut fec = FecCodec::new();
        let mut parity = Vec::new();
        let large: Vec<Vec<u8>> = (0..8)
            .map(|i| (0..128).map(|j| ((i * 19 + j * 7) % 251) as u8).collect())
            .collect();
        let large_slices: Vec<_> = large.iter().map(Vec::as_slice).collect();

        fec.encode_slices_into(&large_slices, 3, &mut parity)
            .unwrap();
        assert_eq!(parity, FecCodec::new().encode(&large, 3).unwrap());
        let storage: Vec<_> = parity
            .iter()
            .map(|shard| (shard.as_ptr(), shard.capacity()))
            .collect();

        let small: Vec<Vec<u8>> = (0..4)
            .map(|i| (0..32).map(|j| ((i * 13 + j * 11) % 251) as u8).collect())
            .collect();
        let small_slices: Vec<_> = small.iter().map(Vec::as_slice).collect();
        fec.encode_slices_into(&small_slices, 2, &mut parity)
            .unwrap();
        assert_eq!(&parity[..2], FecCodec::new().encode(&small, 2).unwrap());
        assert_eq!(parity.len(), 3, "inactive parity slot should stay reusable");

        fec.encode_slices_into(&large_slices, 3, &mut parity)
            .unwrap();
        assert_eq!(parity, FecCodec::new().encode(&large, 3).unwrap());
        assert_eq!(
            parity
                .iter()
                .map(|shard| (shard.as_ptr(), shard.capacity()))
                .collect::<Vec<_>>(),
            storage,
            "parity buffers were reallocated despite returning to a warmed size"
        );
    }

    #[test]
    fn recovery_cache_is_separate_and_keeps_one_shape() {
        let mut fec = FecCodec::new();
        for k in [2, 4, 2] {
            let data = vec![vec![7; 16]; k];
            let mut shards = data.clone();
            shards.extend((0..2).map(|_| vec![0; 16]));
            ReedSolomon::new(k, 2).unwrap().encode(&mut shards).unwrap();
            let mut pieces: Vec<_> = shards.into_iter().map(Some).collect();
            pieces[0] = None;
            assert_eq!(fec.recover(pieces, k, 2).unwrap(), data);
            assert_eq!(fec.decoder.as_ref().map(|(a, b, _)| (*a, *b)), Some((k, 2)));
            assert!(fec.cached.is_empty());
        }
    }

    #[test]
    fn invalid_encode_does_not_evict_good_cache_entries() {
        let mut fec = FecCodec::new();
        fec.encode(&[vec![7; 16]], 2).unwrap();
        for data in [
            vec![],
            vec![vec![]],
            vec![vec![], vec![]],
            vec![vec![0; 16], vec![0; 15]],
        ] {
            assert!(fec.encode(&data, 2).is_err());
        }
        assert!(fec.encode(&[vec![7; 16]], usize::MAX).is_err());
        assert_eq!(fec.cached.len(), 1);
        assert_eq!(fec.cached.front().map(|(k, m, _)| (*k, *m)), Some((1, 2)));
        assert!(fec.encode(&[], 0).unwrap().is_empty());
        assert!(fec.recover(Vec::new(), usize::MAX, 1).is_err());
        assert!(fec.recover(Vec::new(), 255, 1).is_err());
    }

    #[test]
    fn encode_recover_roundtrip() {
        let mut fec = FecCodec::new();
        let data: Vec<Vec<u8>> = (0..10).map(|i| vec![i as u8; 64]).collect();
        let parity = fec.encode(&data, 6).unwrap();
        assert_eq!(parity.len(), 6);

        // 丢 3 片仍可完整恢复
        let mut pieces: Vec<Option<Vec<u8>>> = data.clone().into_iter().map(Some).collect();
        pieces.extend(parity.into_iter().map(Some));
        pieces[2] = None;
        pieces[7] = None;
        pieces[13] = None;
        let recovered = fec.recover(pieces, 10, 6).unwrap();
        assert_eq!(recovered, data);

        // 丢 7 片（> 校验数）失败
        let data2: Vec<Vec<u8>> = (0..10).map(|i| vec![(i + 1) as u8; 32]).collect();
        let parity2 = fec.encode(&data2, 6).unwrap();
        let mut pieces2: Vec<Option<Vec<u8>>> = data2.into_iter().map(Some).collect();
        pieces2.extend(parity2.into_iter().map(Some));
        for i in 0..7 {
            pieces2[i] = None;
        }
        assert!(fec.recover(pieces2, 10, 6).is_err());
    }
}
