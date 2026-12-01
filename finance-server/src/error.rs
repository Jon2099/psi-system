use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub struct Error {
    pub status: StatusCode,
    pub code: &'static str,
    pub details: Value,
}

impl Error {
    pub fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            details: Value::Null,
        }
    }
    pub fn bad(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code)
    }
    pub fn invalid(code: &'static str) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code)
    }
    pub fn conflict(code: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, code)
    }
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "PERMISSION_DENIED")
    }
    pub fn auth() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "UNAUTHENTICATED")
    }
    pub fn missing() -> Self {
        Self::new(StatusCode::NOT_FOUND, "RESOURCE_NOT_VISIBLE")
    }
    pub fn unavailable(code: &'static str) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, code)
    }
    pub fn version(current: i64) -> Self {
        Self {
            details: json!({"current_version":current}),
            ..Self::conflict("VERSION_CONFLICT")
        }
    }
}

impl Error {
    pub fn body(&self) -> Value {
        json!({"code":self.code,"message":self.code,"details":self.details})
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(self.body())).into_response();
        if self.code == "HISTORY_SNAPSHOT_RATE_LIMIT" {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from_static("60"),
            );
        }
        response
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        if value.as_database_error().and_then(|e| e.code()).as_deref() == Some("P7502") {
            return Self::new(StatusCode::TOO_MANY_REQUESTS, "HISTORY_SNAPSHOT_RATE_LIMIT");
        }
        tracing::error!(error = %value, "finance database operation failed");
        Self::unavailable("DATABASE_UNAVAILABLE")
    }
}

pub fn parse<T: DeserializeOwned>(body: Value) -> Result<T> {
    serde_json::from_value(body).map_err(|_| Error::bad("INVALID_REQUEST"))
}

pub fn minor(value: &str, minimum: i64) -> Result<i64> {
    let number: i64 = signed_minor(value)?;
    if number < minimum {
        return Err(Error::invalid("INVALID_AMOUNT"));
    }
    Ok(number)
}

pub fn signed_minor(value: &str) -> Result<i64> {
    let digits = value.strip_prefix('-').unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::invalid("INVALID_AMOUNT"));
    }
    value.parse().map_err(|_| Error::invalid("INVALID_AMOUNT"))
}

pub fn nonempty(value: &str, max: usize) -> Result<&str> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > max {
        return Err(Error::invalid("INVALID_TEXT"));
    }
    Ok(value)
}

pub fn check_version(actual: i64, expected: i64) -> Result<()> {
    if expected <= 0 {
        return Err(Error::invalid("INVALID_VERSION"));
    }
    if actual != expected {
        return Err(Error::version(actual));
    }
    Ok(())
}
