use thiserror::Error;

#[derive(Error, Debug)]
pub enum AppError {
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("session not found: {0}")]
    SessionNotFound(String),

    #[error("snapshot not found: {0}")]
    SnapshotNotFound(String),

    #[error("session already finished: {0}")]
    SessionFinished(String),

    #[error("invalid seed: {0}")]
    InvalidSeed(String),

    #[error("bincode error: {0}")]
    Bincode(#[from] bincode::Error),

    #[error("internal error: {0}")]
    Internal(String),
}

impl axum::response::IntoResponse for AppError {
    fn into_response(self) -> axum::response::Response {
        use axum::http::StatusCode;
        let (status, msg) = match &self {
            AppError::SessionNotFound(_) => (StatusCode::NOT_FOUND, self.to_string()),
            AppError::SnapshotNotFound(_) => (StatusCode::NOT_FOUND, self.to_string()),
            AppError::SessionFinished(_) => (StatusCode::CONFLICT, self.to_string()),
            AppError::InvalidSeed(_) => (StatusCode::BAD_REQUEST, self.to_string()),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, self.to_string()),
        };
        (status, axum::Json(serde_json::json!({ "error": msg }))).into_response()
    }
}

pub type AppResult<T> = Result<T, AppError>;
