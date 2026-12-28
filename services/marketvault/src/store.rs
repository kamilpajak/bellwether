//! The market store: `LOCK`, `market.sqlite3` and `blobs/` under `--store` (architecture.md
//! section 13.4). Schema version 2 is created and another version refused. The writer is the
//! attempt sink: `Opened` is committed before the slot hands out its permit, and `Finalised`
//! commits the answer's blob row, its row count, why it was not held, the session a usable
//! answer holds and each session the close decides `outside_history`. A session is closed once:
//! the plan asks no closed session, and a second insert fails the close on the primary key.

use std::collections::BTreeSet;
use std::path::Path;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use pit::ObservationTime;
use rusqlite::{params, Connection, OpenFlags};
use vault_core::blobs::{BlobStore, Stored, WritePolicy};
use vault_core::lease::Lease;
use vault_core::sqlite::{connect, read_only};
use vault_core::LeaseError;
use vendor_wire::{
    abandon, AttemptEvent, AttemptId, AttemptSlot, LedgerError, Request, RunId, Sink,
};

use crate::error::MarketError;

pub const LOCK: &str = "LOCK";
pub const LOG: &str = "market.sqlite3";
pub const BLOBS: &str = "blobs";
/// One form for every payload: a plain zstd frame, as the filings store writes (section 13.6).
pub const WRITE_POLICY: WritePolicy = WritePolicy::PlainZstd;
pub const SCHEMA_VERSION: i64 = 2;
/// `runs.stopped_by` of a run a dead writer left open.
pub const INTERRUPTED: &str = "interrupted";
const DAY: &str = "%Y-%m-%d";

const SCHEMA: &str = "
CREATE TABLE runs (
    run_id          TEXT PRIMARY KEY,
    started_at      TEXT NOT NULL,
    finished_at     TEXT,
    exit            INTEGER,
    stopped_by      TEXT CHECK (stopped_by IN ('robots', 'gate_refused', 'refused', 'transient',
                                               'deadline', 'error', 'interrupted')),
    calendar_sha256 TEXT NOT NULL,
    planned         INTEGER,
    held            INTEGER,
    closed_outside  INTEGER,
    left_missing    INTEGER
);
CREATE TABLE blobs (
    digest       TEXT PRIMARY KEY,
    bytes        INTEGER NOT NULL,
    stored_bytes INTEGER NOT NULL
);
CREATE TABLE attempts (
    seq              INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id       TEXT NOT NULL UNIQUE,
    run_id           TEXT NOT NULL REFERENCES runs (run_id),
    kind             TEXT NOT NULL CHECK (kind IN ('robots', 'grouped_daily')),
    target           TEXT NOT NULL CHECK (kind <> 'grouped_daily' OR target GLOB
                         '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    url              TEXT NOT NULL,
    opened_at        TEXT NOT NULL,
    requested_at     TEXT,
    received_at      TEXT,
    status           INTEGER,
    outcome          TEXT CHECK (outcome IN ('ok', 'empty', 'failed', 'interrupted', 'not_sent')),
    verdict          TEXT CHECK (verdict IN ('usable', 'empty', 'permanent_failure', 'transient_failure')),
    closed_at        TEXT,
    truncated        INTEGER CHECK (truncated IN (0, 1)),
    raw_blob         TEXT REFERENCES blobs (digest),
    response_headers TEXT,
    rows             INTEGER,
    refusal          TEXT CHECK (refusal IN ('under_floor', 'results_absent', 'unparseable',
                                             'status_not_ok', 'adjusted_not_as_asked',
                                             'over_limit', 'not_authorized', 'refused'))
);
CREATE TABLE sessions (
    session     TEXT PRIMARY KEY CHECK (session GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    state       TEXT NOT NULL CHECK (state IN ('held', 'outside_history')),
    answer_seq  INTEGER NOT NULL REFERENCES attempts (seq),
    decided_seq INTEGER NOT NULL REFERENCES attempts (seq),
    CHECK (state <> 'held' OR answer_seq = decided_seq)
);
";
/// A usable answer holds its session: the attempt that answered is the one that decided.
const HOLD: &str = "
INSERT INTO sessions (session, state, answer_seq, decided_seq)
SELECT ?2, 'held', seq, seq FROM attempts WHERE attempt_id = ?1";
/// Section 13.4's `outside_history` rule as the store reads it at the close `?1` of a run:
/// `?2` is that run's own 403 `NOT_AUTHORIZED` for the session `?3`, no held session is older,
/// and the run holds a later one.
const CLOSE_OUTSIDE: &str = "
INSERT INTO sessions (session, state, answer_seq, decided_seq)
SELECT ?3, 'outside_history', a.seq, d.seq
  FROM attempts a JOIN attempts d ON d.run_id = a.run_id
 WHERE d.attempt_id = ?1 AND a.attempt_id = ?2
   AND a.target = ?3 AND a.refusal = 'not_authorized'
   AND NOT EXISTS (SELECT 1 FROM sessions h WHERE h.state = 'held' AND h.session < ?3)
   AND EXISTS (SELECT 1 FROM sessions h JOIN attempts p ON p.seq = h.answer_seq
                WHERE h.state = 'held' AND h.session > ?3 AND p.run_id = d.run_id)";

/// The RFC 3339 text every instant is stored as: microseconds and `Z`, so text order is time order.
#[must_use]
pub fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

#[must_use]
pub fn day_text(day: NaiveDate) -> String {
    day.format(DAY).to_string()
}

/// A stored session day; the schema's glob admits a text that is no day.
pub fn day_of(text: &str) -> Result<NaiveDate, MarketError> {
    NaiveDate::parse_from_str(text, DAY).map_err(|why| MarketError::Unparseable {
        what: format!("the stored session {text:?}"),
        why: why.to_string(),
    })
}

/// What an attempt asks, `attempts.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Robots,
    GroupedDaily,
}

impl Kind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Robots => "robots",
            Self::GroupedDaily => "grouped_daily",
        }
    }
}

