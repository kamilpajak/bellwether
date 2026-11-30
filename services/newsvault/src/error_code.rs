//! Section 5.1's stderr codes of `newsvault` with each one's exit and `retryable`: the table
//! `newsvault schema` prints as `error_codes`, and the exit and `retryable` of a failure `main`
//! writes by its code.

use crate::cmd_robots;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registered {
    pub code: &'static str,
    pub exit: u8,
    pub retryable: bool,
}

const fn of(code: &'static str, exit: u8, retryable: bool) -> Registered {
    Registered {
        code,
        exit,
        retryable,
    }
}

pub const ALL: [Registered; 21] = [
    of("invalid_argument", 2, false),
    of("input_absent", 4, false),
    of("day_absent", 4, false),
    of("roster_absent", 4, false),
    of("input_unparseable", 2, false),
    of("input_schema_mismatch", 2, false),
    of("credential_contact_missing", 2, false),
    of("io_failed", 2, false),
    of("lease_held", 7, true),
    of("vendor_unreachable", 7, true),
    of("partial_collect", 8, false),
    of("vendor_refused_all", 8, false),
    of("commit_failed", 8, false),
    of("robots_unverified", 4, false),
    of("robots_refused", 2, false),
    of("provenance_unrecorded", 4, false),
    of("nothing_visible", 4, false),
    of("staging_left", 2, false),
    of("pace_root_split", 2, false),
    of("blob_altered", 2, false),
    of(
        cmd_robots::GATE_REFUSED,
        cmd_robots::GATE_REFUSED_EXIT,
        cmd_robots::GATE_REFUSED_RETRYABLE,
    ),
];

/// The registered row of `code`; `io_failed`'s for a code the table does not hold.
/// `every_code_a_failure_names_is_registered_with_its_exit` holds only the failures it lists to a
/// registered code: a variant left off that list falls back here unseen (section 8 row R6).
#[must_use]
pub fn registered(code: &str) -> Registered {
    ALL.iter()
        .find(|row| row.code == code)
        .copied()
        .unwrap_or(of("io_failed", 2, false))
}

