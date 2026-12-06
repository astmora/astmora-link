//! Annex-B H.264 NAL 扫描、SPS/PPS 提取与 Android MediaCodec CSD 补全。

/// 单个 Annex-B NAL 单元（不含起始码）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnnexbNal<'a> {
    pub nal_type: u8,
    pub body: &'a [u8],
}

fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                return Some((i, 3));
            }
            if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                return Some((i, 4));
            }
        }
        i += 1;
    }
    None
}

/// 遍历 Annex-B 码流中的所有 NAL 单元；若数据无起始码则返回空列表。
pub fn iter_annexb_nals(data: &[u8]) -> Vec<AnnexbNal<'_>> {
    let mut nals = Vec::new();
    let Some((first_pos, first_len)) = find_start_code(data, 0) else {
        return nals;
    };
    let mut nal_start = first_pos + first_len;
    loop {
        match find_start_code(data, nal_start) {
            Some((next_pos, next_len)) => {
                if next_pos > nal_start {
                    let body = &data[nal_start..next_pos];
                    nals.push(AnnexbNal {
                        nal_type: body[0] & 0x1f,
                        body,
                    });
                }
                nal_start = next_pos + next_len;
            }
            None => {
                if nal_start < data.len() {
                    let body = &data[nal_start..];
                    nals.push(AnnexbNal {
                        nal_type: body[0] & 0x1f,
                        body,
                    });
                }
                break;
            }
        }
    }
    nals
}

fn push_annexb_nal(out: &mut Vec<u8>, body: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(body);
}

/// 从 Annex-B 帧中提取规范化（`00 00 00 01` 前缀）的 SPS(7) 与 PPS(8)。
pub fn extract_sps_pps(au: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    for nal in iter_annexb_nals(au) {
        if nal.nal_type == 7 && sps.is_none() {
            let mut v = Vec::with_capacity(4 + nal.body.len());
            push_annexb_nal(&mut v, nal.body);
            sps = Some(v);
        } else if nal.nal_type == 8 && pps.is_none() {
            let mut v = Vec::with_capacity(4 + nal.body.len());
            push_annexb_nal(&mut v, nal.body);
            pps = Some(v);
        }
    }
    match (sps, pps) {
        (Some(s), Some(p)) => Some((s, p)),
        _ => None,
    }
}

/// 检查一段 Annex-B 字节流是否同时包含 SPS(7) 与 PPS(8)。
pub fn contains_sps_pps(au: &[u8]) -> bool {
    let mut has_sps = false;
    let mut has_pps = false;
    for nal in iter_annexb_nals(au) {
        if nal.nal_type == 7 {
            has_sps = true;
        } else if nal.nal_type == 8 {
            has_pps = true;
        }
        if has_sps && has_pps {
            return true;
        }
    }
    false
}

/// 将任意含 SPS/PPS 的字节块规范化为连续的 `[00 00 00 01 SPS][00 00 00 01 PPS]`；
/// 若未解析出两者则返回空 Vec 或原样带起始码字节。
pub fn normalize_csd(csd: &[u8]) -> Vec<u8> {
    if let Some((mut sps, pps)) = extract_sps_pps(csd) {
        sps.extend_from_slice(&pps);
        return sps;
    }
    Vec::new()
}

/// 确保发送到网络的关键帧是自包含的 Annex-B AU：
/// - 若 `au` 缺少起始码，补齐 `00 00 00 01`
/// - 若 `is_idr == true` 且 `au` 未同时包含 SPS(7) 与 PPS(8) 且 `csd` 非空，将 `csd` 前置拼接
pub fn prepend_csd_if_needed(csd: &[u8], au: &[u8], is_idr: bool) -> Vec<u8> {
    let has_start = find_start_code(au, 0).is_some_and(|(pos, _)| pos == 0);
    let need_csd = is_idr && !csd.is_empty() && !contains_sps_pps(au);
    let mut out = Vec::with_capacity(
        (if need_csd { csd.len() } else { 0 }) + (if has_start { 0 } else { 4 }) + au.len(),
    );
    if need_csd {
        out.extend_from_slice(csd);
    }
    if !has_start && !au.is_empty() {
        out.extend_from_slice(&[0, 0, 0, 1]);
    }
    out.extend_from_slice(au);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_sps_and_pps_with_3_or_4_byte_start_codes() {
        let stream = [
            0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, // SPS (type 7)
            0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80, // PPS (type 8)
            0, 0, 1, 0x65, 0x88, 0x84, // IDR (type 5)
        ];
        let (sps, pps) = extract_sps_pps(&stream).expect("must extract sps and pps");
        assert_eq!(sps, vec![0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f]);
        assert_eq!(pps, vec![0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        assert!(contains_sps_pps(&stream));
    }

    #[test]
    fn prepends_cached_csd_idempotently_and_adds_missing_start_code() {
        let csd = normalize_csd(&[0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xee]);
        assert_eq!(csd, vec![0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xee]);

        let raw_idr_no_sc = [0x65, 0x88, 0x84];
        let full = prepend_csd_if_needed(&csd, &raw_idr_no_sc, true);
        assert_eq!(
            full,
            vec![0, 0, 0, 1, 0x67, 0x64, 0, 0, 0, 1, 0x68, 0xee, 0, 0, 0, 1, 0x65, 0x88, 0x84]
        );
        // 再次调用应幂等，不重复前置
        let again = prepend_csd_if_needed(&csd, &full, true);
        assert_eq!(again, full);

        // P 帧不前置 CSD
        let p_frame = [0, 0, 0, 1, 0x41, 0x9a];
        assert_eq!(prepend_csd_if_needed(&csd, &p_frame, false), p_frame);
    }
}
