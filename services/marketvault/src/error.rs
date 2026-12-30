//! The error codes this binary writes, one table read by the error object, `schema` and the exit
//! (architecture.md section 5.1), and the one error type every command returns. No text here
//! carries a byte of a vendor body or of the key.

use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use serde_json::{json, Value};
use vault_core::{BlobError, CopyError};
use vendor_wire::credential::CredentialError;
use vendor_wire::{BudgetError, LedgerError, PaceRootError};

pub const ERROR_SCHEMA: &str = "marketvault.error/1";
/// An argv holding this option, an instant, is not suggested again: the instant may have passed.
const ABSOLUTE_DEADLINE: &str = "--deadline";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    InvalidArgument,
    InputAbsent,
    InputUnparseable,
    InputSchemaMismatch,
    CalendarUncovered,
    CredentialKeyMissing,
    CredentialKeyExposed,
    IoFailed,
    PaceRootSplit,
    RobotsRefused,
    LeaseHeld,
    RobotsStopped,
    GateRefused,
    VendorUnreachable,
    PartialCollect,
    VendorRefusedAll,
}

impl ErrorCode {
    pub const ALL: [Self; 16] = [
        Self::InvalidArgument,
        Self::InputAbsent,
        Self::InputUnparseable,
        Self::InputSchemaMismatch,
        Self::CalendarUncovered,
        Self::CredentialKeyMissing,
        Self::CredentialKeyExposed,
        Self::IoFailed,
        Self::PaceRootSplit,
        Self::RobotsRefused,
        Self::LeaseHeld,
        Self::RobotsStopped,
        Self::GateRefused,
        Self::VendorUnreachable,
        Self::PartialCollect,
        Self::VendorRefusedAll,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InvalidArgument => "invalid_argument",
            Self::InputAbsent => "input_absent",
            Self::InputUnparseable => "input_unparseable",
            Self::InputSchemaMismatch => "input_schema_mismatch",
            Self::CalendarUncovered => "calendar_uncovered",
            Self::CredentialKeyMissing => "credential_key_missing",
            Self::CredentialKeyExposed => "credential_key_exposed",
            Self::IoFailed => "io_failed",
            Self::PaceRootSplit => "pace_root_split",
            Self::RobotsRefused => "robots_refused",
            Self::LeaseHeld => "lease_held",
            Self::RobotsStopped => "robots_stopped",
            Self::GateRefused => "gate_refused",
            Self::VendorUnreachable => "vendor_unreachable",
            Self::PartialCollect => "partial_collect",
            Self::VendorRefusedAll => "vendor_refused_all",
        }
    }

    #[must_use]
    pub const fn exit(self) -> u8 {
        match self {
            Self::InputAbsent => 4,
            Self::LeaseHeld | Self::RobotsStopped | Self::GateRefused | Self::VendorUnreachable => {
                7
            }
            Self::PartialCollect | Self::VendorRefusedAll => 8,
            _ => 2,
        }
    }

    /// 7 is the retryable class, and only it.
    #[must_use]
    pub const fn retryable(self) -> bool {
        self.exit() == 7
    }

    /// The code a `vendor-wire` error names by its section 5.1 text.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.name() == name)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MarketError {
    #[error("{0}")]
    Usage(String),
    #[error("{} does not exist", .0.display())]
    Absent(PathBuf),
    #[error("{what} could not be read: {why}")]
    Unparseable { what: String, why: String },
    /// A run needs a day after the calendar's last: never read as "no session" (section 13.4).
    #[error("the session calendar ends {last} and the run needs {day}: extend it")]
    CalendarUncovered { day: NaiveDate, last: NaiveDate },
    /// A calendar that starts after the backfill's start would skip every older session.
    #[error("the session calendar starts {first}, after the backfill's start {start}: pass one that starts by then")]
    CalendarStartsLate { first: NaiveDate, start: NaiveDate },
    #[error("{} is at user_version {found}; this build reads {expected}", .path.display())]
    SchemaMismatch {
        path: PathBuf,
        found: i64,
        expected: i64,
    },
    #[error(transparent)]
    Key(#[from] CredentialError),
    #[error("no credential named {0} is held")]
    Credential(String),
    #[error(transparent)]
    PaceRoot(#[from] PaceRootError),
    #[error("{} is held by another writer", .0.display())]
    LeaseHeld(PathBuf),
    /// `snapshot` and `blobs pack` never replace a file.
    #[error("{} exists, and a copy never replaces a file", .0.display())]
    OutputExists(PathBuf),
    /// A connection outside the lease kept the log locked past `vault_core`'s busy wait.
    #[error("a writer outside the lease kept {} locked past {:?}", .0.display(), vault_core::log_copy::BUSY_WAIT)]
    SourceBusy(PathBuf),
    /// robots.txt says no, so the run is not suggested again. The report of the run so far rides
    /// in `details`, as for the three variants below.
    #[error("robots.txt of {} refuses the run: {reason}", massive::HOST)]
    RobotsRefused { reason: &'static str, report: Value },
    /// An outage: robots.txt was answered 429 or 5xx, or not at all.
    #[error("robots.txt of {} stops the run: {reason}", massive::HOST)]
    RobotsStopped { reason: &'static str, report: Value },
    #[error("the send gate refused attempt {attempt_id} before the socket: {why}")]
    GateRefused {
        attempt_id: String,
        why: BudgetError,
        report: Value,
    },
    #[error("the run held no session and each of its {failed} answers that held none failed transiently: the last, session {session}, status {}", shown(.status))]
    VendorUnreachable {
        failed: usize,
        session: String,
        status: Option<u16>,
        report: Value,
    },
    #[error(transparent)]
    Budget(#[from] BudgetError),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Blob(#[from] BlobError),
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// `vault_core`'s log copy refusals in this store's words: the log is named by its path, never as
/// the news store's commit log.
impl MarketError {
    #[must_use]
    pub fn of_copy(failure: CopyError, log: &Path) -> Self {
        match failure {
            CopyError::StoreAbsent(path) | CopyError::OutputDirectoryAbsent(path) => {
                Self::Absent(path)
            }
            CopyError::OutputExists(path) => Self::OutputExists(path),
            CopyError::LeaseHeld(lock) => Self::LeaseHeld(lock),
            CopyError::SourceBusy => Self::SourceBusy(log.to_path_buf()),
            CopyError::CopyMalformed(why) => Self::Unparseable {
                what: format!("the copy of {}", log.display()),
                why,
            },
            CopyError::Sqlite(why) => Self::Sqlite(why),
            CopyError::Io(why) => Self::Io(why),
        }
    }
}

/// Another connection kept the log locked past SQLite's busy wait: 5.26 to 5.29 s in 3 runs on
/// 2026-12-28 for `sessions collect` against a `BEGIN EXCLUSIVE` a second connection held.
fn is_locked(why: &rusqlite::Error) -> bool {
    matches!(
        why.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

fn shown(status: &Option<u16>) -> String {
    status.map_or_else(|| "none".to_owned(), |status| status.to_string())
}

impl MarketError {
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Usage(_) | Self::OutputExists(_) => ErrorCode::InvalidArgument,
            Self::Absent(_) => ErrorCode::InputAbsent,
            Self::Unparseable { .. } => ErrorCode::InputUnparseable,
            Self::CalendarUncovered { .. } | Self::CalendarStartsLate { .. } => {
                ErrorCode::CalendarUncovered
            }
            Self::SchemaMismatch { .. } => ErrorCode::InputSchemaMismatch,
            Self::Key(why) => ErrorCode::named(why.code()).unwrap_or(ErrorCode::IoFailed),
            Self::Credential(_) => ErrorCode::CredentialKeyMissing,
            Self::PaceRoot(why) => ErrorCode::named(why.code()).unwrap_or(ErrorCode::IoFailed),
            Self::LeaseHeld(_) | Self::SourceBusy(_) => ErrorCode::LeaseHeld,
            Self::Sqlite(why) if is_locked(why) => ErrorCode::LeaseHeld,
            Self::RobotsRefused { .. } => ErrorCode::RobotsRefused,
            Self::RobotsStopped { .. } => ErrorCode::RobotsStopped,
            Self::GateRefused { .. } => ErrorCode::GateRefused,
            Self::VendorUnreachable { .. } => ErrorCode::VendorUnreachable,
            Self::Budget(_) | Self::Sqlite(_) | Self::Blob(_) | Self::Ledger(_) | Self::Io(_) => {
                ErrorCode::IoFailed
            }
        }
    }

    /// The `marketvault.error/1` object, written to stderr with stdout left empty. A retryable
    /// error suggests the run's own argv unless it holds an absolute deadline; a refused
    /// argument suggests `help`, the argv that prints the command's help.
    #[must_use]
    pub fn object(&self, argv: &[String], help: &[String]) -> Value {
        let code = self.code();
        let details = match self {
            Self::SchemaMismatch {
                path,
                found,
                expected,
            } => json!({"path": path.display().to_string(), "found": found, "expected": expected}),
            Self::RobotsRefused { reason, report } | Self::RobotsStopped { reason, report } => {
                json!({"reason": reason, "report": report})
            }
            Self::GateRefused {
                attempt_id,
                why,
                report,
            } => json!({"attempt_id": attempt_id, "refusal": why.to_string(), "report": report}),
            Self::VendorUnreachable { report, .. } => json!({"report": report}),
            Self::PaceRoot(
                PaceRootError::Split { files, .. } | PaceRootError::Nested { files, .. },
            ) => json!({"files": files}),
            _ => json!({}),
        };
        let dated = argv.iter().any(|arg| {
            arg.strip_prefix(ABSOLUTE_DEADLINE)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        });
        let suggestions: Vec<Vec<String>> = if code.retryable() && !dated {
            vec![argv.to_vec()]
        } else if code == ErrorCode::InvalidArgument {
            vec![help.to_vec()]
        } else {
            Vec::new()
        };
        json!({
            "schema": ERROR_SCHEMA,
            "code": code.name(),
            "message": self.to_string(),
            "retryable": code.retryable(),
            "details": details,
            "suggestions": suggestions,
        })
    }
}