#[must_use]
pub fn exit_of(code: &str) -> u8 {
    registered(code).exit
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use news_provider::lag_policy::LagPolicyError;
    use news_provider::{CollectError, LedgerError, PlanRefusal};

    use super::*;
    use crate::cmd_collect::CollectRunError;
    use crate::cmd_robots::RobotsError;
    use crate::cmd_roster::RosterError;
    use crate::publish::PublishError;
    use crate::store::StoreError;

    fn path() -> PathBuf {
        PathBuf::from("a/path")
    }

    fn cadence_refused() -> PlanRefusal {
        PlanRefusal::InputsDoNotMatchCadence {
            source_id: "s".to_owned(),
            cadence: "c",
            why: "w",
        }
    }

    /// Each failure's code and exit. The exits are those `exit_code` gave before owner decision
    /// 2026-11-30 except two it changed from 2 to 4: an absent `edgar_press` rules file and an
    /// absent dictionary.
    #[test]
    fn every_code_a_failure_names_is_registered_with_its_exit() {
        let store = [
            StoreError::LeaseHeld(path()),
            StoreError::SchemaVersion {
                found: 19,
                expected: 18,
            },
            StoreError::BlobAbsent {
                digest: "d".to_owned(),
            },
            StoreError::BlobAltered {
                digest: "d".to_owned(),
                found: "e".to_owned(),
            },
            StoreError::DictionaryAbsent {
                dictionary: "d".to_owned(),
            },
            StoreError::DictionaryAltered {
                dictionary: "d".to_owned(),
                found: "e".to_owned(),
            },
            StoreError::Io(std::io::Error::other("the disk is full")),
            StoreError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                None,
            )),
        ]
        .map(|failure| failure.code());
        let collect = [
            CollectRunError::UnknownSource("x".to_owned()),
            CollectRunError::InputAbsent {
                what: "calendar",
                path: path(),
            },
            CollectRunError::Refused(edgar_press::Refusal::RosterAbsent(path())),
            CollectRunError::Refused(edgar_press::Refusal::RulesAbsent(path())),
            CollectRunError::OpenWebRefused(open_web_feed::Refusal::NoHostAdmitted(path())),
            CollectRunError::OpenWebRefused(open_web_feed::Refusal::ContactMissing),
            CollectRunError::UnusableLagPolicy(LagPolicyError::NoLags),
            CollectRunError::Store(StoreError::LeaseHeld(path())),
            CollectRunError::Driver(CollectError::Credential("contact".to_owned())),
            CollectRunError::Driver(CollectError::Ledger(LedgerError::PermitAlreadyTaken)),
            CollectRunError::Io(std::io::Error::other("the disk is full")),
            CollectRunError::PlanRefused(cadence_refused()),
            CollectRunError::Driver(CollectError::Planning(cadence_refused())),
            CollectRunError::RobotsUnverified {
                host: "h".to_owned(),
                pinned: "p".to_owned(),
                fetched: None,
            },
            CollectRunError::RobotsDisallowsPath {
                host: "h".to_owned(),
                path: "/".to_owned(),
            },
        ]
        .map(|failure| failure.code());
        let robots = [
            RobotsError::NoHostsFile("edgar_press"),
            RobotsError::Credential("contact".to_owned()),
            RobotsError::OpenWebRefused(open_web_feed::Refusal::HostsAbsent(path())),
        ]
        .map(|failure| failure.code());
        let roster = [
            RosterError::ContactMissing,
            RosterError::StoreAbsent(path()),
            RosterError::Robots(RobotsError::Store(StoreError::LeaseHeld(path()))),
            RosterError::StoredTime {
                attempt: "a".to_owned(),
                why: "w".to_owned(),
            },
        ]
        .map(|failure| failure.code());
        let publish = [
            PublishError::StagingExists(path()),
            PublishError::MissingColumn("seq"),
            PublishError::Store(StoreError::LeaseHeld(path())),
            PublishError::SegmentExists(path()),
            PublishError::NullColumn {
                column: "seq",
                row: 0,
            },
        ]
        .map(|failure| failure.code());
        let named: Vec<&str> = [&store[..], &collect, &robots, &roster, &publish].concat();
        let unregistered: Vec<&str> = named
            .iter()
            .copied()
            .filter(|code| !ALL.iter().any(|row| row.code == *code))
            .collect();
        let exits: Vec<(&str, u8)> = named.iter().map(|code| (*code, exit_of(code))).collect();
        assert_eq!(unregistered, Vec::<&str>::new());
        assert_eq!(
            exits,
            [
                ("lease_held", 7),
                ("input_schema_mismatch", 2),
                ("io_failed", 2),
                ("blob_altered", 2),
                ("input_absent", 4),
                ("input_unparseable", 2),
                ("io_failed", 2),
                ("lease_held", 7),
                ("invalid_argument", 2),
                ("input_absent", 4),
                ("roster_absent", 4),
                ("input_absent", 4),
                ("input_absent", 4),
                ("credential_contact_missing", 2),
                ("input_unparseable", 2),
                ("lease_held", 7),
                ("credential_contact_missing", 2),
                ("io_failed", 2),
                ("io_failed", 2),
                ("invalid_argument", 2),
                ("invalid_argument", 2),
                ("robots_unverified", 4),
                ("robots_refused", 2),
                ("invalid_argument", 2),
                ("credential_contact_missing", 2),
                ("input_absent", 4),
                ("credential_contact_missing", 2),
                ("input_absent", 4),
                ("lease_held", 7),
                ("input_unparseable", 2),
                ("staging_left", 2),
                ("input_schema_mismatch", 2),
                ("lease_held", 7),
                ("invalid_argument", 2),
                ("input_unparseable", 2),
            ]
        );
    }

    #[test]
    fn each_code_is_registered_once() {
        let mut codes: Vec<&str> = ALL.iter().map(|row| row.code).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), ALL.len());
    }
}
