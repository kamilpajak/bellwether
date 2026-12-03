//! `newsvault snapshot --out <file>`: one consistent copy of the commit log for the daily backup
//! (architecture.md section 10, N1). The copy is `vault_core::log_copy`'s; this file holds the
//! news store's paths, the envelope and the section 5.1 codes.

use std::path::{Path, PathBuf};

use serde::Serialize;
use vault_core::log_copy::{LogCopy, BUSY_WAIT};
use vault_core::CopyError;

use crate::error_code;
use crate::store::{is_busy, lease_details, COMMIT_LOG, LOCK_FILE};

pub const SCHEMA: &str = "newsvault.snapshot/1";

#[derive(Debug, Clone)]
pub struct Ask {
    pub store: PathBuf,
    pub out: PathBuf,
    pub dry_run: bool,
}

/// The envelope: the copy's own `user_version` and size, or, for a dry run, the source's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub schema: &'static str,
    pub store: String,
    pub out: String,
    pub user_version: i32,
    pub bytes: u64,
    pub dry_run: bool,
    pub changed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("no commit log at {0}")]
    StoreAbsent(PathBuf),
    #[error("the directory {0} the copy is written into does not exist")]
    OutputDirectoryAbsent(PathBuf),
    #[error("{0} exists, and a snapshot never replaces a file")]
    OutputExists(PathBuf),
    #[error("another run holds the lease on {0}")]
    LeaseHeld(PathBuf),
    #[error("a writer outside the lease kept the commit log locked past {BUSY_WAIT:?}")]
    SourceBusy,
    /// The online backup copies pages as they are, so a damaged page reaches the copy and is
    /// named here, by SQLite's `SQLITE_CORRUPT` or by `quick_check`, instead of being uploaded.
    #[error("the copy is not a sound database: {0}")]
    CopyMalformed(String),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl SnapshotError {
    /// The section 5.1 registry code. A dry run meets a log another connection keeps locked as a
    /// bare SQLite error: `lease_held` by `store::is_busy`, as `StoreError::code` names it.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::StoreAbsent(_) | Self::OutputDirectoryAbsent(_) => "input_absent",
            Self::OutputExists(_) => "invalid_argument",
            Self::LeaseHeld(_) | Self::SourceBusy => "lease_held",
            Self::Sqlite(failure) if is_busy(failure) => "lease_held",
            Self::CopyMalformed(_) => "input_unparseable",
            Self::Sqlite(_) | Self::Io(_) => "io_failed",
        }
    }

    #[must_use]
    pub fn exit(&self) -> u8 {
        error_code::registered(self.code()).exit
    }

    #[must_use]
    pub fn retryable(&self) -> bool {
        error_code::registered(self.code()).retryable
    }

    /// `lease_held`'s `details` as the store writes them: the held lock file, or `{}` for a wait
    /// on the log; `{store, out}` for every other code.
    #[must_use]
    pub fn details(&self, ask: &Ask) -> serde_json::Value {
        match self {
            Self::LeaseHeld(lock) => lease_details(lock),
            _ if self.code() == "lease_held" => serde_json::json!({}),
            _ => serde_json::json!({
                "store": ask.store.display().to_string(),
                "out": ask.out.display().to_string(),
            }),
        }
    }
}

impl From<CopyError> for SnapshotError {
    fn from(failure: CopyError) -> Self {
        match failure {
            CopyError::StoreAbsent(log) => Self::StoreAbsent(log),
            CopyError::OutputDirectoryAbsent(directory) => Self::OutputDirectoryAbsent(directory),
            CopyError::OutputExists(out) => Self::OutputExists(out),
            CopyError::LeaseHeld(lock) => Self::LeaseHeld(lock),
            CopyError::SourceBusy => Self::SourceBusy,
            CopyError::CopyMalformed(why) => Self::CopyMalformed(why),
            CopyError::Sqlite(failure) => Self::Sqlite(failure),
            CopyError::Io(failure) => Self::Io(failure),
        }
    }
}

/// A dry run stops after the refusals with the source's version and size.
pub fn run(ask: &Ask) -> Result<Snapshot, SnapshotError> {
    let copy = LogCopy::open(
        &ask.store.join(LOCK_FILE),
        &ask.store.join(COMMIT_LOG),
        &ask.out,
    )?;
    let state = if ask.dry_run {
        copy.source_state()?
    } else {
        copy.write()?
    };
    let shown = |path: &Path| path.display().to_string();
    Ok(Snapshot {
        schema: SCHEMA,
        store: shown(&ask.store),
        out: shown(&ask.out),
        user_version: state.user_version,
        bytes: state.bytes,
        dry_run: ask.dry_run,
        changed: !ask.dry_run,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The seam of architecture.md section 12.8 step 4: each `vault_core::CopyError` becomes the
    /// `SnapshotError` of the same name, fields and text, which is the one this command prints.
    #[test]
    fn a_copy_failure_becomes_the_snapshot_failure_of_the_same_name_fields_and_text() {
        let path = || PathBuf::from("a/store/file");
        let failures = [
            CopyError::StoreAbsent(path()),
            CopyError::OutputDirectoryAbsent(path()),
            CopyError::OutputExists(path()),
            CopyError::LeaseHeld(path()),
            CopyError::SourceBusy,
            CopyError::CopyMalformed("row 3 missing from index".to_owned()),
            CopyError::Sqlite(rusqlite::Error::QueryReturnedNoRows),
            CopyError::Io(std::io::Error::other("the disk is full")),
        ];
        for failure in failures {
            let (shown, text) = (format!("{failure:?}"), failure.to_string());
            let kept = SnapshotError::from(failure);
            assert_eq!((format!("{kept:?}"), kept.to_string()), (shown, text));
        }
    }

    /// Each code, exit and `retryable` from `error_code::ALL`; a busy SQLite error, which a dry
    /// run meets, is `lease_held` as `StoreError::code` names it (before: `io_failed`, exit 2).
    #[test]
    fn each_failure_reads_its_exit_and_retryable_from_the_registry_by_its_code() {
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        let failures = [
            SnapshotError::StoreAbsent(PathBuf::from("a")),
            SnapshotError::OutputExists(PathBuf::from("a")),
            SnapshotError::LeaseHeld(PathBuf::from("a")),
            SnapshotError::SourceBusy,
            SnapshotError::Sqlite(busy),
            SnapshotError::Sqlite(rusqlite::Error::QueryReturnedNoRows),
            SnapshotError::CopyMalformed("page 2".to_owned()),
        ]
        .map(|failure| (failure.code(), failure.exit(), failure.retryable()));
        assert_eq!(
            failures,
            [
                ("input_absent", 4, false),
                ("invalid_argument", 2, false),
                ("lease_held", 7, true),
                ("lease_held", 7, true),
                ("lease_held", 7, true),
                ("io_failed", 2, false),
                ("input_unparseable", 2, false),
            ]
        );
    }
}