/// Why a grouped-daily answer holds no session, `attempts.refusal`: a name of this list, never
/// a text or a number of the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    UnderFloor,
    ResultsAbsent,
    Unparseable,
    /// The body's `status` member is not `OK`.
    StatusNotOk,
    /// The body's `adjusted` member is not the value asked.
    AdjustedNotAsAsked,
    OverLimit,
    /// A 403 whose body's `status` member is `NOT_AUTHORIZED`.
    NotAuthorized,
    Refused,
}

impl Refusal {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::UnderFloor => "under_floor",
            Self::ResultsAbsent => "results_absent",
            Self::Unparseable => "unparseable",
            Self::StatusNotOk => "status_not_ok",
            Self::AdjustedNotAsAsked => "adjusted_not_as_asked",
            Self::OverLimit => "over_limit",
            Self::NotAuthorized => "not_authorized",
            Self::Refused => "refused",
        }
    }
}

/// The attempt row's columns the events do not carry, set by [`Writer::open_slot`] alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub kind: Kind,
    /// The host of a robots.txt request, or the session day of a grouped-daily one.
    pub target: String,
    pub url: String,
}

impl Ask {
    /// `<kind>/<target>`, the request's `target_window`.
    #[must_use]
    pub fn window(&self) -> String {
        format!("{}/{}", self.kind.name(), self.target)
    }
}

/// A body as stored: its blob, its length as received and whether it was cut at the limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub stored: Stored,
    pub bytes: u64,
    pub truncated: bool,
    /// `Headers::to_json` of the answer.
    pub headers: String,
}

/// How a session is closed, `sessions.state`: neither is asked again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Held,
    /// Not served to this key: older than the vendor's history (section 13.4).
    OutsideHistory,
}

impl State {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::OutsideHistory => "outside_history",
        }
    }
}

/// A session a close decides `outside_history`, and the attempt that answered its 403.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outside {
    pub session: NaiveDate,
    pub answered: AttemptId,
}

/// What the next `Finalised` commits in its transaction, beside the outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commit {
    pub body: Option<Body>,
    /// The length of `results` in a 200 that parses, whatever the floor.
    pub rows: Option<usize>,
    pub refusal: Option<Refusal>,
    /// The session a usable answer holds.
    pub held: Option<NaiveDate>,
    /// Each session this close decides `outside_history`; the close fails unless the store
    /// holds the rule's evidence for each.
    pub outside: Vec<Outside>,
}

/// A run's counts at its close: sessions missing at its start, held by it, closed
/// `outside_history` by it, missing at its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunCounts {
    pub planned: usize,
    pub held: usize,
    pub closed_outside: usize,
    pub left_missing: usize,
}

/// The one writer: the lease, the log and the blob tree.
pub struct Writer {
    db: Connection,
    blobs: BlobStore,
    run: RunId,
    pending: Option<Ask>,
    staged: Option<Commit>,
    _lease: Lease,
}

fn write_failed(event: &'static str, detail: impl ToString) -> LedgerError {
    LedgerError::WriteFailed {
        event,
        detail: detail.to_string(),
    }
}

