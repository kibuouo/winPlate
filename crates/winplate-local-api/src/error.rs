use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

/// Unified error type for `winplate-local-api` service methods and Axum HTTP handlers.
#[derive(Debug, thiserror::Error)]
pub enum LocalApiError {
    #[error("{0}")]
    BadRequest(String),

    #[error("{0}")]
    Validation(String),

    #[error("{0}")]
    NotFound(String),

    #[error("{0}")]
    Upstream(String),

    #[error("{0}")]
    Internal(String),
}

impl LocalApiError {
    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(msg)
            | Self::Validation(msg)
            | Self::NotFound(msg)
            | Self::Upstream(msg)
            | Self::Internal(msg) => msg,
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Validation(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Upstream(_) => StatusCode::BAD_GATEWAY,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    detail: &'a str,
}

impl IntoResponse for LocalApiError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let message = self.to_string();
        (status, Json(ErrorBody { detail: &message })).into_response()
    }
}

impl From<rusqlite::Error> for LocalApiError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(format!("Database error: {err}"))
    }
}

impl From<serde_json::Error> for LocalApiError {
    fn from(err: serde_json::Error) -> Self {
        Self::Internal(format!("JSON error: {err}"))
    }
}

impl From<winplate_settings::SettingsError> for LocalApiError {
    fn from(err: winplate_settings::SettingsError) -> Self {
        Self::Internal(err.to_string())
    }
}
