use axum::{
    Json,
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Clone, Debug)]
pub enum Error {
    Unauthorized,
    Proof,
    Nonce(String),
    Forbidden,
    Hidden,
    WarehouseScopeUnavailable,
    Invalid,
    InvalidCalendar,
    Conflict(&'static str),
    Gone(&'static str),
    Unsupported,
    Unavailable,
    ReplayUnavailable,
    Busy,
    SubjectBusy,
    Budget,
    SubjectModelBudget,
    Model,
    Blocked,
    PolicyUnavailable,
    SourceMissing,
    HistoryNotCovered,
    HistoryPending,
    LostLease,
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized => "AUTHORIZATION_REQUIRED",
            Self::Proof => "INVALID_DPOP_PROOF",
            Self::Nonce(_) => "USE_DPOP_NONCE",
            Self::Forbidden => "FORBIDDEN",
            Self::Hidden => "RESOURCE_NOT_VISIBLE",
            Self::WarehouseScopeUnavailable => "WAREHOUSE_SCOPE_UNAVAILABLE",
            Self::Invalid => "INVALID_ARGUMENT",
            Self::InvalidCalendar => "RUN_CALENDAR_INVALID",
            Self::Conflict(code) | Self::Gone(code) => code,
            Self::Unsupported => "VIEW_UNSUPPORTED",
            Self::Unavailable => "SOURCE_UNAVAILABLE",
            Self::ReplayUnavailable => "DPOP_REPLAY_UNAVAILABLE",
            Self::Busy => "RATE_LIMITED",
            Self::SubjectBusy => "SUBJECT_RUN_LIMIT",
            Self::Budget => "RUN_BUDGET",
            Self::SubjectModelBudget => "RUN_SUBJECT_MODEL_BUDGET",
            Self::Model => "MODEL_UNAVAILABLE",
            Self::Blocked => "CONTENT_BLOCKED",
            Self::PolicyUnavailable => "CONTENT_POLICY_UNAVAILABLE",
            Self::SourceMissing => "SOURCE_NOT_CONNECTED",
            Self::HistoryNotCovered => "HISTORY_NOT_COVERED",
            Self::HistoryPending => "HISTORY_PROJECTION_PENDING",
            Self::LostLease => "RUN_LEASE_LOST",
        }
    }

    pub fn run_code(&self) -> &'static str {
        self.code()
    }

    pub(crate) fn from_source_code(code: &str) -> Option<Self> {
        Some(match code {
            "AUTHORIZATION_REQUIRED" | "UNAUTHENTICATED" | "INVALID_TOKEN" => Self::Unauthorized,
            "FORBIDDEN" | "PERMISSION_DENIED" | "SCOPE_DENIED" => Self::Forbidden,
            "RESOURCE_NOT_VISIBLE" | "NOT_FOUND" => Self::Hidden,
            "WAREHOUSE_SCOPE_UNAVAILABLE" => Self::WarehouseScopeUnavailable,
            "SNAPSHOT_EXPIRED" | "REPORT_EXPIRED" => Self::Gone("SNAPSHOT_EXPIRED"),
            "CURSOR_EXPIRED" => Self::Gone("CURSOR_EXPIRED"),
            "SOURCE_NOT_CONNECTED" => Self::SourceMissing,
            "HISTORY_NOT_COVERED" => Self::HistoryNotCovered,
            "HISTORY_PROJECTION_PENDING" => Self::HistoryPending,
            _ => return None,
        })
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Unauthorized | Self::Proof | Self::Nonce(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::Hidden | Self::WarehouseScopeUnavailable => StatusCode::NOT_FOUND,
            Self::Invalid => StatusCode::BAD_REQUEST,
            Self::InvalidCalendar => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Conflict(_) | Self::LostLease => StatusCode::CONFLICT,
            Self::Gone(_) => StatusCode::GONE,
            Self::Unsupported | Self::Blocked | Self::HistoryNotCovered => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            Self::Busy | Self::SubjectBusy => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        let code = match self {
            Self::Unauthorized => "UNAUTHENTICATED",
            Self::Forbidden => "PERMISSION_DENIED",
            _ => self.code(),
        };
        let mut response = (status, Json(json!({"code":code}))).into_response();
        let header = response.headers_mut();
        header.insert(
            "cache-control",
            HeaderValue::from_static("private, no-store"),
        );
        match self {
            Self::Nonce(value) => {
                header.insert(
                    "www-authenticate",
                    HeaderValue::from_static(r#"DPoP error="use_dpop_nonce""#),
                );
                if let Ok(value) = value.parse() {
                    header.insert("dpop-nonce", value);
                }
            }
            Self::Proof => {
                header.insert(
                    "www-authenticate",
                    HeaderValue::from_static(r#"DPoP error="invalid_dpop_proof""#),
                );
            }
            Self::Unauthorized => {
                header.insert(
                    "www-authenticate",
                    HeaderValue::from_static(r#"DPoP error="invalid_token""#),
                );
            }
            Self::Busy | Self::SubjectBusy => {
                header.insert("retry-after", HeaderValue::from_static("10"));
            }
            _ => {}
        }
        response
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        tracing::warn!(
            sqlstate = error.as_database_error().and_then(|e| e.code()).as_deref(),
            pool_timeout = matches!(error, sqlx::Error::PoolTimedOut),
            "agent database request failed"
        );
        Self::Unavailable
    }
}
