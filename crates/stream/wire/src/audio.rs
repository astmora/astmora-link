//! 系统播放的 PCM。不走 FEC：一个数据报就是一块采样。
//!
//! 包体（解密后），12 字节头 + 交错 s16le：
//! ```text
//! [0..4]   seq           u32 LE   采集序号，回绕
//! [4..8]   rate          u32 LE   每秒采样数
//! [8]      channels      u8
//! [9]      reserved      u8       0
//! [10..12] sample_count  u16 LE   本包每声道帧数
//! [12..]   pcm           s16le 交错
//! ```
//! 192 帧立体声是 768 字节，加上传输头、AES 标签和 IP/UDP 头共 836 字节，可整包穿过 900 MTU 隧道。

use crate::WireError;

pub const AUDIO_HEADER_LEN: usize = 12;
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u8 = 2;
/// 立体声 s16 帧数（4 ms @ 48 kHz）。总包长 < 850 字节以适配 VPN 隧道 900 MTU。
pub const FRAMES_PER_PACKET: usize = 192;
pub const PCM_BYTES: usize = FRAMES_PER_PACKET * (CHANNELS as usize) * 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmPacket<'a> {
    pub seq: u32,
    pub rate: u32,
    pub channels: u8,
    pub pcm: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    /// 过晚的重复包。期望序号不变。
    Drop,
    /// 先写 `silence_packets` 个 [`PCM_BYTES`] 静音，再写本包。
    Play { silence_packets: u32 },
}

pub fn encode(
    seq: u32,
    rate: u32,
    channels: u8,
    pcm: &[u8],
    out: &mut Vec<u8>,
) -> Result<(), WireError> {
    if channels == 0 || rate == 0 {
        return Err(WireError::Audio("采样率或声道为 0"));
    }
    let frame_bytes = channels as usize * 2;
    if pcm.len() % frame_bytes != 0 {
        return Err(WireError::Audio("PCM 长度不是帧的整数倍"));
    }
    let frames = pcm.len() / frame_bytes;
    if frames > u16::MAX as usize {
        return Err(WireError::Audio("单包帧数超过 u16"));
    }
    out.clear();
    out.reserve(AUDIO_HEADER_LEN + pcm.len());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.push(channels);
    out.push(0);
    out.extend_from_slice(&(frames as u16).to_le_bytes());
    out.extend_from_slice(pcm);
    Ok(())
}

pub fn decode(body: &[u8]) -> Result<PcmPacket<'_>, WireError> {
    if body.len() < AUDIO_HEADER_LEN {
        return Err(WireError::TooShort(body.len()));
    }
    let seq = u32::from_le_bytes(body[0..4].try_into().unwrap());
    let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
    let channels = body[8];
    if channels == 0 || rate == 0 {
        return Err(WireError::Audio("采样率或声道为 0"));
    }
    let frames = u16::from_le_bytes(body[10..12].try_into().unwrap()) as usize;
    let expect = AUDIO_HEADER_LEN + frames * channels as usize * 2;
    if body.len() != expect {
        return Err(WireError::Audio("PCM 长度与帧数不符"));
    }
    Ok(PcmPacket {
        seq,
        rate,
        channels,
        pcm: &body[AUDIO_HEADER_LEN..],
    })
}

/// 小缺口补短静音，大缺口或会话重开直接跟上，稍晚的重复包丢掉。
pub fn pace(expected: Option<u32>, seq: u32) -> (Pace, Option<u32>) {
    let Some(expected) = expected else {
        return (Pace::Play { silence_packets: 0 }, Some(seq.wrapping_add(1)));
    };
    let ahead = seq.wrapping_sub(expected);
    if ahead == 0 {
        return (Pace::Play { silence_packets: 0 }, Some(seq.wrapping_add(1)));
    }
    if ahead <= 4 {
        return (
            Pace::Play {
                silence_packets: ahead,
            },
            Some(seq.wrapping_add(1)),
        );
    }
    let behind = expected.wrapping_sub(seq);
    if behind <= 4 {
        return (Pace::Drop, Some(expected));
    }
    (Pace::Play { silence_packets: 0 }, Some(seq.wrapping_add(1)))
}

/// 播放设备名像虚拟声卡时，环回优先用它，否则用系统默认播放设备。
pub fn prefers_virtual_endpoint(name: &str) -> bool {
    let lower = name.to_lowercase();
    [
        "virtual",
        "vb-audio",
        "vb-cable",
        "voicemeeter",
        "cable",
        "steam streaming",
        "虚拟",
    ]
    .iter()
    .any(|key| lower.contains(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, Opener, Sealer};

    fn tone() -> Vec<u8> {
        (0..PCM_BYTES as u16).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn round_trip_fixed_packet() {
        let pcm = tone();
        let mut body = Vec::new();
        encode(7, SAMPLE_RATE, CHANNELS, &pcm, &mut body).unwrap();
        assert_eq!(body.len(), AUDIO_HEADER_LEN + PCM_BYTES);
        let packet = decode(&body).unwrap();
        assert_eq!(packet.seq, 7);
        assert_eq!(packet.rate, SAMPLE_RATE);
        assert_eq!(packet.channels, CHANNELS);
        assert_eq!(packet.pcm, pcm.as_slice());
    }

    #[test]
    fn rejects_truncated_and_padded() {
        let mut body = Vec::new();
        encode(1, SAMPLE_RATE, CHANNELS, &tone(), &mut body).unwrap();
        assert!(decode(&body[..AUDIO_HEADER_LEN - 1]).is_err());
        body.pop();
        assert!(decode(&body).is_err());
    }

    #[test]
    fn sealed_audio_is_not_video() {
        let pcm = tone();
        let mut body = Vec::new();
        encode(3, SAMPLE_RATE, CHANNELS, &pcm, &mut body).unwrap();
        let mut sealer = Sealer::plain();
        let mut pkt = Vec::new();
        sealer.seal(Kind::Audio, &body, &mut pkt);
        let (kind, got) = Opener::plain().open(&pkt).unwrap();
        assert_eq!(kind, Kind::Audio);
        assert_eq!(decode(&got).unwrap().pcm, pcm.as_slice());
    }

    #[test]
    fn pace_covers_loss_restart_and_duplicates() {
        assert_eq!(pace(None, 4), (Pace::Play { silence_packets: 0 }, Some(5)));
        assert_eq!(
            pace(Some(10), 10),
            (Pace::Play { silence_packets: 0 }, Some(11))
        );
        assert_eq!(
            pace(Some(10), 12),
            (Pace::Play { silence_packets: 2 }, Some(13))
        );
        assert_eq!(pace(Some(10), 8), (Pace::Drop, Some(10)));
        assert_eq!(
            pace(Some(50_000), 0),
            (Pace::Play { silence_packets: 0 }, Some(1))
        );
        assert_eq!(
            pace(Some(u32::MAX), 0),
            (Pace::Play { silence_packets: 1 }, Some(1))
        );
    }

    #[test]
    fn virtual_endpoint_names() {
        assert!(prefers_virtual_endpoint(
            "CABLE Output (VB-Audio Virtual Cable)"
        ));
        assert!(prefers_virtual_endpoint("VoiceMeeter Input"));
        assert!(prefers_virtual_endpoint("Steam Streaming Speakers"));
        assert!(prefers_virtual_endpoint("虚拟声卡"));
        assert!(!prefers_virtual_endpoint("扬声器 (Khadas Mind Dock Audio)"));
        assert!(!prefers_virtual_endpoint("Intel Display Audio"));
    }
}
