use crate::db::DbError;
use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use indexmap::IndexMap;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct Error {
    #[serde(skip)]
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub fields: IndexMap<String, String>,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Error {
        Error { status, code, message: message.into(), fields: IndexMap::new() }
    }
    pub fn bad(message: impl Into<String>) -> Error {
        Error::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }
    pub fn invalid(fields: IndexMap<String, String>) -> Error {
        Error { fields, ..Error::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", "some fields are not valid") }
    }
    pub fn field(name: &str, problem: impl Into<String>) -> Error {
        Error::invalid(IndexMap::from([(name.to_string(), problem.into())]))
    }
    pub fn not_found() -> Error {
        Error::new(StatusCode::NOT_FOUND, "not_found", "not found")
    }
    pub fn forbidden(message: impl Into<String>) -> Error {
        Error::new(StatusCode::FORBIDDEN, "forbidden", message)
    }
    pub fn sign_in() -> Error {
        Error::new(StatusCode::UNAUTHORIZED, "sign_in", "sign in first")
    }
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Error {
        Error::new(StatusCode::CONFLICT, code, message)
    }
    pub fn internal(e: impl std::fmt::Display) -> Error {
        tracing::error!("{e}");
        Error::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "something broke on the server, see its log")
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        self.fields.iter().try_for_each(|(k, v)| write!(f, "\n  {k} {v}"))
    }
}
impl std::error::Error for Error {}

/// "Key (email)=(a@b.c) already exists." or "UNIQUE constraint failed: users.email".
fn taken(detail: &str) -> Vec<String> {
    let list = detail
        .split_once("Key (")
        .and_then(|(_, r)| r.split_once(")="))
        .map(|p| p.0)
        .or_else(|| detail.split_once("failed: ").map(|p| p.1));
    let last = |c: &str| c.trim().rsplit('.').next().unwrap_or(c).trim_matches('"').to_string();
    list.map(|l| l.split(',').map(last).collect()).unwrap_or_default()
}

impl From<DbError> for Error {
    fn from(e: DbError) -> Error {
        match e {
            DbError::Unique(d) => Error {
                fields: taken(&d).into_iter().map(|c| (c, "is already taken".to_string())).collect(),
                ..Error::conflict("taken", "this value is already taken")
            },
            DbError::Link => Error::conflict("link", e.to_string()),
            DbError::Denied => Error::forbidden("the rules do not allow this"),
            DbError::Bad(_) => Error::bad(e.to_string()),
            DbError::Timeout => Error::new(StatusCode::REQUEST_TIMEOUT, "timeout", e.to_string()),
            DbError::Other(m) => Error::internal(m),
        }
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Error {
        Error::internal(format!("{e:#}"))
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.status, Json(serde_json::json!({ "error": self }))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_databases_name_the_taken_field() {
        assert_eq!(taken("Key (email)=(a@b.c) already exists."), ["email"]);
        assert_eq!(taken("UNIQUE constraint failed: visits.a, visits.b"), ["a", "b"]);
    }
}
