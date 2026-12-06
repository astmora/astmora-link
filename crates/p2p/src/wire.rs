//! `PeerLink` v1 outer framing, ChaCha20-Poly1305 AEAD session cipher, and 2048-bit replay window.

use chacha20poly1305::aead::{Aead, AeadInPlace, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce, Tag};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;
use zeroize::Zeroize;

pub const MAGIC_VER: u8 = 0xA2;
pub const HEADER_LEN: usize = 18;
pub const AEAD_TAG_LEN: usize = 16;

#[derive(Debug, Error)]
pub enum P2pError {
    #[error("packet too short")]
    PacketTooShort,
    #[error("invalid wire magic/version: 0x{0:02x}")]
    BadMagic(u8),
    #[error("unknown packet type: {0}")]
    BadPktType(u8),
    #[error("unknown channel id: {0}")]
    BadChannel(u8),
    #[error("AEAD encryption/decryption failed")]
    AeadFailed,
    #[error("replayed or stale packet counter")]
    ReplayedCounter,
    #[error("handshake failed: {0}")]
    Handshake(String),
    #[error("ticket error: {0}")]
    Ticket(#[from] astmora_identity::TicketError),
    #[error("local sovereignty policy denied session: {0}")]
    PolicyDenied(#[from] astmora_identity::PolicyDenyReason),
    #[error("relay error: {0}")]
    Relay(String),
    #[error("stream multiplexer closed")]
    MuxClosed,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("codec error: {0}")]
    Codec(String),
    #[error("connect timed out")]
    Timeout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PktType {
    HandshakeInit = 1,
    HandshakeResp = 2,
    Data = 3,
    Probe = 4,
    ProbeAck = 5,
    RelayBind = 6,
    Close = 7,
}

impl PktType {
    pub fn from_u8(v: u8) -> Result<Self, P2pError> {
        match v {
            1 => Ok(Self::HandshakeInit),
            2 => Ok(Self::HandshakeResp),
            3 => Ok(Self::Data),
            4 => Ok(Self::Probe),
            5 => Ok(Self::ProbeAck),
            6 => Ok(Self::RelayBind),
            7 => Ok(Self::Close),
            other => Err(P2pError::BadPktType(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Channel {
    Control = 0,
    /// Reserved high-priority datagram channel for external single-way reuse (e.g. `astmora-desk`).
    RealtimeExt = 1,
    /// Reliable multi-stream mux (KCP + yamux: Action RPC, SSH/RDP/MySQL/Redis port forwarding, File).
    StreamMux = 2,
    /// Optional L3 TUN IP packets.
    TunIp = 3,
}

impl Channel {
    pub fn from_u8(v: u8) -> Result<Self, P2pError> {
        match v {
            0 => Ok(Self::Control),
            1 => Ok(Self::RealtimeExt),
            2 => Ok(Self::StreamMux),
            3 => Ok(Self::TunIp),
            other => Err(P2pError::BadChannel(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OuterHeader {
    pub pkt_type: PktType,
    pub session_id: u64,
    pub counter: u64,
}

impl OuterHeader {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0] = MAGIC_VER;
        out[1] = self.pkt_type as u8;
        out[2..10].copy_from_slice(&self.session_id.to_be_bytes());
        out[10..18].copy_from_slice(&self.counter.to_be_bytes());
        out
    }

    pub fn decode(packet: &[u8]) -> Result<Self, P2pError> {
        if packet.len() < HEADER_LEN {
            return Err(P2pError::PacketTooShort);
        }
        if packet[0] != MAGIC_VER {
            return Err(P2pError::BadMagic(packet[0]));
        }
        let pkt_type = PktType::from_u8(packet[1])?;
        let session_id = u64::from_be_bytes(packet[2..10].try_into().unwrap());
        let counter = u64::from_be_bytes(packet[10..18].try_into().unwrap());
        Ok(Self {
            pkt_type,
            session_id,
            counter,
        })
    }
}

/// 2048-packet sliding anti-replay window. Counters are checked before AEAD decryption
/// and committed ONLY after AEAD authentication succeeds.
#[derive(Debug, Default)]
pub struct ReplayWindow {
    highest: u64,
    initialized: bool,
    bitmap: [u64; 32],
}

impl ReplayWindow {
    const WINDOW_BITS: u64 = 2048;

    pub fn check(&self, counter: u64) -> bool {
        if !self.initialized {
            return true;
        }
        if counter > self.highest {
            return true;
        }
        let diff = self.highest - counter;
        if diff >= Self::WINDOW_BITS {
            return false;
        }
        let word = (diff / 64) as usize;
        let bit = diff % 64;
        (self.bitmap[word] & (1u64 << bit)) == 0
    }

    pub fn accept(&mut self, counter: u64) {
        if !self.initialized {
            self.initialized = true;
            self.highest = counter;
            self.bitmap[0] = 1;
            return;
        }
        if counter > self.highest {
            let shift = counter - self.highest;
            if shift >= Self::WINDOW_BITS {
                self.bitmap = [0u64; 32];
            } else {
                self.shift_left(shift as usize);
            }
            self.highest = counter;
            self.bitmap[0] |= 1;
        } else {
            let diff = self.highest - counter;
            if diff < Self::WINDOW_BITS {
                let word = (diff / 64) as usize;
                let bit = diff % 64;
                self.bitmap[word] |= 1u64 << bit;
            }
        }
    }

    fn shift_left(&mut self, bits: usize) {
        let word_shift = bits / 64;
        let bit_shift = bits % 64;
        let mut next = [0u64; 32];
        for (i, slot) in next.iter_mut().enumerate().skip(word_shift) {
            let src = i - word_shift;
            *slot |= self.bitmap[src] << bit_shift;
            if bit_shift > 0 && src > 0 {
                *slot |= self.bitmap[src - 1] >> (64 - bit_shift);
            }
        }
        self.bitmap = next;
    }
}

/// Directional AEAD transport cipher bound to a `PeerLink` `session_id`.
pub struct SessionCipher {
    session_id: u64,
    tx_cipher: ChaCha20Poly1305,
    rx_cipher: ChaCha20Poly1305,
    tx_counter: AtomicU64,
    rx_window: Mutex<ReplayWindow>,
}

impl SessionCipher {
    pub fn new(session_id: u64, mut tx_key: [u8; 32], mut rx_key: [u8; 32]) -> Self {
        let tx_cipher = ChaCha20Poly1305::new((&tx_key).into());
        let rx_cipher = ChaCha20Poly1305::new((&rx_key).into());
        tx_key.zeroize();
        rx_key.zeroize();
        Self {
            session_id,
            tx_cipher,
            rx_cipher,
            tx_counter: AtomicU64::new(1),
            rx_window: Mutex::new(ReplayWindow::default()),
        }
    }

    pub fn session_id(&self) -> u64 {
        self.session_id
    }

    pub fn seal(&self, pkt_type: PktType, plaintext: &[u8]) -> Result<Vec<u8>, P2pError> {
        let counter = self.tx_counter.fetch_add(1, Ordering::Relaxed);
        let hdr = OuterHeader {
            pkt_type,
            session_id: self.session_id,
            counter,
        };
        let hdr_bytes = hdr.encode();
        let nonce_bytes = make_nonce(counter);
        let mut out = Vec::with_capacity(HEADER_LEN + plaintext.len() + AEAD_TAG_LEN);
        out.extend_from_slice(&hdr_bytes);
        out.extend_from_slice(plaintext);
        let tag = self
            .tx_cipher
            .encrypt_in_place_detached(
                Nonce::from_slice(&nonce_bytes),
                &hdr_bytes,
                &mut out[HEADER_LEN..],
            )
            .map_err(|_| P2pError::AeadFailed)?;
        out.extend_from_slice(&tag);
        Ok(out)
    }

    pub fn seal_data(&self, channel: Channel, payload: &[u8]) -> Result<Vec<u8>, P2pError> {
        let counter = self.tx_counter.fetch_add(1, Ordering::Relaxed);
        let hdr = OuterHeader {
            pkt_type: PktType::Data,
            session_id: self.session_id,
            counter,
        };
        let hdr_bytes = hdr.encode();
        let nonce_bytes = make_nonce(counter);
        let mut out = Vec::with_capacity(HEADER_LEN + 1 + payload.len() + AEAD_TAG_LEN);
        out.extend_from_slice(&hdr_bytes);
        out.push(channel as u8);
        out.extend_from_slice(payload);
        let tag = self
            .tx_cipher
            .encrypt_in_place_detached(
                Nonce::from_slice(&nonce_bytes),
                &hdr_bytes,
                &mut out[HEADER_LEN..],
            )
            .map_err(|_| P2pError::AeadFailed)?;
        out.extend_from_slice(&tag);
        Ok(out)
    }

    pub fn open(&self, packet: &[u8]) -> Result<(OuterHeader, Vec<u8>), P2pError> {
        if packet.len() < HEADER_LEN + AEAD_TAG_LEN {
            return Err(P2pError::PacketTooShort);
        }
        let hdr = OuterHeader::decode(packet)?;
        if hdr.session_id != self.session_id {
            return Err(P2pError::AeadFailed);
        }
        {
            let guard = self.rx_window.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.check(hdr.counter) {
                return Err(P2pError::ReplayedCounter);
            }
        }
        let nonce_bytes = make_nonce(hdr.counter);
        let pt = self
            .rx_cipher
            .decrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &packet[HEADER_LEN..],
                    aad: &packet[..HEADER_LEN],
                },
            )
            .map_err(|_| P2pError::AeadFailed)?;
        {
            let mut guard = self.rx_window.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.check(hdr.counter) {
                return Err(P2pError::ReplayedCounter);
            }
            guard.accept(hdr.counter);
        }
        Ok((hdr, pt))
    }

    /// Zero-allocation in-place AEAD decryption for owned receive buffers.
    ///
    /// On success:
    /// - For `PktType::Data`, strips the outer header and 1-byte channel prefix in place so `buf`
    ///   holds ONLY the channel payload (ready to move straight into `ext_tx` / `ch2_in_tx` / `tun_tx`),
    ///   and returns `(hdr, Some(channel))` (or `None` if payload was empty or channel invalid).
    /// - For all other packet types (`Probe`, `ProbeAck`, `Close`, etc.), strips the outer header
    ///   in place so `buf` holds the decrypted body and returns `(hdr, None)`.
    pub fn open_payload_in_place(
        &self,
        buf: &mut Vec<u8>,
    ) -> Result<(OuterHeader, Option<Channel>), P2pError> {
        if buf.len() < HEADER_LEN + AEAD_TAG_LEN {
            return Err(P2pError::PacketTooShort);
        }
        let hdr = OuterHeader::decode(buf)?;
        if hdr.session_id != self.session_id {
            return Err(P2pError::AeadFailed);
        }
        {
            let guard = self.rx_window.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.check(hdr.counter) {
                return Err(P2pError::ReplayedCounter);
            }
        }
        let mut hdr_bytes = [0u8; HEADER_LEN];
        hdr_bytes.copy_from_slice(&buf[..HEADER_LEN]);
        let ct_end = buf.len() - AEAD_TAG_LEN;
        let mut tag_bytes = [0u8; AEAD_TAG_LEN];
        tag_bytes.copy_from_slice(&buf[ct_end..]);
        let nonce_bytes = make_nonce(hdr.counter);
        self.rx_cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce_bytes),
                &hdr_bytes,
                &mut buf[HEADER_LEN..ct_end],
                Tag::from_slice(&tag_bytes),
            )
            .map_err(|_| P2pError::AeadFailed)?;
        {
            let mut guard = self.rx_window.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.check(hdr.counter) {
                return Err(P2pError::ReplayedCounter);
            }
            guard.accept(hdr.counter);
        }
        let pt_len = ct_end - HEADER_LEN;
        if hdr.pkt_type == PktType::Data {
            if pt_len == 0 {
                buf.clear();
                return Ok((hdr, None));
            }
            let ch = Channel::from_u8(buf[HEADER_LEN]).ok();
            let payload_len = pt_len - 1;
            buf.copy_within(HEADER_LEN + 1..ct_end, 0);
            buf.truncate(payload_len);
            Ok((hdr, ch))
        } else {
            buf.copy_within(HEADER_LEN..ct_end, 0);
            buf.truncate(pt_len);
            Ok((hdr, None))
        }
    }
}

pub(crate) fn make_nonce(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..12].copy_from_slice(&counter.to_be_bytes());
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_cipher_encrypt_decrypt_aad_and_replay() {
        let k_ab = [0x11u8; 32];
        let k_ba = [0x22u8; 32];
        let a = SessionCipher::new(99, k_ab, k_ba);
        let b = SessionCipher::new(99, k_ba, k_ab);

        let pkt = a.seal_data(Channel::StreamMux, b"hello link").unwrap();
        let (hdr, pt) = b.open(&pkt).unwrap();
        assert_eq!(hdr.pkt_type, PktType::Data);
        assert_eq!(pt[0], Channel::StreamMux as u8);
        assert_eq!(&pt[1..], b"hello link");

        // Exact replay must fail.
        assert!(matches!(b.open(&pkt), Err(P2pError::ReplayedCounter)));

        // Tampered header AAD must fail without advancing replay window.
        let mut pkt2 = a.seal_data(Channel::Control, b"ping").unwrap();
        pkt2[1] = PktType::Probe as u8;
        assert!(matches!(b.open(&pkt2), Err(P2pError::AeadFailed)));
        pkt2[1] = PktType::Data as u8;
        assert!(b.open(&pkt2).is_ok());

        // In-place zero-alloc open strips header + channel byte for Data and header for Probe.
        let mut data_pkt = a.seal_data(Channel::RealtimeExt, b"video-shard-42").unwrap();
        let cap_before = data_pkt.capacity();
        let (dhdr, dch) = b.open_payload_in_place(&mut data_pkt).unwrap();
        assert_eq!(dhdr.pkt_type, PktType::Data);
        assert_eq!(dch, Some(Channel::RealtimeExt));
        assert_eq!(data_pkt.as_slice(), b"video-shard-42");
        assert_eq!(data_pkt.capacity(), cap_before);

        let mut probe_pkt = a.seal(PktType::Probe, br#"{"seq":7}"#).unwrap();
        let (phdr, pch) = b.open_payload_in_place(&mut probe_pkt).unwrap();
        assert_eq!(phdr.pkt_type, PktType::Probe);
        assert_eq!(pch, None);
        assert_eq!(probe_pkt.as_slice(), br#"{"seq":7}"#);
    }
}
