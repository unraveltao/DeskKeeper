use serde::Serialize;
use serde_json::{json, Value};

/// Stable process exit codes documented in README.md and references/commands.md.
pub mod exit {
    pub const OK: i32 = 0;
    pub const INTERNAL: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const NOT_FOUND: i32 = 3;
    pub const CONFLICT: i32 = 4;
    pub const POLICY_VIOLATION: i32 = 5;
    pub const APPROVAL_MISMATCH: i32 = 6;
    pub const VERIFICATION_MISMATCH: i32 = 7;
    pub const ROLLED_BACK: i32 = 8;
    pub const MANUAL_RECOVERY_REQUIRED: i32 = 9;
    pub const FORMAT_ERROR: i32 = 10;
    pub const DATABASE_BUSY: i32 = 11;
    pub const NOT_INITIALIZED: i32 = 12;
    pub const AUDIT_FINDINGS: i32 = 13;

    pub fn kind_for_exit(code: i32) -> &'static str {
        match code {
            OK => "ok",
            USAGE => "usage_error",
            NOT_FOUND => "not_found",
            CONFLICT => "conflict",
            POLICY_VIOLATION => "policy_violation",
            APPROVAL_MISMATCH => "approval_mismatch",
            VERIFICATION_MISMATCH => "verification_mismatch",
            ROLLED_BACK => "rolled_back",
            MANUAL_RECOVERY_REQUIRED => "manual_recovery_required",
            FORMAT_ERROR => "format_error",
            DATABASE_BUSY => "database_busy",
            NOT_INITIALIZED => "not_initialized",
            AUDIT_FINDINGS => "audit_findings",
            _ => "internal_error",
        }
    }
}

#[derive(Debug)]
pub struct DkError {
    pub kind: &'static str,
    pub exit_code: i32,
    pub message: String,
    pub details: Value,
}

impl std::fmt::Display for DkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for DkError {}

#[derive(Serialize)]
pub struct ErrorBody<'a> {
    pub kind: &'static str,
    pub message: &'a str,
    pub exit_code: i32,
    pub details: &'a Value,
}

impl DkError {
    pub fn new(
        kind: &'static str,
        exit_code: i32,
        message: impl Into<String>,
        details: Value,
    ) -> Self {
        Self {
            kind,
            exit_code,
            message: message.into(),
            details,
        }
    }

    pub fn not_found(message: impl Into<String>, details: Value) -> Self {
        Self::new("not_found", exit::NOT_FOUND, message, details)
    }

    pub fn conflict(message: impl Into<String>, details: Value) -> Self {
        Self::new("conflict", exit::CONFLICT, message, details)
    }

    pub fn policy(message: impl Into<String>, details: Value) -> Self {
        Self::new("policy_violation", exit::POLICY_VIOLATION, message, details)
    }

    pub fn approval(message: impl Into<String>, details: Value) -> Self {
        Self::new(
            "approval_mismatch",
            exit::APPROVAL_MISMATCH,
            message,
            details,
        )
    }

    pub fn verification(message: impl Into<String>, details: Value) -> Self {
        Self::new(
            "verification_mismatch",
            exit::VERIFICATION_MISMATCH,
            message,
            details,
        )
    }

    pub fn format(message: impl Into<String>, details: Value) -> Self {
        Self::new("format_error", exit::FORMAT_ERROR, message, details)
    }

    pub fn usage(message: impl Into<String>, details: Value) -> Self {
        Self::new("usage_error", exit::USAGE, message, details)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("internal_error", exit::INTERNAL, message, json!({}))
    }

    pub fn to_body(&self) -> ErrorBody<'_> {
        ErrorBody {
            kind: self.kind,
            message: &self.message,
            exit_code: self.exit_code,
            details: &self.details,
        }
    }
}

impl DkError {
    /// Transient multi-process lock or WAL recovery contention that is safe to retry
    /// after rolling back the enclosing transaction.
    pub fn is_retryable_contention(&self) -> bool {
        let ext = self
            .details
            .get("sqlite_extended_code")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let primary = (ext as i32) & 0xff;
        // 5 = SQLITE_BUSY, 6 = SQLITE_LOCKED, 8 = SQLITE_READONLY during WAL index
        // initialization/recovery handoff on Windows (SQLITE_READONLY_RECOVERY /
        // CANTINIT / CANTLOCK); persistent read-only paths fail again after retries.
        primary == 5 || primary == 6 || primary == 8
    }
}

impl From<rusqlite::Error> for DkError {
    fn from(err: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(fe, msg) = &err {
            let ext = fe.extended_code;
            let prim = ext & 0xff;
            if prim == 5 || prim == 6 {
                return Self::new(
                    "database_busy",
                    exit::DATABASE_BUSY,
                    format!("SQLite database is locked or busy: {err}"),
                    json!({ "sqlite_extended_code": ext, "sqlite_message": msg }),
                );
            }
            if prim == 8 {
                return Self::new(
                    "database_readonly_or_recovery",
                    exit::DATABASE_BUSY,
                    format!("SQLite reported readonly state (often transient WAL recovery on Windows): {err}"),
                    json!({ "sqlite_extended_code": ext, "sqlite_message": msg }),
                );
            }
            if prim == 19 {
                // SQLITE_CONSTRAINT
                return Self::conflict(
                    format!("Database uniqueness or constraint conflict: {err}"),
                    json!({ "sqlite_extended_code": ext }),
                );
            }
        }
        Self::new(
            "database_error",
            exit::INTERNAL,
            format!("SQLite error: {err}"),
            json!({ "raw": err.to_string() }),
        )
    }
}

impl From<io::Error> for DkError {
    fn from(err: io::Error) -> Self {
        Self::new(
            "io_error",
            exit::INTERNAL,
            format!("I/O error: {err}"),
            json!({ "kind": format!("{:?}", err.kind()), "raw": err.to_string() }),
        )
    }
}

use std::io;

impl From<serde_json::Error> for DkError {
    fn from(err: serde_json::Error) -> Self {
        Self::format(
            format!("JSON serialization/deserialization error: {err}"),
            json!({ "raw": err.to_string() }),
        )
    }
}

pub type Result<T> = std::result::Result<T, DkError>;