fn count(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A close names one attempt: a statement of it that changed another number of rows fails it.
fn one_row(changed: usize) -> Result<(), rusqlite::Error> {
    if changed == 1 {
        Ok(())
    } else {
        Err(rusqlite::Error::StatementChangedRows(changed))
    }
}

impl Writer {
    /// Takes the lease without waiting, then creates this schema version or refuses another.
    pub fn open(store: &Path, run: &RunId) -> Result<Self, MarketError> {
        std::fs::create_dir_all(store)?;
        let lease = Lease::take(&store.join(LOCK)).map_err(|why| match why {
            LeaseError::LeaseHeld(lock) => MarketError::LeaseHeld(lock),
            LeaseError::Io(why) => MarketError::Io(why),
        })?;
        let log = store.join(LOG);
        let db = connect(&log, OpenFlags::default())?;
        db.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = FULL;")?;
        create_or_refuse(&db, &log)?;
        Ok(Self {
            db,
            blobs: BlobStore::new(store.join(BLOBS), WRITE_POLICY),
            run: run.clone(),
            pending: None,
            staged: None,
            _lease: lease,
        })
    }

    #[must_use]
    pub const fn db(&self) -> &Connection {
        &self.db
    }

    /// Stores a payload before anything parses it.
    pub fn put(&self, payload: &[u8]) -> Result<Stored, MarketError> {
        Ok(self.blobs.put(self.run.as_str(), payload)?)
    }

    /// Describes the request and opens its slot in one call, so the `Opened` row cannot be
    /// written with another request's url.
    pub fn open_slot(
        &mut self,
        ask: Ask,
        request: &Request,
        ordinal: u32,
        at: ObservationTime,
    ) -> Result<AttemptSlot, LedgerError> {
        self.pending = Some(ask);
        let run = self.run.clone();
        let opened = AttemptSlot::open(self, request, &run, ordinal, at);
        self.pending = None;
        opened
    }

    /// What the next `Finalised` commits with the outcome.
    pub fn stage(&mut self, commit: Commit) {
        self.staged = Some(commit);
    }

    /// `calendar_sha256` is the digest of the calendar file the run plans under.
    pub fn start_run(
        &self,
        started: DateTime<Utc>,
        calendar_sha256: &str,
    ) -> Result<(), MarketError> {
        self.db.execute(
            "INSERT INTO runs (run_id, started_at, calendar_sha256) VALUES (?1, ?2, ?3)",
            params![self.run.as_str(), stamp(started), calendar_sha256],
        )?;
        Ok(())
    }

    /// [`RunCounts`] at the close; `None` for a run an error ended, which left them unread.
    pub fn finish_run(
        &self,
        at: DateTime<Utc>,
        exit: u8,
        stopped_by: Option<&str>,
        counts: Option<RunCounts>,
    ) -> Result<(), MarketError> {
        self.db.execute(
            "UPDATE runs SET finished_at = ?2, exit = ?3, stopped_by = ?4, planned = ?5,
                             held = ?6, closed_outside = ?7, left_missing = ?8
              WHERE run_id = ?1",
            params![
                self.run.as_str(),
                stamp(at),
                exit,
                stopped_by,
                counts.map(|counts| count(counts.planned)),
                counts.map(|counts| count(counts.held)),
                counts.map(|counts| count(counts.closed_outside)),
                counts.map(|counts| count(counts.left_missing)),
            ],
        )?;
        Ok(())
    }

    /// Closes every attempt and run a dead writer left open as `interrupted`. Run under the lease
    /// before this run's own row exists. Returns (attempts, runs).
    pub fn sweep(&mut self, at: DateTime<Utc>) -> Result<(usize, usize), MarketError> {
        let open: Vec<String> = self
            .db
            .prepare("SELECT attempt_id FROM attempts WHERE closed_at IS NULL ORDER BY seq")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let run = self.run.clone();
        for attempt in &open {
            let closed = abandon(
                self,
                AttemptId::recorded(attempt.as_str()),
                ObservationTime::new(at),
                &run,
            )?;
            drop(closed);
        }
        let runs = self.db.execute(
            "UPDATE runs SET finished_at = ?1, stopped_by = ?2 WHERE finished_at IS NULL",
            [stamp(at).as_str(), INTERRUPTED],
        )?;
        Ok((open.len(), runs))
    }

    fn opened(&mut self, event: &AttemptEvent) -> Result<(), LedgerError> {
        let AttemptEvent::Opened {
            attempt_id,
            run,
            target_window,
            opened_at,
            ..
        } = event
        else {
            return Ok(());
        };
        let ask = self
            .pending
            .take()
            .ok_or_else(|| write_failed("opened", "no request was described before the slot"))?;
        if target_window.as_str() != ask.window() {
            return Err(write_failed(
                "opened",
                format!("{} is not {}", target_window.as_str(), ask.window()),
            ));
        }
        self.db
            .execute(
                "INSERT INTO attempts (attempt_id, run_id, kind, target, url, opened_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    attempt_id.hex(),
                    run.as_str(),
                    ask.kind.name(),
                    ask.target,
                    ask.url,
                    stamp(opened_at.inner()),
                ],
            )
            .map_err(|why| write_failed("opened", why))?;
        Ok(())
    }

    fn finalised(
        &mut self,
        attempt_id: &AttemptId,
        outcome: &vendor_wire::Outcome,
        closed_at: ObservationTime,
    ) -> Result<(), rusqlite::Error> {
        let staged = self.staged.take().unwrap_or_default();
        let transaction = self.db.transaction()?;
        let (raw_blob, truncated, headers) = match &staged.body {
            Some(body) => {
                transaction.execute(
                    "INSERT INTO blobs (digest, bytes, stored_bytes) VALUES (?1, ?2, ?3)
                     ON CONFLICT (digest) DO NOTHING",
                    params![
                        body.stored.digest.hex(),
                        i64::try_from(body.bytes).unwrap_or(i64::MAX),
                        i64::try_from(body.stored.stored_bytes).unwrap_or(i64::MAX),
                    ],
                )?;
                (
                    Some(body.stored.digest.hex().to_owned()),
                    Some(body.truncated),
                    Some(body.headers.clone()),
                )
            }
            None => (None, None, None),
        };
        one_row(transaction.execute(
            "UPDATE attempts SET outcome = ?2, verdict = ?3, closed_at = ?4, raw_blob = ?5,
                                 truncated = ?6, response_headers = ?7, rows = ?8, refusal = ?9
              WHERE attempt_id = ?1",
            params![
                attempt_id.hex(),
                outcome.kind().name(),
                outcome.verdict().map(vendor_wire::Verdict::name),
                stamp(closed_at.inner()),
                raw_blob,
                truncated,
                headers,
                staged.rows.map(count),
                staged.refusal.map(Refusal::name),
            ],
        )?)?;
        let usable = outcome.verdict() == Some(vendor_wire::Verdict::Usable);
        if let (Some(session), true) = (staged.held, usable) {
            one_row(transaction.execute(HOLD, params![attempt_id.hex(), day_text(session)])?)?;
        }
        for outside in &staged.outside {
            one_row(transaction.execute(
                CLOSE_OUTSIDE,
                params![
                    attempt_id.hex(),
                    outside.answered.hex(),
                    day_text(outside.session)
                ],
            )?)?;
        }
        transaction.commit()
    }
}

