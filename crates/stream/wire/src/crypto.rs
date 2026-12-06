//! 逐包 AES-256-GCM + 64bit 序号滑窗防重放。
//! 布局：`header(12，作 AAD) | ciphertext | tag(16)`；nonce = 会话随机 4B 前缀 + seq(BE u64)。
//! 设计移植自 v1 `video_crypto.rs`（回环位图窗口），密钥从 128 位升到 256 位。
//!
//! M0 妥协：`open` 返回拥有型 Vec（每包一次分配）。零拷贝「原地解密复用接收缓冲」
//! 为已规划优化（v1 的 seal_prefixed_in_place 方案），接入时机见 ADR-000。

use crate::{WireError, HEADER_LEN, TAG_LEN};
use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use rand::RngCore;

/// 防重放窗口宽度（v1 同款 2048）。
const WINDOW: u64 = 2048;
const WORDS: usize = (WINDOW / 64) as usize;

pub enum Mode {
    Plain,
    Aes(AesSession),
}

pub struct AesSession {
    cipher: Aes256Gcm,
    prefix: [u8; 4],
    replay: ReplayWindow,
}

impl AesSession {
    /// 发送侧：随机 nonce 前缀。前缀需经带外（未来 invite/会话建立）同步给接收侧。
    pub fn new(key: [u8; 32]) -> Self {
        let mut prefix = [0u8; 4];
        rand::rngs::OsRng.fill_bytes(&mut prefix);
        Self::with_prefix(key, prefix)
    }

    pub fn with_prefix(key: [u8; 32], prefix: [u8; 4]) -> Self {
        Self {
            cipher: Aes256Gcm::new_from_slice(&key).expect("AES-256 key 长度恒为 32"),
            prefix,
            replay: ReplayWindow::new(),
        }
    }

    pub fn prefix(&self) -> [u8; 4] {
        self.prefix
    }

    /// `out` 已含 12B 头；追加密文与认证标签。AAD = 头 12 字节。
    pub fn seal(&mut self, out: &mut Vec<u8>, seq: &u64, body: &[u8]) {
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&self.prefix);
        nonce[4..].copy_from_slice(&seq.to_be_bytes());
        let ct = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: body,
                    aad: &out[..HEADER_LEN],
                },
            )
            .expect("AES-GCM 加密不失败");
        out.extend_from_slice(&ct);
    }

    /// 校验防重放并解密，返回明文 body。
    pub fn open(&mut self, pkt: &[u8], seq: u64) -> Result<Vec<u8>, WireError> {
        if !self.replay.check_and_insert(seq) {
            return Err(WireError::Replay(seq));
        }
        let ct = &pkt[HEADER_LEN..];
        if ct.len() < TAG_LEN {
            return Err(WireError::CryptoOpen);
        }
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&self.prefix);
        nonce[4..].copy_from_slice(&seq.to_be_bytes());
        self.cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: ct,
                    aad: &pkt[..HEADER_LEN],
                },
            )
            .map_err(|_| WireError::CryptoOpen)
    }
}

pub struct ReplayWindow {
    highest: u64,
    seen: [u64; WORDS],
    primed: bool,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self {
            highest: 0,
            seen: [0; WORDS],
            primed: false,
        }
    }

    /// true = 新序号（接受）；false = 重放/过旧（拒绝）。首见序号任意，此后单调推进。
    pub fn check_and_insert(&mut self, seq: u64) -> bool {
        if !self.primed {
            self.primed = true;
            self.highest = seq;
            self.mark(seq);
            return true;
        }
        let highest = self.highest;
        if seq > highest {
            let advance = (seq - highest).min(WINDOW);
            if advance >= WINDOW {
                self.seen = [0; WORDS];
            } else {
                let words = advance as usize / 64;
                let rem = advance as usize % 64;
                if words > 0 {
                    self.seen.copy_within(words.., 0);
                    for w in &mut self.seen[WORDS - words..] {
                        *w = 0;
                    }
                }
                if rem > 0 {
                    let mut carry = 0u64;
                    for w in self.seen.iter_mut().rev() {
                        let new_carry = *w << (64 - rem);
                        *w = (*w >> rem) | carry;
                        carry = new_carry;
                    }
                }
            }
            self.highest = seq;
            self.mark(seq);
            true
        } else if highest.saturating_sub(seq) >= WINDOW {
            false
        } else {
            let bit = (highest - seq) as usize;
            let (w, b) = (bit / 64, bit % 64);
            if self.seen[w] & (1u64 << b) != 0 {
                false
            } else {
                self.mark(seq);
                true
            }
        }
    }

    fn mark(&mut self, seq: u64) {
        let bit = (self.highest - seq) as usize;
        self.seen[bit / 64] |= 1u64 << (bit % 64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_window_rejects_duplicates_and_stale() {
        let mut w = ReplayWindow::new();
        assert!(w.check_and_insert(100));
        assert!(!w.check_and_insert(100)); // 重放
        assert!(w.check_and_insert(101));
        assert!(w.check_and_insert(50)); // 窗口内首见
        assert!(w.check_and_insert(2)); // 距 highest<2048：窗口内首见，接受
        assert!(!w.check_and_insert(2)); // 重复再拒
        assert!(w.check_and_insert(5000));
        assert!(w.check_and_insert(4999)); // 窗口内首见
        assert!(!w.check_and_insert(4999)); // 重复拒绝
                                            // 窗口覆盖 (highest-2047, highest]：2953 是窗口内首见，2952 出窗
        assert!(w.check_and_insert(2953));
        assert!(!w.check_and_insert(2952));
    }

    #[test]
    fn seal_open_roundtrip_and_replay() {
        let key = [7u8; 32];
        let mut tx = AesSession::new(key);
        let mut rx = AesSession::with_prefix(key, tx.prefix());
        let header = [0xB2u8, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 5];
        let mut pkt = header.to_vec();
        tx.seal(&mut pkt, &5, b"hello mds2");
        assert_eq!(rx.open(&pkt, 5).unwrap(), b"hello mds2");
        // 重放同 seq 拒绝
        assert!(matches!(rx.open(&pkt, 5), Err(WireError::Replay(5))));
        // 篡改密文
        let mut bad = pkt.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xFF;
        assert!(matches!(rx.open(&bad, 6), Err(WireError::CryptoOpen)));
    }
}
