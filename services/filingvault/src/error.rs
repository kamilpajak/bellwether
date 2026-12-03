//! The error codes this binary writes, one table read by the error object, `schema` and the exit
//! (architecture.md section 5.1), and the one error type every command returns.

use std::path::PathBuf;

use news_provider::contact::ContactError;
use news_provider::{BudgetError, LedgerError, PaceRootError};
use serde_json::{json, Value};
use vault_core::{BlobError, CopyError};

pub const ERROR_SCHEMA: &str = "filingvault.error/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    InvalidArgument,
    InputAbsent,
    InputUnparseable,
    InputSchemaMismatch,
    HolidaysUncovered,
    CredentialContactMissing,
    IoFailed,
    PaceRootSplit,
    LeaseHeld,
    RobotsStopped,
    TrafficStopped,
    GateRefused,
    PartialCollect,
}

impl ErrorCode {
    pub const ALL: [Self; 13] = [
        Self::InvalidArgument,
        Self::InputAbsent,
        Self::InputUnparseable,
        Self::InputSchemaMismatch,
        Self::HolidaysUncovered,
        Self::CredentialContactMissing,
        Self::IoFailed,
        Self::PaceRootSplit,
        Self::LeaseHeld,
        Self::RobotsStopped,
        Self::TrafficStopped,
        Self::GateRefused,
        Self::PartialCollect,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::InvalidArgument => "invalid_argument",
            Self::InputAbsent => "input_absent",
            Self::InputUnparseable => "input_unparseable",
            Self::InputSchemaMismatch => "input_schema_mismatch",
            Self::HolidaysUncovered => "holidays_uncovered",
            Self::CredentialContactMissing => "credential_contact_missing",
            Self::IoFailed => "io_failed",
            Self::PaceRootSplit => "pace_root_split",
            Self::LeaseHeld => "lease_held",
            Self::RobotsStopped => "robots_stopped",
            Self::TrafficStopped => "traffic_stopped",
            Self::GateRefused => "gate_refused",
            Self::PartialCollect => "partial_collect",
        }
    }

    #[must_use]
    pub const fn exit(self) -> u8 {
        match self {
            Self::InputAbsent => 4,
            Self::LeaseHeld | Self::RobotsStopped | Self::TrafficStopped | Self::GateRefused => 7,
            Self::PartialCollect => 8,
            _ => 2,
        }
    }

    /// 7 is the retryable class, and only it.
    #[must_use]
    pub const fn retryable(self) -> bool {
        self.exit() == 7
    }

    /// The code a `news-provider` error names by its section 5.1 text.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.name() == name)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FilingsError {
    #[error("{0}")]
    Usage(String),
    /// A value of an option refused: `details` says what was asked and what is allowed, and the
    /// suggestion is argv with the token `refused` replaced by `instead`, when argv holds it.
    #[error("{why}")]
    Refused {
        why: String,
        details: Value,
        refused: String,
        instead: Option<String>,
    },
    #[error("{} does not exist", .0.display())]
    Absent(PathBuf),
    #[error("{what} could not be read: {why}")]
    Unparseable { what: String, why: String },
    /// `ledger check` asked about a day of a year the holiday list does not cover.
    #[error("the holiday list covers {first_year} to {last_year} and not {day}: extend it")]
    HolidaysUncovered {
        day: chrono::NaiveDate,
        first_year: i32,
        last_year: i32,
    },
    /// `ledger check --format prometheus` with no collect run by `--at`: the fill has no start, so
    /// `backfill_days_not_complete` has no value to write (section 8 row R6).
    #[error("no collect run had started by {at}, so the fill has no start and backfill_days_not_complete has no value")]
    NoFillStart { at: Value },
    /// The fill window `fill_days` names cannot be walked back by quarter.
    #[error("the fill window cannot be planned: {0}")]
    FillWindow(String),
    #[error("{} is at user_version {found}; this build reads {expected}", .path.display())]
    SchemaMismatch {
        path: PathBuf,
        found: i64,
        expected: i64,
    },
    /// `filings show` given a lag other than one a run under `--through-seq` dated its rows by.
    #[error("the rows through seq {through} were written under the lag {written}; --lag-policy names {read}")]
    LagMismatch {
        through: i64,
        read: Value,
        written: Value,
    },
    /// `filings collect` given a lag other than the one the store's previous run was written under.
    #[error("the store's previous collect run {previous_run} wrote under the lag {written}; --lag-policy names {read}")]
    LagChanged {
        previous_run: String,
        read: Value,
        written: Value,
    },
    /// `filings show --section-text` without `--accept-unmeasured-cut`: no cut has a labelled
    /// run (section 12.4, `FV-Q9`), so the text is printed only when the reader accepts that.
    #[error("no cut under extract_version {extract_version} is measured; pass --accept-unmeasured-cut to print its text")]
    UnmeasuredCut { extract_version: String },
    #[error(transparent)]
    Contact(#[from] ContactError),
    /// SEC answers a User-Agent with no contact address with 403 (`sec_edgar::CONTACT_CREDENTIAL`).
    #[error("the contact holds no address: set BELLWETHER_FEED_CONTACT_FILE")]
    ContactUnaddressed,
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
    /// The report of the run so far rides in `details`.
    #[error("robots.txt of www.sec.gov stops the run: {reason}")]
    RobotsStopped { reason: &'static str, report: Value },
    /// Consecutive traffic answers stop the run: a traffic 403 (`sec_edgar::is_traffic_403`) or a
    /// 200 traffic page (`discover::traffic_page`).
    #[error("{count} consecutive traffic answers of www.sec.gov (a traffic 403 or a 200 traffic page) stop the run")]
    TrafficStopped { count: u32, report: Value },
    #[error("the send gate refused attempt {attempt_id} before the socket: {why}")]
    GateRefused {
        attempt_id: String,
        why: BudgetError,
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
/// the news store's commit log (section 12.6).
impl FilingsError {
    #[must_use]
    pub fn of_copy(failure: CopyError, log: &std::path::Path) -> Self {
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

/// Another connection held the database past the busy wait: 5.33 s measured on 2026-11-29 for
/// `filings show` against a `BEGIN EXCLUSIVE` held by `sqlite3`.
fn is_locked(why: &rusqlite::Error) -> bool {
    matches!(
        why.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

impl FilingsError {
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Usage(_)
            | Self::Refused { .. }
            | Self::OutputExists(_)
            | Self::UnmeasuredCut { .. } => ErrorCode::InvalidArgument,
            Self::Absent(_) | Self::NoFillStart { .. } => ErrorCode::InputAbsent,
            Self::Unparseable { .. } | Self::FillWindow(_) => ErrorCode::InputUnparseable,
            Self::SchemaMismatch { .. } | Self::LagMismatch { .. } | Self::LagChanged { .. } => {
                ErrorCode::InputSchemaMismatch
            }
            Self::HolidaysUncovered { .. } => ErrorCode::HolidaysUncovered,
            Self::Contact(why) => ErrorCode::named(why.code()).unwrap_or(ErrorCode::IoFailed),
            Self::ContactUnaddressed | Self::Credential(_) => ErrorCode::CredentialContactMissing,
            Self::PaceRoot(why) => ErrorCode::named(why.code()).unwrap_or(ErrorCode::IoFailed),
            Self::LeaseHeld(_) | Self::SourceBusy(_) => ErrorCode::LeaseHeld,
            Self::Sqlite(why) if is_locked(why) => ErrorCode::LeaseHeld,
            Self::RobotsStopped { .. } => ErrorCode::RobotsStopped,
            Self::TrafficStopped { .. } => ErrorCode::TrafficStopped,
            Self::GateRefused { .. } => ErrorCode::GateRefused,
            Self::Budget(_) | Self::Sqlite(_) | Self::Blob(_) | Self::Ledger(_) | Self::Io(_) => {
                ErrorCode::IoFailed
            }
        }
    }

    /// The `filingvault.error/1` object, written to stderr with stdout left empty.
    #[must_use]
    pub fn object(&self, argv: &[String]) -> Value {
        let code = self.code();
        let details = match self {
            Self::RobotsStopped { reason, report } => json!({"reason": reason, "report": report}),
            Self::TrafficStopped { count, report } => json!({"count": count, "report": report}),
            Self::GateRefused {
                attempt_id,
                why,
                report,
            } => json!({"attempt_id": attempt_id, "refusal": why.to_string(), "report": report}),
            Self::PaceRoot(
                PaceRootError::Split { files, .. } | PaceRootError::Nested { files, .. },
            ) => {
                json!({"files": files})
            }
            Self::Refused { details, .. } => details.clone(),
            Self::LagMismatch {
                through,
                read,
                written,
            } => json!({"through_seq": through, "read": read, "written": written}),
            Self::LagChanged {
                previous_run,
                read,
                written,
            } => json!({"previous_run": previous_run, "read": read, "written": written}),
            Self::UnmeasuredCut { extract_version } => {
                json!({"extract_version": extract_version, "cut_trust": crate::trust::UNMEASURED})
            }
            _ => json!({}),
        };
        let suggestions: Vec<Vec<String>> = match self {
            _ if code.retryable() => vec![argv.to_vec()],
            Self::Refused {
                refused,
                instead: Some(instead),
                ..
            } if argv.contains(refused) => vec![argv
                .iter()
                .map(|arg| if arg == refused { instead } else { arg })
                .cloned()
                .collect()],
            Self::UnmeasuredCut { .. } => {
                let mut accepted = argv.to_vec();
                accepted.push("--accept-unmeasured-cut".to_owned());
                vec![accepted]
            }
            _ => Vec::new(),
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