impl Sink for Writer {
    fn write(&mut self, event: &AttemptEvent) -> Result<(), LedgerError> {
        match event {
            AttemptEvent::Opened { .. } => self.opened(event),
            AttemptEvent::Answered {
                attempt_id,
                requested_at,
                received_at,
                transport_status,
                ..
            } => self
                .db
                .execute(
                    "UPDATE attempts SET requested_at = ?2, received_at = ?3, status = ?4
                      WHERE attempt_id = ?1",
                    params![
                        attempt_id.hex(),
                        stamp(requested_at.inner()),
                        stamp(received_at.inner()),
                        transport_status,
                    ],
                )
                .map(drop)
                .map_err(|why| write_failed("answered", why)),
            AttemptEvent::Finalised {
                attempt_id,
                outcome,
                closed_at,
                ..
            } => self
                .finalised(attempt_id, outcome, *closed_at)
                .map_err(|why| write_failed("finalised", why)),
            // The `Finalised` that follows it closes the row `interrupted`.
            AttemptEvent::Abandoned { .. } => Ok(()),
        }
    }
}

/// Every session the store has closed, held or `outside_history`: what the plan never asks again.
pub fn closed_sessions(db: &Connection) -> Result<BTreeSet<NaiveDate>, MarketError> {
    let listed: Vec<String> = db
        .prepare("SELECT session FROM sessions")?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    listed.iter().map(|text| day_of(text)).collect()
}

/// The oldest session the store holds: no session after it is closed `outside_history`.
pub fn oldest_held(db: &Connection) -> Result<Option<NaiveDate>, MarketError> {
    let oldest: Option<String> = db.query_row(
        "SELECT min(session) FROM sessions WHERE state = ?1",
        [State::Held.name()],
        |row| row.get(0),
    )?;
    oldest.as_deref().map(day_of).transpose()
}

fn mismatch(log: &Path, found: i64) -> MarketError {
    MarketError::SchemaMismatch {
        path: log.to_path_buf(),
        found,
        expected: SCHEMA_VERSION,
    }
}

