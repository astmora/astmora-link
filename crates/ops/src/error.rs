use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
use thiserror::Error;

pub type OpsResult<T> = Result<T, OpsError>;

#[derive(Debug, Error)]
pub enum OpsError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    DriverConnection(String),
    #[error("{0}")]
    DriverQuery(String),
    #[error("{0}")]
    Internal(String),
}

impl OpsError {
    pub fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::Validation(_) => (StatusCode::BAD_REQUEST, "VALIDATION_ERROR"),
            Self::Unauthorized(_) => (StatusCode::UNAUTHORIZED, "UNAUTHORIZED"),
            Self::Forbidden(_) => (StatusCode::FORBIDDEN, "FORBIDDEN"),
            Self::NotFound(_) => (StatusCode::NOT_FOUND, "NOT_FOUND"),
            Self::DriverConnection(_) => (StatusCode::BAD_GATEWAY, "DRIVER_CONNECTION_ERROR"),
            Self::DriverQuery(_) => (StatusCode::BAD_REQUEST, "DRIVER_QUERY_ERROR"),
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR"),
        }
    }

    pub fn into_response_with_dial_origin(self, dial_origin: &str) -> Response {
        let (status, code) = self.status_and_code();
        let message = self.to_string();
        (
            status,
            Json(json!({
                "ok": false,
                "code": code,
                "error": message,
                "message": message,
                "dialOrigin": dial_origin,
            })),
        )
            .into_response()
    }
}

impl IntoResponse for OpsError {
    fn into_response(self) -> Response {
        let (status, code) = self.status_and_code();
        let message = self.to_string();
        (
            status,
            Json(json!({
                "ok": false,
                "code": code,
                "error": message,
                "message": message,
            })),
        )
            .into_response()
    }
}
