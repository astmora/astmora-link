//! Error types for the personal control-plane store and authorization engine.

use astmora_control_proto::DenyCode;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("identity error: {0}")]
    Identity(#[from] astmora_identity::IdentityError),
    #[error("ticket error: {0}")]
    Ticket(#[from] astmora_identity::TicketError),
    #[error("password hashing error: {0}")]
    PasswordHash(String),
    #[error("invalid credentials")]
    InvalidCredentials,
    #[error("invalid, expired, exhausted, or revoked access key")]
    InvalidAccessKey,
    #[error("access key kind mismatch: expected {expected}")]
    WrongAccessKeyKind { expected: &'static str },
    #[error("account is disabled")]
    AccountDisabled,
    #[error("node not found: {0}")]
    NodeNotFound(String),
    #[error("node is disabled: {0}")]
    NodeDisabled(String),
    #[error("asset not found: {0}")]
    AssetNotFound(String),
    #[error("asset is disabled: {0}")]
    AssetDisabled(String),
    #[error("group not found: {0}")]
    GroupNotFound(String),
    #[error("access key not found: {0}")]
    AccessKeyNotFound(String),
    #[error("access denied ({code:?}): {reason}")]
    AccessDenied { code: DenyCode, reason: String },
    #[error("invalid argument: {0}")]
    InvalidInput(String),
    #[error("{0}")]
    Conflict(String),
    #[error("virtual IP address pool exhausted")]
    VirtualIpExhausted,
}

impl ServerError {
    pub fn deny_code(&self) -> DenyCode {
        match self {
            Self::InvalidCredentials => DenyCode::Unauthorized,
            Self::InvalidAccessKey
            | Self::WrongAccessKeyKind { .. }
            | Self::AccessKeyNotFound(_) => DenyCode::InvalidAccessKey,
            Self::AccountDisabled => DenyCode::AccountDisabled,
            Self::NodeNotFound(_) => DenyCode::NodeNotFound,
            Self::NodeDisabled(_) => DenyCode::NodeDisabled,
            Self::AssetNotFound(_) => DenyCode::AssetNotFound,
            Self::AssetDisabled(_) => DenyCode::AssetDisabled,
            Self::AccessDenied { code, .. } => *code,
            _ => DenyCode::Unauthorized,
        }
    }
}
