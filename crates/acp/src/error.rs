/// Errors raised by external ACP / CLI agent sessions.
#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("unknown ACP agent: {0}")]
    UnknownAgent(String),
    #[error("ACP agent is not installed or unavailable: {0}")]
    Unavailable(String),
    #[error("ACP working directory is invalid: {0}")]
    InvalidCwd(String),
    #[error("ACP run stopped")]
    Stopped,
    #[error("ACP handshake timed out")]
    Timeout,
    #[error("ACP protocol error: {0}")]
    Protocol(String),
    #[error("ACP process error: {0}")]
    Process(String),
}
