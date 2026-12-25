use crate::types::QueryError;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
pub type Result<T> = std::result::Result<T, Failure>;
#[derive(Debug)]
pub struct Failure {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub message_truncated: bool,
    pub mysql_errno: Option<u16>,
    pub sqlstate: Option<String>,
    details: Option<Value>,
    pub request_id: Option<String>,
    pub execution_outcome: &'static str,
}
impl Failure {
    pub fn new(status: StatusCode, code: &str, message: impl Into<String>) -> Self {
        let mut message = message.into();
        let truncated = message.len() > 2048;
        if truncated {
            let mut end = 2048;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        Self {
            status,
            code: code.into(),
            message,
            message_truncated: truncated,
            mysql_errno: None,
            sqlstate: None,
            details: None,
            request_id: None,
            execution_outcome: "not_started",
        }
    }
    pub fn with_request_id(mut self, id: String) -> Self {
        self.request_id = Some(id);
        self
    }
    pub fn with_outcome(mut self, outcome: &'static str) -> Self {
        self.execution_outcome = outcome;
        self
    }
    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "INVALID_REQUEST", message)
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", message)
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "CAPACITY_EXCEEDED",
            message,
        )
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", "Resource not found")
    }
    pub fn value(&self) -> Value {
        let mut value = json!({
            "code": self.code, "message": self.message,
            "message_truncated": self.message_truncated, "mysql_errno": self.mysql_errno,
            "sqlstate": self.sqlstate
        });
        if let Some(details) = &self.details {
            value["details"] = details.clone();
        }
        value
    }
}
impl From<QueryError> for Failure {
    fn from(e: QueryError) -> Self {
        let status = match e.code() {
            1045 | 3118 | 1820 | 1862 | 3159 => StatusCode::UNAUTHORIZED,
            1044 | 1142 | 1143 | 1227 | 1370 => StatusCode::FORBIDDEN,
            1062 | 1213 | 1205 => StatusCode::CONFLICT,
            1226 | 1203 => StatusCode::TOO_MANY_REQUESTS,
            1040 | 1037 | 1038 => StatusCode::SERVICE_UNAVAILABLE,
            3024 => StatusCode::GATEWAY_TIMEOUT,
            1317 => StatusCode::CONFLICT,
            1105 => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        };
        let mut failure = Self::new(
            status,
            e.symbol().unwrap_or("SQL_ERROR"),
            diagnostic_message(e.symbol(), e.details()),
        );
        failure.mysql_errno = Some(e.code());
        failure.sqlstate = Some(e.sql_state().as_str().into());
        failure.details = e.details().and_then(public_details);
        failure
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let mut r = (
            self.status,
            Json(json!({"error":self.value(),"execution_outcome":self.execution_outcome,"request_id":self.request_id})),
        )
            .into_response();
        r.headers_mut().insert(
            "cache-control",
            axum::http::HeaderValue::from_static("no-store"),
        );
        if let Some(id) = &self.request_id {
            if let Ok(value) = axum::http::HeaderValue::from_str(id) {
                r.headers_mut().insert("x-request-id", value);
            }
        }
        if self.status == StatusCode::UNAUTHORIZED {
            r.headers_mut().insert(
                "www-authenticate",
                axum::http::HeaderValue::from_static("Bearer realm=\"wodenbase\""),
            );
        }
        r
    }
}

// Engine messages can quote literals, bind values, keys, paths and SIGNAL
// text. Build the public summary exclusively from catalog data and offsets.
pub(super) fn diagnostic_message(
    symbol: Option<&'static str>,
    details: Option<&crate::error::ConditionDetails>,
) -> String {
    let mut summary = match symbol {
        None => "User-defined SQL condition".to_owned(),
        Some("ER_PARSE_ERROR") => "SQL syntax error".to_owned(),
        Some("ER_BAD_FIELD_ERROR") => "Unknown column".to_owned(),
        Some("ER_NON_UNIQ_ERROR") => "Ambiguous column".to_owned(),
        Some("ER_BAD_NULL_ERROR") => "Column cannot be null".to_owned(),
        Some("ER_DUP_ENTRY") => "Duplicate entry for unique key".to_owned(),
        Some("ER_WARN_DATA_OUT_OF_RANGE") => "Value out of range".to_owned(),
        Some("ER_TRUNCATED_WRONG_VALUE_FOR_FIELD") => "Invalid value for column".to_owned(),
        Some("ER_TRUNCATED_WRONG_VALUE") => "Invalid or truncated value".to_owned(),
        Some("ER_CHECK_CONSTRAINT_VIOLATED") => "Check constraint violated".to_owned(),
        Some(symbol) => {
            let mut text = symbol
                .trim_start_matches("ER_")
                .replace('_', " ")
                .to_ascii_lowercase();
            if let Some(first) = text.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            text
        }
    };
    if let Some(pos) = details.and_then(|d| d.position) {
        use std::fmt::Write;
        let _ = write!(summary, " at line {}, column {}", pos.line, pos.column);
    }
    summary
}

// Deliberate allowlist. Never serialize the condition metadata wholesale:
// it also holds user-supplied diagnostics and may grow new private fields.
pub(super) fn public_details(details: &crate::error::ConditionDetails) -> Option<Value> {
    let mut value = serde_json::Map::new();
    if let Some(position) = details.position {
        value.insert("position".into(), json!(position));
    }
    if let Some(row) = details.row_number {
        value.insert("row_number".into(), json!(row));
    }
    for (key, name) in [
        ("schema", &details.schema),
        ("table", &details.table),
        ("column", &details.column),
        ("index", &details.index),
        ("constraint", &details.constraint),
        ("clause", &details.clause),
    ] {
        if let Some(name) = name.as_deref().filter(|name| {
            !name.is_empty()
                && name.len() <= 256
                && name.chars().all(|c| {
                    c.is_alphanumeric()
                        || matches!(c, '_' | '$' | '.')
                        || (key == "clause" && c == ' ')
                })
        }) {
            value.insert(key.into(), json!(name));
        }
    }
    (!value.is_empty()).then_some(Value::Object(value))
}
