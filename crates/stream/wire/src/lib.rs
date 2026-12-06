#![allow(clippy::all)]
//! MoraDesk 线上协议——帧层。只定义「包格式 + 加密 + 视频 FEC 分片」，
//! 不含传输（传输抽象在 session crate），浏览器壳通过可换传输复用本层。

pub mod audio;
pub mod crypto;
pub mod fec;
pub mod feedback;
pub mod input;
pub mod video;

/// 明文包魔数（"M2"）。
pub const MAGIC: u8 = 0xB2;
pub const VERSION: u8 = 1;
/// 公共包头：magic/version/kind/flags/seq(BE u64)。
pub const HEADER_LEN: usize = 12;
/// AES-256-GCM 尾随认证标签。
pub const TAG_LEN: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Kind {
    Video = 1,
    Audio = 2,
    Feedback = 3,
    Input = 4,
    Control = 5,
}

impl TryFrom<u8> for Kind {
    type Error = WireError;
    fn try_from(v: u8) -> Result<Self, WireError> {
        Ok(match v {
            1 => Kind::Video,
            2 => Kind::Audio,
            3 => Kind::Feedback,
            4 => Kind::Input,
            5 => Kind::Control,
            _ => return Err(WireError::BadKind(v)),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("包过短: {0} 字节")]
    TooShort(usize),
    #[error("魔数不符: {0:#x}")]
    BadMagic(u8),
    #[error("版本不符: {0}")]
    BadVersion(u8),
    #[error("未知包类型: {0}")]
    BadKind(u8),
    #[error("加密打开失败（密钥不符/篡改/损坏）")]
    CryptoOpen,
    #[error("重放或乱序过旧: seq={0}")]
    Replay(u64),
    #[error("视频分片字段不一致: {0}")]
    ShardInconsistent(&'static str),
    #[error("FEC 参数非法: {0}")]
    FecInvalid(&'static str),
    #[error("音频包非法: {0}")]
    Audio(&'static str),
}

/// 发送侧封包器：自增 seq，按会话模式逐包加密。
pub struct Sealer {
    mode: crypto::Mode,
    seq: u64,
}

impl Sealer {
    /// 开发期免鉴权默认：明文模式（用户约定：点选即连，加密 M2 后默认启用）。
    pub fn plain() -> Self {
        Self {
            mode: crypto::Mode::Plain,
            seq: 0,
        }
    }

    pub fn aes(key: [u8; 32]) -> Self {
        Self {
            mode: crypto::Mode::Aes(crypto::AesSession::new(key)),
            seq: 0,
        }
    }

    /// AES 模式下的 nonce 前缀（回环/测试同步用；正式会话建立走 M2 的控制面）。
    pub fn crypto_prefix(&self) -> Option<[u8; 4]> {
        match &self.mode {
            crypto::Mode::Plain => None,
            crypto::Mode::Aes(s) => Some(s.prefix()),
        }
    }

    /// 输出布局：`header(12) | body | tag(16，仅 AES)`。
    pub fn seal(&mut self, kind: Kind, body: &[u8], out: &mut Vec<u8>) {
        out.clear();
        out.reserve(HEADER_LEN + body.len() + TAG_LEN);
        out.extend_from_slice(&[MAGIC, VERSION, kind as u8, 0]);
        out.extend_from_slice(&self.seq.to_be_bytes());
        match &mut self.mode {
            crypto::Mode::Plain => out.extend_from_slice(body),
            crypto::Mode::Aes(s) => s.seal(out, &self.seq, body),
        }
        self.seq = self.seq.wrapping_add(1);
    }
}

/// 接收侧解包器。
pub struct Opener {
    mode: crypto::Mode,
}

impl Opener {
    pub fn plain() -> Self {
        Self {
            mode: crypto::Mode::Plain,
        }
    }

    pub fn aes(key: [u8; 32], prefix: [u8; 4]) -> Self {
        Self {
            mode: crypto::Mode::Aes(crypto::AesSession::with_prefix(key, prefix)),
        }
    }

    /// 返回 (kind, body)。AES 模式下做防重放检查；body 为拥有型缓冲（M0 妥协，见 crypto 模块注释）。
    pub fn open(&mut self, pkt: &[u8]) -> Result<(Kind, Vec<u8>), WireError> {
        if pkt.len() < HEADER_LEN {
            return Err(WireError::TooShort(pkt.len()));
        }
        if pkt[0] != MAGIC {
            return Err(WireError::BadMagic(pkt[0]));
        }
        if pkt[1] != VERSION {
            return Err(WireError::BadVersion(pkt[1]));
        }
        let kind = Kind::try_from(pkt[2])?;
        let seq = u64::from_be_bytes(pkt[4..12].try_into().unwrap());
        match &mut self.mode {
            crypto::Mode::Plain => Ok((kind, pkt[HEADER_LEN..].to_vec())),
            crypto::Mode::Aes(s) => Ok((kind, s.open(pkt, seq)?)),
        }
    }
}
