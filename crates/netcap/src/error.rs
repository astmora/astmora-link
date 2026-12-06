use thiserror::Error;

pub type NetcapResult<T> = Result<T, NetcapError>;

#[derive(Debug, Error)]
pub enum NetcapError {
    #[error("CA error: {0}")]
    Ca(String),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid argument: {0}")]
    Invalid(String),
    #[error("entry not found: {0}")]
    NotFound(u64),
    #[error("replay error: {0}")]
    Replay(String),
}