fn create_or_refuse(db: &Connection, log: &Path) -> Result<(), MarketError> {
    let found: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match found {
        SCHEMA_VERSION => Ok(()),
        0 => {
            db.execute_batch(&format!(
                "BEGIN IMMEDIATE; {SCHEMA} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
            ))?;
            Ok(())
        }
        found => Err(mismatch(log, found)),
    }
}

/// A reader's connection: read-only, no lease, the version checked and nothing created. No log,
/// and a store path that is a file, are `input_absent`; a log it could not ask for is
/// `io_failed` with the log's path, never "does not exist".
pub fn open_read(store: &Path) -> Result<Connection, MarketError> {
    let log = store.join(LOG);
    match log.try_exists() {
        Ok(true) => {}
        Ok(false) => return Err(MarketError::Absent(log)),
        Err(why) if why.kind() == std::io::ErrorKind::NotADirectory => {
            return Err(MarketError::Absent(log));
        }
        Err(why) => {
            let named = format!("{}: {why}", log.display());
            return Err(std::io::Error::new(why.kind(), named).into());
        }
    }
    let db = read_only(&log)?;
    let found: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if found == SCHEMA_VERSION {
        Ok(db)
    } else {
        Err(mismatch(&log, found))
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use vendor_wire::{
        Baseline, Counts, Outcome, Provenance, RequestPhase, SourceId, TargetWindow, Verdict,
    };

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const CALENDAR: &str = "a calendar digest";

    fn run() -> RunId {
        RunId::new("sessions-test")
    }

    fn request(window: &str) -> Request {
        Request {
            source: SourceId::new("massive_daily"),
            target_window: TargetWindow::new(window),
            phase: RequestPhase::Index,
            provenance: Provenance::VendorArchive,
            url: "https://host.test/asked".to_owned(),
            headers: Vec::new(),
            params: Vec::new(),
        }
    }

    fn a_session() -> Ask {
        Ask {
            kind: Kind::GroupedDaily,
            target: "2025-01-15".to_owned(),
            url: "https://host.test/asked".to_owned(),
        }
    }

    /// A store of step 3a-2, version 1, lacks the columns of this one and is refused by number.
    /// Mutations 2026-12-28, each red here: `SCHEMA_VERSION` 1; `SCHEMA_VERSION` 3; any
    /// `user_version` accepted.
    #[test]
    fn a_store_is_created_once_and_another_version_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        drop(Writer::open(temp.path(), &run())?);
        let writer = Writer::open(temp.path(), &run())?;
        let created: i64 = writer
            .db()
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        drop(writer);
        let mut refused = Vec::new();
        for another in [3, 1] {
            Connection::open(temp.path().join(LOG))?
                .execute_batch(&format!("PRAGMA user_version = {another}"))?;
            let opened = Writer::open(temp.path(), &run()).err();
            refused.push(opened.map(|why| why.code().name()));
        }
        assert_eq!(
            (created, refused),
            (2, vec![Some("input_schema_mismatch"); 2])
        );
        Ok(())
    }

    /// Mutations 2026-12-28, each red here: the slot's window check dropped; `target` written
    /// from the request's window.
    #[test]
    fn an_opened_row_is_written_with_the_request_it_was_described_by() -> TestResult {
        let temp = TempDir::new()?;
        let mut writer = Writer::open(temp.path(), &run())?;
        writer.start_run(DateTime::UNIX_EPOCH, CALENDAR)?;
        let at = ObservationTime::new(DateTime::UNIX_EPOCH);
        let another = writer
            .open_slot(a_session(), &request("grouped_daily/2025-01-16"), 0, at)
            .err();
        let opened = writer.open_slot(a_session(), &request("grouped_daily/2025-01-15"), 1, at)?;
        let row: (String, String, String, Option<String>) = writer.db().query_row(
            "SELECT kind, target, url, closed_at FROM attempts WHERE attempt_id = ?1",
            [opened.attempt_id().hex()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let rows: i64 = writer
            .db()
            .query_row("SELECT count(*) FROM attempts", [], |row| row.get(0))?;
        drop(opened);
        assert_eq!(
            (
                matches!(another, Some(LedgerError::WriteFailed { .. })),
                row,
                rows
            ),
            (
                true,
                (
                    "grouped_daily".to_owned(),
                    "2025-01-15".to_owned(),
                    "https://host.test/asked".to_owned(),
                    None
                ),
                1
            )
        );
        Ok(())
    }

    fn closing(attempt: &AttemptId, verdict: Verdict) -> AttemptEvent {
        let rows = Counts {
            vendor_rows: 1,
            listing_unusable: 0,
            robots_disallowed: 0,
        };
        AttemptEvent::Finalised {
            attempt_id: attempt.clone(),
            outcome: Outcome::decide(&verdict, rows, &Baseline::from_trailing_ok(&[])),
            cost: None,
            closed_at: ObservationTime::new(DateTime::UNIX_EPOCH),
        }
    }

    fn holding(body: Option<Body>) -> Commit {
        Commit {
            body,
            held: NaiveDate::from_ymd_opt(2025, 1, 15),
            ..Commit::default()
        }
    }

    /// A staged session is held by a usable close alone, and a close of no row is refused.
    /// Mutations 2026-12-28: the verdict not asked, a permanent failure held, an empty answer
    /// held, and the UPDATE's count not checked: red here each; the INSERT's count not checked:
    /// green alone, the UPDATE's check refuses the same close first, and red with both dropped.
    #[test]
    fn a_session_is_held_by_a_usable_close_alone_and_a_close_changes_one_attempt() -> TestResult {
        let temp = TempDir::new()?;
        let mut writer = Writer::open(temp.path(), &run())?;
        writer.start_run(DateTime::UNIX_EPOCH, CALENDAR)?;
        let at = ObservationTime::new(DateTime::UNIX_EPOCH);
        let opened = writer.open_slot(a_session(), &request("grouped_daily/2025-01-15"), 0, at)?;
        let unknown = AttemptId::recorded("no such attempt");
        let mut not_usable = Vec::new();
        for verdict in [
            Verdict::PermanentFailure,
            Verdict::Empty,
            Verdict::TransientFailure,
        ] {
            writer.stage(holding(None));
            let closed = writer.write(&closing(opened.attempt_id(), verdict));
            let held: i64 = writer
                .db()
                .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))?;
            not_usable.push((closed.is_ok(), held));
        }
        let no_row = writer.write(&closing(&unknown, Verdict::TransientFailure));
        writer.stage(holding(None));
        let no_row_held = writer.write(&closing(&unknown, Verdict::Usable));
        writer.stage(holding(None));
        let usable = writer.write(&closing(opened.attempt_id(), Verdict::Usable));
        let held: Vec<String> = writer
            .db()
            .prepare(
                "SELECT session || '|' || state || '|' || (answer_seq = decided_seq) FROM sessions",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        drop(opened);
        assert_eq!(
            (
                not_usable,
                matches!(no_row, Err(LedgerError::WriteFailed { .. })),
                matches!(no_row_held, Err(LedgerError::WriteFailed { .. })),
                usable.is_ok(),
                held
            ),
            (
                vec![(true, 0); 3],
                true,
                true,
                true,
                vec!["2025-01-15|held|1".to_owned()]
            )
        );
        Ok(())
    }

    /// One store and the attempts a case closed on it, in order.
    struct Case {
        temp: TempDir,
        writer: Writer,
        attempts: Vec<AttemptSlot>,
    }

    impl Case {
        fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let temp = TempDir::new()?;
            let writer = Writer::open(temp.path(), &run())?;
            writer.start_run(DateTime::UNIX_EPOCH, CALENDAR)?;
            Ok(Self {
                temp,
                writer,
                attempts: Vec::new(),
            })
        }

        /// A later run on the same store.
        fn in_another_run(self) -> Result<Self, Box<dyn std::error::Error>> {
            let Self {
                temp,
                writer,
                attempts,
            } = self;
            drop(writer);
            let writer = Writer::open(temp.path(), &RunId::new("sessions-later"))?;
            writer.start_run(DateTime::UNIX_EPOCH, CALENDAR)?;
            Ok(Self {
                temp,
                writer,
                attempts,
            })
        }

        /// Closes a new attempt of `day`: a usable one holds it, any other names `refusal`.
        /// `outside` lists each session the close decides and the attempt that answered it, by
        /// its place in the case; `None` is this attempt. Returns whether the close was taken.
        fn close(
            &mut self,
            day: &str,
            refusal: Option<Refusal>,
            outside: &[(&str, Option<usize>)],
        ) -> Result<bool, Box<dyn std::error::Error>> {
            let asked = Ask {
                kind: Kind::GroupedDaily,
                target: day.to_owned(),
                url: "https://host.test/asked".to_owned(),
            };
            let window = request(&asked.window());
            let ordinal = u32::try_from(self.attempts.len())?;
            let at = ObservationTime::new(DateTime::UNIX_EPOCH);
            let opened = self.writer.open_slot(asked, &window, ordinal, at)?;
            let own = opened.attempt_id().clone();
            let outside = outside
                .iter()
                .map(|(session, answered)| {
                    Ok(Outside {
                        session: day_of(session)?,
                        answered: answered
                            .and_then(|place| self.attempts.get(place))
                            .map_or_else(|| own.clone(), |slot| slot.attempt_id().clone()),
                    })
                })
                .collect::<Result<Vec<Outside>, MarketError>>()?;
            let verdict = match refusal {
                None => Verdict::Usable,
                Some(_) => Verdict::PermanentFailure,
            };
            self.writer.stage(Commit {
                refusal,
                held: refusal.is_none().then_some(day_of(day)?),
                outside,
                ..Commit::default()
            });
            let closed = self.writer.write(&closing(&own, verdict)).is_ok();
            self.attempts.push(opened);
            Ok(closed)
        }

        /// Each session row: its day, its state, and the places of its two attempts.
        fn sessions(&self) -> Result<Vec<String>, rusqlite::Error> {
            self.writer
                .db()
                .prepare(
                    "SELECT session || ' ' || state || ' ' || (answer_seq - 1) || ' ' ||
                            (decided_seq - 1) FROM sessions ORDER BY session",
                )?
                .query_map([], |row| row.get(0))?
                .collect()
        }
    }

    const NOT_SERVED: Option<Refusal> = Some(Refusal::NotAuthorized);

    /// Section 13.4's rule as the store holds it: a refused session is closed by the usable
    /// close of a later session of its run, or by its own close once that run holds a later
    /// one, and by no other close. Mutations 2026-12-28, each red here: `a.refusal` not asked;
    /// `a.target` not asked; the two attempts joined whatever their runs; the `NOT EXISTS`
    /// dropped; the `EXISTS` dropped; `p.run_id` not asked in it.
    #[test]
    fn a_session_is_closed_outside_history_only_on_the_evidence_of_its_own_run() -> TestResult {
        let mut proved = Case::new()?;
        let by_the_later_answer = (
            proved.close("2025-01-15", NOT_SERVED, &[])?,
            proved.close("2025-01-24", None, &[("2025-01-15", Some(0))])?,
            proved.close("2025-01-16", NOT_SERVED, &[("2025-01-16", None)])?,
            proved.sessions()?,
        );
        let mut unproved = Case::new()?;
        let with_no_later_session_held =
            unproved.close("2025-01-15", NOT_SERVED, &[("2025-01-15", None)])?;
        let mut preceded = Case::new()?;
        let after_a_held_session = (
            preceded.close("2025-01-15", None, &[])?,
            preceded.close("2025-01-24", None, &[])?,
            preceded.close("2025-01-16", NOT_SERVED, &[("2025-01-16", None)])?,
        );
        let mut refused = Case::new()?;
        let of_another_refusal = (
            refused.close("2025-01-15", Some(Refusal::Refused), &[])?,
            refused.close("2025-01-24", None, &[("2025-01-15", Some(0))])?,
        );
        let mut another = Case::new()?;
        let of_another_session = (
            another.close("2025-01-15", NOT_SERVED, &[])?,
            another.close("2025-01-24", None, &[("2025-01-16", Some(0))])?,
            another.sessions()?,
        );
        let mut earlier = Case::new()?;
        let first = (
            earlier.close("2025-01-15", NOT_SERVED, &[])?,
            earlier.close("2025-01-23", NOT_SERVED, &[])?,
            earlier.close("2025-01-24", None, &[])?,
        );
        let mut later = earlier.in_another_run()?;
        let by_another_run = (
            later.close("2025-01-22", None, &[("2025-01-15", Some(0))])?,
            later.close("2025-01-23", NOT_SERVED, &[("2025-01-23", None)])?,
            later.sessions()?,
        );
        assert_eq!(
            (
                by_the_later_answer,
                with_no_later_session_held,
                unproved.sessions()?,
                after_a_held_session,
                of_another_refusal,
                of_another_session,
                first,
                by_another_run
            ),
            (
                (
                    true,
                    true,
                    true,
                    vec![
                        "2025-01-15 outside_history 0 1".to_owned(),
                        "2025-01-16 outside_history 2 2".to_owned(),
                        "2025-01-24 held 1 1".to_owned(),
                    ]
                ),
                false,
                Vec::new(),
                (true, true, false),
                (true, false),
                (true, false, Vec::new()),
                (true, true, true),
                (false, false, vec!["2025-01-24 held 2 2".to_owned()])
            )
        );
        Ok(())
    }

    /// Section 8 row MV2, "in the transaction that closes its attempt": a close whose blob row
    /// or whose session row is refused leaves the attempt open and no session. Mutations
    /// 2026-12-28, each red here: the session INSERT moved after the commit; the session INSERT
    /// run before the transaction.
    #[test]
    fn a_close_that_fails_leaves_neither_the_attempts_close_nor_its_session() -> TestResult {
        let mut left = Vec::new();
        for refused in ["blobs", "sessions"] {
            let temp = TempDir::new()?;
            let mut writer = Writer::open(temp.path(), &run())?;
            writer.start_run(DateTime::UNIX_EPOCH, CALENDAR)?;
            let at = ObservationTime::new(DateTime::UNIX_EPOCH);
            let opened =
                writer.open_slot(a_session(), &request("grouped_daily/2025-01-15"), 0, at)?;
            writer.db().execute_batch(&format!(
                "CREATE TRIGGER injected BEFORE INSERT ON {refused}
                 BEGIN SELECT RAISE(ABORT, 'injected'); END;"
            ))?;
            let body = Body {
                stored: writer.put(b"synthetic")?,
                bytes: 9,
                truncated: false,
                headers: "[]".to_owned(),
            };
            writer.stage(holding(Some(body)));
            let closed = writer.write(&closing(opened.attempt_id(), Verdict::Usable));
            let attempt: (Option<String>, Option<String>, Option<String>) = writer.db().query_row(
                "SELECT outcome, closed_at, raw_blob FROM attempts",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let rows: (i64, i64) = writer.db().query_row(
                "SELECT (SELECT count(*) FROM sessions), (SELECT count(*) FROM blobs)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            drop(opened);
            left.push((closed.is_err(), attempt, rows));
        }
        assert_eq!(left, vec![(true, (None, None, None), (0, 0)); 2]);
        Ok(())
    }

    /// Each row the schema excludes is refused, and the control beside each is taken. Mutations
    /// 2026-12-28, each red here: on this schema, the `CHECK`s of `state`, of a held row's two
    /// attempts, of `refusal` and of `stopped_by`, and `decided_seq`'s foreign key, each dropped
    /// alone; on version 1, the `foreign_keys` pragma and the six other `CHECK`s.
    #[test]
    fn the_store_refuses_a_row_its_schema_does_not_describe() -> TestResult {
        let temp = TempDir::new()?;
        let writer = Writer::open(temp.path(), &run())?;
        writer.start_run(DateTime::UNIX_EPOCH, CALENDAR)?;
        let attempt = |id: &str, columns: &str, values: &str| {
            writer
                .db()
                .execute(
                    &format!(
                        "INSERT INTO attempts (attempt_id, run_id, url, opened_at, {columns})
                         VALUES ('{id}', 'sessions-test', 'u', 't', {values})"
                    ),
                    [],
                )
                .is_ok()
        };
        let run_stopped = |by: &str| {
            writer
                .db()
                .execute("UPDATE runs SET stopped_by = ?1", [by])
                .is_ok()
        };
        let session = |day: &str, state: &str, answer: i64, decided: i64| {
            writer
                .db()
                .execute(
                    "INSERT INTO sessions (session, state, answer_seq, decided_seq)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![day, state, answer, decided],
                )
                .is_ok()
        };
        let taken = [
            attempt("a", "kind, target", "'grouped_daily', '2025-01-15'"),
            attempt("b", "kind, target", "'robots', 'api.host.test'"),
            attempt(
                "c",
                "kind, target, outcome, verdict, truncated, refusal",
                "'robots', 'h', 'ok', 'usable', 1, 'refused'",
            ),
            run_stopped("deadline"),
            session("2025-01-15", "held", 1, 1),
            session("2025-01-14", "outside_history", 1, 2),
            attempt(
                "k",
                "kind, target, refusal",
                "'robots', 'h', 'not_authorized'",
            ),
        ];
        let refused = [
            attempt("d", "kind, target", "'listing', 'h'"),
            attempt("e", "kind, target", "'grouped_daily', 'api.host.test'"),
            attempt("f", "kind, target, outcome", "'robots', 'h', 'done'"),
            attempt("g", "kind, target, verdict", "'robots', 'h', 'fine'"),
            attempt("h", "kind, target, truncated", "'robots', 'h', 2"),
            attempt("i", "kind, target, refusal", "'robots', 'h', 'not_served'"),
            attempt(
                "j",
                "kind, target, raw_blob",
                "'robots', 'h', 'no such digest'",
            ),
            run_stopped("budget"),
            session("2025-1-15", "held", 1, 1),
            session("2025-01-16", "held", 99, 99),
            session("2025-01-17", "pending", 1, 1),
            session("2025-01-21", "held", 1, 2),
            session("2025-01-22", "outside_history", 1, 99),
        ];
        assert_eq!((taken, refused), ([true; 7], [false; 13]));
        Ok(())
    }
}
