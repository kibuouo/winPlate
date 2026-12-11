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

pub(crate) fn json_error_response(status: StatusCode, detail: &str) -> Response {
    (status, Json(ErrorBody { detail })).into_response()
}

impl IntoResponse for LocalApiError {
    fn into_response(self) -> Response {
        match &self {
            Self::Internal(msg) => {
                tracing::error!(error = %msg, "WinPlate local API internal error");
                json_error_response(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
            }
            _ => json_error_response(self.status_code(), self.message()),
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[tokio::test]
    async fn internal_error_sanitizes_http_500_detail() {
        let err = LocalApiError::Internal(
            "Failed to create database directory C:\\Users\\secret\\winplate.db: Access denied"
                .to_string(),
        );
        assert!(err.message().contains("C:\\Users\\secret"));

        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["detail"], "Internal server error");
    }
}
