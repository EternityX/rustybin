pub mod admin;
pub mod paste;
pub mod workspace;

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::db::DbError;
use crate::error::json_error;

/// Map a database error to a client response. Internal failures are logged
/// and reported generically so no SQL or filesystem detail reaches clients.
fn db_error_response(err: DbError, not_found: &str, internal: &str) -> Response {
    let (status, message) = match &err {
        DbError::PasteNotFound => (StatusCode::NOT_FOUND, not_found.to_string()),
        DbError::InvalidEditKey => (StatusCode::FORBIDDEN, "Invalid edit key".to_string()),
        DbError::CharacterLimitExceeded(actual, max) => (
            StatusCode::BAD_REQUEST,
            format!("Content too large: {actual} bytes (maximum: {max} bytes)"),
        ),
        DbError::ClientEncryptionRequired => (StatusCode::BAD_REQUEST, "Data is required".to_string()),
        DbError::InvalidExpiration | DbError::InvalidLanguage => {
            (StatusCode::BAD_REQUEST, err.to_string())
        }
        DbError::IdGenerationFailed => {
            tracing::error!("Failed to generate unique ID after maximum retries");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server error: please try again".to_string(),
            )
        }
        DbError::Sqlite(_) => {
            tracing::error!("Database error: {err}");
            (StatusCode::INTERNAL_SERVER_ERROR, internal.to_string())
        }
    };
    (status, Json(json_error(&message))).into_response()
}

fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json_error(message))).into_response()
}
