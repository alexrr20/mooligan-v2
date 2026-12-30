//! Failures, as the client sees them and as the log does.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use scrollrack_protocol::{ErrorBody, ErrorCode};

pub struct ApiError {
    code: ErrorCode,
    /// Sent to the client, so nothing internal.
    message: String,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> ApiError {
        ApiError {
            code,
            message: message.into(),
        }
    }

    /// Our fault. The details only go to the log.
    pub fn internal(details: impl std::fmt::Display) -> ApiError {
        tracing::error!("{details}");
        ApiError::new(ErrorCode::Internal, "internal error")
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        // `Display`, not `Debug`: the latter has the row's values.
        ApiError::internal(format_args!("database: {e}"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.code.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = ErrorBody {
            code: self.code,
            message: self.message,
        };
        (status, Json(body)).into_response()
    }
}
