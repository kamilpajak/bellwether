//! The filings store: `LOCK`, `filings.sqlite3` and `blobs/` under `--store` (architecture.md
//! section 12.2). Schema version 3 is created, a version 2 store is brought to 3 by a writer
//! (`sections` added), and another version refused. The writer is the attempt sink: `Opened` is committed before the slot
//! hands out its permit, and `Finalised` commits the answer's blob row, listings, a usable
//! manifest's filing, filers and primary document, and a document's close with it. First sighting
//! wins: `ON CONFLICT DO NOTHING` for blobs and listings; for a filing, the planner, which never
//! asks a held one again, and a second insert fails the close on the primary key; for a document,
//! a close that does not find its row still open fails.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use filing_contract::section::Rules;
use news_provider::{
    abandon, AttemptEvent, AttemptId, AttemptSlot, LedgerError, Request, RunId, Sink,
};
use pit::datedness::Published;
use pit::{MeasuredLag, ObservationTime};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use vault_core::blobs::{BlobStore, Stored, WritePolicy};
use vault_core::lease::Lease;
use vault_core::sqlite::{connect, read_only};
use vault_core::LeaseError;

use crate::error::FilingsError;

pub const LOCK: &str = "LOCK";
pub const LOG: &str = "filings.sqlite3";
pub const BLOBS: &str = "blobs";
/// One form for every payload: a plain zstd frame (architecture.md section 12.3).
pub const WRITE_POLICY: WritePolicy = WritePolicy::PlainZstd;
pub const SCHEMA_VERSION: i64 = 3;
const DAY: &str = "%Y-%m-%d";

const SCHEMA: &str = "
CREATE TABLE runs (
    run_id      TEXT PRIMARY KEY,
    kind        TEXT NOT NULL CHECK (kind IN ('collect')),
    started_at  TEXT NOT NULL,
    finished_at TEXT,
    exit        INTEGER,
    stopped_by  TEXT CHECK (stopped_by IN ('deadline', 'budget', 'robots', 'traffic_403',
                                           'gate_refused', 'error', 'interrupted')),
    budget      INTEGER CHECK (budget >= 0),
    planned     INTEGER CHECK (planned >= 0),
    closed      INTEGER CHECK (closed >= 0),
    left_open   INTEGER CHECK (left_open >= 0),
    lag_probe_id TEXT NOT NULL,
    lag_seconds  INTEGER NOT NULL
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
    kind             TEXT NOT NULL CHECK (kind IN ('robots', 'listing', 'index', 'manifest',
                                                   'document')),
    target           TEXT NOT NULL,
    url              TEXT NOT NULL,
    forms            TEXT CHECK ((kind = 'index') = (forms IS NOT NULL)),
    body_limit       INTEGER NOT NULL,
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
    data_day         TEXT CHECK (data_day GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    rules_version    TEXT CHECK ((kind = 'manifest') = (rules_version IS NOT NULL))
);
CREATE INDEX attempts_by_target ON attempts (kind, target, seq);
CREATE INDEX attempts_open ON attempts (closed_at) WHERE closed_at IS NULL;
CREATE TABLE listings (
    index_day TEXT NOT NULL CHECK (index_day GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    cik       TEXT NOT NULL,
    accession TEXT NOT NULL,
    form      TEXT NOT NULL,
    filed_day TEXT NOT NULL CHECK (filed_day GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    first_seq INTEGER NOT NULL REFERENCES attempts (seq),
    PRIMARY KEY (index_day, cik, accession)
);
CREATE INDEX listings_by_accession ON listings (accession, index_day);
CREATE TABLE filings (
    accession        TEXT PRIMARY KEY,
    form             TEXT NOT NULL,
    period           TEXT CHECK (period GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    filed_day        TEXT NOT NULL CHECK (filed_day GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    acceptance_raw   TEXT,
    valid_at         TEXT,
    valid_day        TEXT CHECK (valid_day GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
    valid_tz         TEXT,
    observed_at      TEXT NOT NULL,
    provenance       TEXT NOT NULL CHECK (provenance IN ('vendor_archive')),
    lowest_cik       TEXT NOT NULL,
    manifest_seq     INTEGER NOT NULL REFERENCES attempts (seq),
    manifest_version TEXT NOT NULL,
    closed_seq       INTEGER REFERENCES attempts (seq),
    CHECK ((valid_at IS NULL) = (valid_day IS NOT NULL)),
    CHECK ((valid_day IS NULL) = (valid_tz IS NULL))
);
CREATE TABLE filers (
    accession              TEXT NOT NULL REFERENCES filings (accession),
    cik                    TEXT NOT NULL,
    name                   TEXT NOT NULL,
    sic                    TEXT,
    state_of_incorporation TEXT,
    former_names           TEXT NOT NULL,
    PRIMARY KEY (accession, cik)
);
CREATE TABLE documents (
    accession TEXT NOT NULL REFERENCES filings (accession),
    file      TEXT NOT NULL,
    type      TEXT NOT NULL,
    sequence  INTEGER NOT NULL CHECK (sequence >= 0),
    seq       INTEGER REFERENCES attempts (seq),
    PRIMARY KEY (accession, file)
);
";

/// Version 3 (§12.8 step 15): the cut per (`raw_blob`, `form`, `extract_version`, section). A
/// version 2 store is brought to 3 by a writer adding this table, its rows untouched.
const SECTIONS: &str = "
CREATE TABLE sections (
    raw_blob        TEXT NOT NULL REFERENCES blobs (digest),
    form            TEXT NOT NULL,
    extract_version TEXT NOT NULL,
    section         TEXT NOT NULL CHECK (section IN ('business')),
    verdict         TEXT NOT NULL CHECK (verdict IN ('cut', 'refused')),
    refusal         TEXT CHECK ((verdict = 'refused') = (refusal IS NOT NULL)),
    method          TEXT CHECK (method IN ('contents_anchor', 'heading')),
    start_byte      INTEGER CHECK (start_byte >= 0),
    end_byte        INTEGER CHECK (end_byte > start_byte),
    text_sha256     TEXT,
    text_bytes      INTEGER CHECK (text_bytes >= 0),
    words           INTEGER CHECK (words >= 0),
    document_words  INTEGER CHECK (document_words >= 0),
    CHECK ((verdict = 'cut') = (start_byte IS NOT NULL AND end_byte IS NOT NULL
        AND text_sha256 IS NOT NULL AND text_bytes IS NOT NULL AND words IS NOT NULL
        AND document_words IS NOT NULL)),
    CHECK (verdict = 'refused' OR method IS NOT NULL),
    PRIMARY KEY (raw_blob, form, extract_version, section)
);
";
/// The version before step 15, which a writer migrates.
const BEFORE_SECTIONS: i64 = 2;

/// The RFC 3339 text every instant is stored as: microseconds and `Z`, so text order is time order.
#[must_use]
pub fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

#[must_use]
pub fn day_text(day: NaiveDate) -> String {
    day.format(DAY).to_string()
}

/// A stored day, or `input_unparseable` naming it.
pub fn day_of(text: &str) -> Result<NaiveDate, FilingsError> {
    NaiveDate::parse_from_str(text, DAY).map_err(|why| FilingsError::Unparseable {
        what: format!("the stored day {text:?}"),
        why: why.to_string(),
    })
}

/// What an attempt asks, `attempts.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Robots,
    Listing,
    Index,
    Manifest,
    Document,
}

impl Kind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Robots => "robots",
            Self::Listing => "listing",
            Self::Index => "index",
            Self::Manifest => "manifest",
            Self::Document => "document",
        }
    }
}

/// The attempt row's columns the events do not carry, set by [`Writer::open_slot`] alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub kind: Kind,
    pub target: String,
    pub url: String,
    /// The form list an index attempt is asked under; `None` for every other kind.
    pub forms: Option<Vec<String>>,
    pub body_limit: u64,
    /// The rules file's sha256 a manifest attempt is asked under; `None` for every other kind.
    pub rules_version: Option<String>,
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

/// One row of a listed form in a usable index payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub cik: String,
    pub accession: String,
    pub form: String,
    /// The row's own `Date Filed`.
    pub filed_day: NaiveDate,
}

/// A usable manifest's rows: the `filings` row, one `filers` row per filer block and one
/// `documents` row per selected file. `valid` and `observed` stay apart (row R2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filed {
    pub manifest: filing_contract::Manifest,
    pub period: Option<NaiveDate>,
    /// The manifest's `FILING-DATE` (owner decision 2026-11-28, step 11's plan Q7).
    pub filed_day: NaiveDate,
    pub valid: Published,
    pub observed: ObservationTime,
    pub lowest_cik: String,
    pub manifest_version: String,
    /// The primary document, then the selected exhibits in page order.
    pub documents: Vec<filing_contract::Document>,
}

/// What the closing `Finalised` commits beside the attempt's outcome.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commit {
    pub body: Option<Body>,
    pub index_day: Option<NaiveDate>,
    pub listed: Vec<Listed>,
    /// The day an index body's `Last Data Received` names, `attempts.data_day`.
    pub data_day: Option<NaiveDate>,
    pub filed: Option<Filed>,
    /// The `documents` row a document attempt asked: a `usable` or `permanent_failure` close
    /// sets its `seq`, and its filing's `closed_seq` once no row of the filing is left open.
    pub held: Option<DocumentToAsk>,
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

impl Writer {
    /// Takes the lease without waiting, then creates schema version 2 or refuses another.
    pub fn open(store: &Path, run: &RunId) -> Result<Self, FilingsError> {
        std::fs::create_dir_all(store)?;
        let lease = Lease::take(&store.join(LOCK)).map_err(|why| match why {
            LeaseError::LeaseHeld(lock) => FilingsError::LeaseHeld(lock),
            LeaseError::Io(why) => FilingsError::Io(why),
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

    #[must_use]
    pub const fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    /// Stores a payload before anything parses it.
    pub fn put(&self, payload: &[u8]) -> Result<Stored, FilingsError> {
        Ok(self.blobs.put(self.run.as_str(), payload)?)
    }

    /// Describes the request and opens its slot in one call, so the `Opened` row cannot be
    /// written with another request's url or form list.
    pub fn open_slot(
        &mut self,
        ask: Ask,
        request: &Request,
        ordinal: u32,
        at: ObservationTime,
    ) -> Result<AttemptSlot, LedgerError> {
        self.pending = Some(ask);
        let run = self.run.clone();
        let opened = AttemptSlot::open(self, request, None, &run, ordinal, at);
        self.pending = None;
        opened
    }

    /// What the next `Finalised` commits with the outcome.
    pub fn stage(&mut self, commit: Commit) {
        self.staged = Some(commit);
    }

    /// `budget` is the rules file's `filing_budget` the run plans under; `lag` dates its filings.
    pub fn start_run(
        &self,
        started: DateTime<Utc>,
        budget: u32,
        lag: &MeasuredLag,
    ) -> Result<(), FilingsError> {
        self.db.execute(
            "INSERT INTO runs (run_id, kind, started_at, budget, lag_probe_id, lag_seconds)
             VALUES (?1, 'collect', ?2, ?3, ?4, ?5)",
            params![
                self.run.as_str(),
                stamp(started),
                budget,
                lag.probe_id,
                lag.seconds
            ],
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
    ) -> Result<(), FilingsError> {
        let count = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        self.db.execute(
            "UPDATE runs SET finished_at = ?2, exit = ?3, stopped_by = ?4, planned = ?5,
                             closed = ?6, left_open = ?7
              WHERE run_id = ?1",
            params![
                self.run.as_str(),
                stamp(at),
                exit,
                stopped_by,
                counts.map(|counts| count(counts.planned)),
                counts.map(|counts| count(counts.closed)),
                counts.map(|counts| count(counts.left_open)),
            ],
        )?;
        Ok(())
    }

    /// This run's counts at its close, read from the store.
    pub fn run_counts(&self) -> Result<RunCounts, FilingsError> {
        let read = |sql: &str| -> Result<u64, FilingsError> {
            let count: i64 = self
                .db
                .query_row(sql, [self.run.as_str()], |row| row.get(0))?;
            counted(count)
        };
        Ok(RunCounts {
            planned: open_filings(&self.db)?,
            closed: read(
                "SELECT (SELECT count(*) FROM attempts
                          WHERE run_id = ?1 AND kind = 'manifest' AND verdict = 'permanent_failure')
                      + (SELECT count(*) FROM filings f JOIN attempts a ON a.seq = f.closed_seq
                          WHERE a.run_id = ?1)",
            )?,
            left_open: read(&format!(
                "SELECT count(DISTINCT l.accession) FROM listings l
                  WHERE {OPEN}
                    AND NOT EXISTS (SELECT 1 FROM attempts a WHERE a.run_id = ?1
                                       AND ((a.kind = 'manifest' AND a.target = l.accession)
                                         OR (a.kind = 'document' AND a.target > l.accession || '/'
                                             AND a.target < l.accession || '0')))"
            ))?,
        })
    }

    /// Closes every attempt and run a dead writer left open as `interrupted`. Run under the lease
    /// before this run's own row exists. Returns (attempts, runs).
    pub fn sweep(&mut self, at: DateTime<Utc>) -> Result<(usize, usize), FilingsError> {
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
            "UPDATE runs SET finished_at = ?1, stopped_by = 'interrupted' WHERE finished_at IS NULL",
            [stamp(at)],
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
        let forms = ask
            .forms
            .as_ref()
            .map(|forms| serde_json::Value::from(forms.clone()).to_string());
        self.db
            .execute(
                "INSERT INTO attempts (attempt_id, run_id, kind, target, url, forms, body_limit,
                                       opened_at, rules_version)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    attempt_id.hex(),
                    run.as_str(),
                    ask.kind.name(),
                    ask.target,
                    ask.url,
                    forms,
                    i64::try_from(ask.body_limit).unwrap_or(i64::MAX),
                    stamp(opened_at.inner()),
                    ask.rules_version,
                ],
            )
            .map_err(|why| write_failed("opened", why))?;
        Ok(())
    }

    fn finalised(
        &mut self,
        attempt_id: &AttemptId,
        outcome: &news_provider::Outcome,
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
        transaction.execute(
            "UPDATE attempts SET outcome = ?2, verdict = ?3, closed_at = ?4, raw_blob = ?5,
                                 truncated = ?6, response_headers = ?7, data_day = ?8
              WHERE attempt_id = ?1",
            params![
                attempt_id.hex(),
                outcome.kind().name(),
                outcome.verdict().map(news_provider::Verdict::name),
                stamp(closed_at.inner()),
                raw_blob,
                truncated,
                headers,
                staged.data_day.map(day_text),
            ],
        )?;
        if let Some(day) = staged.index_day {
            for row in &staged.listed {
                transaction.execute(
                    "INSERT INTO listings (index_day, cik, accession, form, filed_day, first_seq)
                     SELECT ?2, ?3, ?4, ?5, ?6, seq FROM attempts WHERE attempt_id = ?1
                     ON CONFLICT (index_day, cik, accession) DO NOTHING",
                    params![
                        attempt_id.hex(),
                        day_text(day),
                        row.cik,
                        row.accession,
                        row.form,
                        day_text(row.filed_day),
                    ],
                )?;
            }
        }
        if let Some(filed) = &staged.filed {
            insert_filed(&transaction, attempt_id, filed)?;
        }
        let closes = matches!(
            outcome.verdict(),
            Some(news_provider::Verdict::Usable | news_provider::Verdict::PermanentFailure)
        );
        if let (Some(document), true) = (&staged.held, closes) {
            close_document(&transaction, attempt_id, document)?;
        }
        transaction.commit()
    }
}

/// A usable manifest's rows, in the transaction that closes its attempt. No `ON CONFLICT`: the
/// planner asks no held filing and the contract refuses a CIK two blocks state, so a conflict is
/// a fault the close fails on.
fn insert_filed(
    transaction: &rusqlite::Transaction<'_>,
    attempt_id: &AttemptId,
    filed: &Filed,
) -> Result<(), rusqlite::Error> {
    let manifest = &filed.manifest;
    let (valid_at, valid_day, valid_tz) = match filed.valid {
        Published::At(valid) => (Some(stamp(valid.inner())), None, None),
        Published::On { day, tz } => (None, Some(day_text(day)), Some(tz)),
        Published::AtMinute(_) | Published::Unknown => (None, None, None),
    };
    transaction.execute(
        "INSERT INTO filings (accession, form, period, filed_day, acceptance_raw, valid_at,
                              valid_day, valid_tz, observed_at, provenance, lowest_cik,
                              manifest_seq, manifest_version)
         SELECT ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'vendor_archive', ?11, seq, ?12
           FROM attempts WHERE attempt_id = ?1",
        params![
            attempt_id.hex(),
            manifest.accession,
            manifest.form,
            filed.period.map(day_text),
            day_text(filed.filed_day),
            manifest.acceptance,
            valid_at,
            valid_day,
            valid_tz,
            stamp(filed.observed.inner()),
            filed.lowest_cik,
            filed.manifest_version,
        ],
    )?;
    for filer in &manifest.filers {
        let former: Vec<serde_json::Value> = filer
            .former_names
            .iter()
            .map(|former| {
                serde_json::json!({"name": former.name, "date_changed": former.date_changed})
            })
            .collect();
        transaction.execute(
            "INSERT INTO filers (accession, cik, name, sic, state_of_incorporation, former_names)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                manifest.accession,
                filer.cik,
                filer.name,
                filer.sic,
                filer.state_of_incorporation,
                serde_json::Value::from(former).to_string(),
            ],
        )?;
    }
    for document in &filed.documents {
        transaction.execute(
            "INSERT INTO documents (accession, file, type, sequence) VALUES (?1, ?2, ?3, ?4)",
            params![
                manifest.accession,
                document.file,
                document.kind,
                document.sequence,
            ],
        )?;
    }
    Ok(())
}

/// A document's close: its row's `seq`, then its filing's `closed_seq` once no row of the filing
/// is left open, both written once. A row already closed, or none, fails the close.
fn close_document(
    transaction: &rusqlite::Transaction<'_>,
    attempt_id: &AttemptId,
    document: &DocumentToAsk,
) -> Result<(), rusqlite::Error> {
    let closed = transaction.execute(
        "UPDATE documents SET seq = (SELECT seq FROM attempts WHERE attempt_id = ?1)
          WHERE accession = ?2 AND file = ?3 AND seq IS NULL",
        params![attempt_id.hex(), document.accession, document.file],
    )?;
    if closed != 1 {
        return Err(rusqlite::Error::StatementChangedRows(closed));
    }
    transaction.execute(
        "UPDATE filings SET closed_seq = (SELECT seq FROM attempts WHERE attempt_id = ?1)
          WHERE accession = ?2 AND closed_seq IS NULL
            AND NOT EXISTS (SELECT 1 FROM documents d WHERE d.accession = ?2 AND d.seq IS NULL)",
        params![attempt_id.hex(), document.accession],
    )?;
    Ok(())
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

fn create_or_refuse(db: &Connection, log: &Path) -> Result<(), FilingsError> {
    let found: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    match found {
        SCHEMA_VERSION => Ok(()),
        0 => {
            db.execute_batch(&format!(
                "BEGIN IMMEDIATE; {SCHEMA} {SECTIONS} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
            ))?;
            Ok(())
        }
        BEFORE_SECTIONS => {
            db.execute_batch(&format!(
                "BEGIN IMMEDIATE; {SECTIONS} PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
            ))?;
            Ok(())
        }
        found => Err(mismatch(log, found)),
    }
}

fn mismatch(log: &Path, found: i64) -> FilingsError {
    FilingsError::SchemaMismatch {
        path: log.to_path_buf(),
        found,
        expected: SCHEMA_VERSION,
    }
}

/// A reader's connection: read-only, no lease, the version checked. No log is `input_absent`.
pub fn open_read(store: &Path) -> Result<Connection, FilingsError> {
    let log = store.join(LOG);
    if !log.exists() {
        return Err(FilingsError::Absent(log));
    }
    let db = read_only(&log)?;
    let found: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if found == SCHEMA_VERSION {
        Ok(db)
    } else {
        Err(mismatch(&log, found))
    }
}

/// What a reader knows of the attempts: every closed one, those closed by an instant
/// (`ledger check --at`), or the closed ones of a `seq` prefix (`filings show --through-seq`).
/// Bound as `?1` and `?2` of each read that takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known<'a> {
    Closed,
    ClosedBy(&'a str),
    ThroughSeq(i64),
}

impl<'a> Known<'a> {
    #[must_use]
    pub const fn until(self) -> Option<&'a str> {
        match self {
            Self::ClosedBy(until) => Some(until),
            Self::Closed | Self::ThroughSeq(_) => None,
        }
    }

    #[must_use]
    pub const fn through(self) -> Option<i64> {
        match self {
            Self::ThroughSeq(seq) => Some(seq),
            Self::Closed | Self::ClosedBy(_) => None,
        }
    }
}

/// The two attempt reads of the planner and `ledger check`, each served by `attempts_by_target`.
const INDEX_ATTEMPTS: &str =
    "SELECT seq, target, forms, body_limit, outcome, verdict, status, truncated,
       response_headers, data_day, received_at, closed_at
  FROM attempts
 WHERE kind = 'index' AND closed_at IS NOT NULL AND (?1 IS NULL OR closed_at <= ?1)
   AND (?2 IS NULL OR seq <= ?2)
 ORDER BY target, seq";
const HELD_LISTINGS: &str = "SELECT target, raw_blob, max(received_at), max(verdict = 'usable')
  FROM attempts
 WHERE kind = 'listing' AND verdict IN ('usable', 'empty') AND closed_at IS NOT NULL
   AND (?1 IS NULL OR closed_at <= ?1) AND (?2 IS NULL OR seq <= ?2) AND raw_blob IS NOT NULL
 GROUP BY target, raw_blob
 ORDER BY target, min(seq)";

/// A closed index attempt as the planner and `ledger check` read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexAttempt {
    pub seq: i64,
    pub day: NaiveDate,
    pub forms: Vec<String>,
    pub body_limit: u64,
    pub outcome: String,
    pub verdict: Option<String>,
    pub status: Option<i64>,
    pub truncated: bool,
    pub headers: Option<String>,
    pub data_day: Option<NaiveDate>,
    /// `received_at`: a listed write after it is a rewrite we have not read (review N4).
    pub received: Option<String>,
    /// `closed_at`, which `known_at` takes the first read of a complete day from.
    pub closed: String,
}

/// Every index attempt `known` holds, ordered by day, then `seq`.
pub fn index_attempts(db: &Connection, known: Known) -> Result<Vec<IndexAttempt>, FilingsError> {
    let mut statement = db.prepare(INDEX_ATTEMPTS)?;
    let rows = statement
        .query_map(params![known.until(), known.through()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                (
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                    row.get::<_, Option<bool>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                    row.get::<_, String>(11)?,
                ),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut attempts = Vec::with_capacity(rows.len());
    for (
        seq,
        target,
        forms,
        body_limit,
        outcome,
        (verdict, status, truncated, headers, data, received, closed),
    ) in rows
    {
        let forms: Vec<String> = serde_json::from_str(forms.as_deref().unwrap_or_default())
            .map_err(|why| FilingsError::Unparseable {
                what: format!("the forms of attempt {seq}"),
                why: why.to_string(),
            })?;
        attempts.push(IndexAttempt {
            seq,
            day: day_of(&target)?,
            forms,
            body_limit: u64::try_from(body_limit).unwrap_or(0),
            outcome: outcome.unwrap_or_default(),
            verdict,
            status,
            truncated: truncated.unwrap_or(false),
            headers,
            data_day: data.as_deref().map(day_of).transpose()?,
            received,
            closed,
        });
    }
    Ok(attempts)
}

/// One distinct body among the usable or empty listings of a quarter closed by `until`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldListing {
    /// The quarter's label, `attempts.target`.
    pub quarter: String,
    pub blob: String,
    /// The newest `received_at` of the attempts that answered this body.
    pub received: String,
    /// Read `usable`, naming at least one day; else `empty`. One body is one verdict.
    pub usable: bool,
}

/// Every distinct usable or empty listing body of each quarter `known` holds, oldest first:
/// the ledger and the planner take the union of the days they name (review LBD-1, LBD-2).
pub fn held_listings(db: &Connection, known: Known) -> Result<Vec<HeldListing>, FilingsError> {
    let mut statement = db.prepare(HELD_LISTINGS)?;
    let rows = statement
        .query_map(params![known.until(), known.through()], |row| {
            Ok(HeldListing {
                quarter: row.get(0)?,
                blob: row.get(1)?,
                received: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                usable: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<HeldListing>, _>>()?;
    Ok(rows)
}

/// A stored answer's `Last-Modified`: the instant SEC wrote the index, section 12.3's floor.
pub fn stored_last_modified(headers: Option<&str>) -> Result<Option<String>, FilingsError> {
    let Some(headers) = headers else {
        return Ok(None);
    };
    let headers =
        news_provider::Headers::from_json(headers).map_err(|why| FilingsError::Unparseable {
            what: "stored response headers".to_owned(),
            why: why.to_string(),
        })?;
    Ok(headers.first("last-modified").map(str::to_owned))
}

/// A run's `lag_probe_id` and `lag_seconds`, both `None` when its row is gone.
pub type RunLag = (Option<String>, Option<i64>);

/// The distinct lags of the runs that wrote an attempt at or below `through`. An attempt whose
/// run row is gone, which only a hand edit makes (foreign keys are on in the writer), reads as
/// `(None, None)`, so it is refused and never read under the reader's file (R6).
pub fn run_lags_through(db: &Connection, through: i64) -> Result<Vec<RunLag>, FilingsError> {
    let mut statement = db.prepare(
        "SELECT DISTINCT r.lag_probe_id, r.lag_seconds
           FROM (SELECT DISTINCT run_id FROM attempts WHERE seq <= ?1) a
           LEFT JOIN runs r ON r.run_id = a.run_id
          ORDER BY 1, 2",
    )?;
    let lags = statement
        .query_map([through], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<RunLag>, _>>()?;
    Ok(lags)
}

/// The newest run's `run_id`, `lag_probe_id` and `lag_seconds`; `None` before a store's first run.
pub fn previous_run_lag(db: &Connection) -> Result<Option<(String, String, i64)>, FilingsError> {
    Ok(db
        .query_row(
            "SELECT run_id, lag_probe_id, lag_seconds FROM runs
              ORDER BY started_at DESC, run_id DESC LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}

/// The UTC dates of the collect runs started by `until`, oldest first.
pub fn collect_starts(db: &Connection, until: Option<&str>) -> Result<Vec<String>, FilingsError> {
    let mut statement = db.prepare(
        "SELECT started_at FROM runs
          WHERE kind = 'collect' AND (?1 IS NULL OR started_at <= ?1)
          ORDER BY started_at",
    )?;
    let starts = statement
        .query_map([until], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(starts)
}

/// A listed filing no manifest attempt closed by a permanent failure and no document attempt
/// closed (section 12.2, "What complete means"). `l` is a `listings` row.
const OPEN: &str = "NOT EXISTS (SELECT 1 FROM attempts a WHERE a.kind = 'manifest'
                     AND a.target = l.accession AND a.verdict = 'permanent_failure')
                    AND NOT EXISTS (SELECT 1 FROM filings f WHERE f.accession = l.accession
                     AND f.closed_seq IS NOT NULL)";

fn counted(count: i64) -> Result<u64, FilingsError> {
    u64::try_from(count).map_err(|why| FilingsError::Unparseable {
        what: format!("the count {count}"),
        why: why.to_string(),
    })
}

/// The filings the budget counts: every listed accession still open. A usable manifest leaves
/// it open until its documents are held (owner decision 2026-11-28).
pub fn open_filings(db: &Connection) -> Result<u64, FilingsError> {
    let count: i64 = db.query_row(
        &format!("SELECT count(DISTINCT l.accession) FROM listings l WHERE {OPEN}"),
        [],
        |row| row.get(0),
    )?;
    counted(count)
}

/// A run's counts at its close: `runs.planned`, `closed` and `left_open`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunCounts {
    pub planned: u64,
    pub closed: u64,
    pub left_open: u64,
}

/// An open filing a run asks: its earliest index day, that day's row's `Date Filed`, the lowest
/// CIK that listed it (owner decision 2026-11-28, step 11's plan Q7 and Q13), and whether a usable
/// manifest already committed it, so only its open documents are asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToAsk {
    pub accession: String,
    pub index_day: NaiveDate,
    pub filed_day: NaiveDate,
    pub lowest_cik: String,
    pub held: bool,
}

const FILINGS_TO_ASK: &str = "SELECT l.accession, l.index_day, l.filed_day,
       (SELECT c.cik FROM listings c WHERE c.accession = l.accession
         ORDER BY length(c.cik), c.cik LIMIT 1),
       EXISTS (SELECT 1 FROM filings f WHERE f.accession = l.accession)
  FROM listings l
 WHERE l.index_day = (SELECT min(m.index_day) FROM listings m WHERE m.accession = l.accession)
   AND NOT EXISTS (SELECT 1 FROM filings f WHERE f.accession = l.accession
                     AND f.closed_seq IS NOT NULL)
   AND NOT EXISTS (SELECT 1 FROM attempts a WHERE a.kind = 'manifest'
                     AND a.target = l.accession AND a.verdict = 'permanent_failure')
 ORDER BY l.index_day DESC, l.accession, length(l.cik), l.cik";

/// Every open filing, newest index day first, then accession (owner decision 2026-11-28, step
/// 11's plan Q6).
pub fn filings_to_ask(db: &Connection) -> Result<Vec<ToAsk>, FilingsError> {
    let mut statement = db.prepare(FILINGS_TO_ASK)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut asked: Vec<ToAsk> = Vec::with_capacity(rows.len());
    for (accession, index_day, filed_day, lowest_cik, held) in rows {
        if asked.last().is_some_and(|last| last.accession == accession) {
            continue;
        }
        asked.push(ToAsk {
            accession,
            index_day: day_of(&index_day)?,
            filed_day: day_of(&filed_day)?,
            lowest_cik,
            held,
        });
    }
    Ok(asked)
}

/// A `documents` row the document level asks, under the CIK its manifest was read under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentToAsk {
    pub accession: String,
    pub file: String,
    pub lowest_cik: String,
}

const OPEN_DOCUMENTS: &str = "SELECT d.file, f.lowest_cik
  FROM documents d JOIN filings f ON f.accession = d.accession
 WHERE d.accession = ?1 AND d.seq IS NULL
 ORDER BY d.sequence, d.file";

/// The documents of `accession` no attempt has held or closed for good: first sighting wins.
pub fn open_documents(
    db: &Connection,
    accession: &str,
) -> Result<Vec<DocumentToAsk>, FilingsError> {
    let mut statement = db.prepare(OPEN_DOCUMENTS)?;
    let rows = statement
        .query_map([accession], |row| {
            Ok(DocumentToAsk {
                accession: accession.to_owned(),
                file: row.get(0)?,
                lowest_cik: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<DocumentToAsk>, _>>()?;
    Ok(rows)
}

/// The accessions closed under `known`, each with the `closed_at` of its earliest close: a
/// manifest's permanent failure, or the document close that set `closed_seq`. A close `known`
/// does not hold reads open.
pub fn closed_filings_at(
    db: &Connection,
    known: Known,
) -> Result<std::collections::BTreeMap<String, String>, FilingsError> {
    let mut statement = db.prepare(CLOSED_FILINGS)?;
    let rows = statement
        .query_map(params![known.until(), known.through()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut closed = std::collections::BTreeMap::new();
    for (accession, at) in rows {
        closed.entry(accession).or_insert(at);
    }
    Ok(closed)
}

const CLOSED_FILINGS: &str = "SELECT target, closed_at FROM attempts
 WHERE kind = 'manifest' AND verdict = 'permanent_failure' AND closed_at IS NOT NULL
   AND (?1 IS NULL OR closed_at <= ?1) AND (?2 IS NULL OR seq <= ?2)
UNION ALL
SELECT f.accession, a.closed_at FROM filings f JOIN attempts a ON a.seq = f.closed_seq
 WHERE a.closed_at IS NOT NULL AND (?1 IS NULL OR a.closed_at <= ?1)
   AND (?2 IS NULL OR a.seq <= ?2)
 ORDER BY 2";

/// The payload a stored listing names, re-hashed on the way out.
pub fn read_blob(blobs: &BlobStore, hex: &str) -> Result<Vec<u8>, FilingsError> {
    let digest = blobs
        .named(hex)
        .ok_or_else(|| FilingsError::Absent(PathBuf::from(hex)))?;
    Ok(blobs.read_verified(&digest)?)
}

/// The last run started by `until`, for `ledger check`; its close only when made by `until`, and
/// the distinct rules and manifest versions its attempts closed by `until` were read under.
pub fn last_run(db: &Connection, until: &str) -> Result<Option<serde_json::Value>, FilingsError> {
    let found = db
        .query_row(
            "SELECT run_id, started_at, finished_at, exit, stopped_by, budget, planned, closed,
                    left_open
               FROM runs
              WHERE started_at <= ?1 ORDER BY started_at DESC LIMIT 1",
            [until],
            |row| {
                let finished: Option<String> = row.get(2)?;
                let closed = finished
                    .as_deref()
                    .is_some_and(|finished| finished <= until);
                Ok(serde_json::json!({
                    "run_id": row.get::<_, String>(0)?,
                    "started_at": row.get::<_, String>(1)?,
                    "finished_at": finished.filter(|_| closed),
                    "exit": row.get::<_, Option<i64>>(3)?.filter(|_| closed),
                    "stopped_by": row.get::<_, Option<String>>(4)?.filter(|_| closed),
                    "budget": row.get::<_, Option<i64>>(5)?,
                    "planned": row.get::<_, Option<i64>>(6)?.filter(|_| closed),
                    "closed": row.get::<_, Option<i64>>(7)?.filter(|_| closed),
                    "left_open": row.get::<_, Option<i64>>(8)?.filter(|_| closed),
                }))
            },
        )
        .optional()?;
    let Some(mut run) = found else {
        return Ok(None);
    };
    let run_id = run["run_id"].as_str().unwrap_or_default().to_owned();
    let distinct = |sql: &str| -> Result<Vec<String>, FilingsError> {
        let mut statement = db.prepare(sql)?;
        let found = statement
            .query_map([run_id.as_str(), until], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(found)
    };
    run["rules_versions"] = distinct(
        "SELECT DISTINCT rules_version FROM attempts
          WHERE run_id = ?1 AND rules_version IS NOT NULL AND closed_at <= ?2 ORDER BY 1",
    )?
    .into();
    run["manifest_versions"] = distinct(
        "SELECT DISTINCT f.manifest_version FROM filings f JOIN attempts a ON a.seq = f.manifest_seq
          WHERE a.run_id = ?1 AND a.closed_at <= ?2 ORDER BY 1",
    )?
    .into();
    Ok(Some(run))
}

/// A filing listed by `until` and not in [`closed_filings_at`]'s set for it. Its earliest index
/// day, that day's form and the lowest CIK of its rows listed by `until`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenFiling {
    pub accession: String,
    pub index_day: String,
    pub form: String,
    pub lowest_cik: String,
}

const OPEN_FILINGS: &str = "SELECT l.accession, l.index_day, l.form, l.cik
  FROM listings l JOIN attempts a ON a.seq = l.first_seq
 WHERE a.closed_at <= ?1
 ORDER BY l.index_day, l.accession, length(l.cik), l.cik";

/// Every filing listed by `until` that `closed` does not hold, oldest index day first, then
/// accession.
pub fn open_filings_at(
    db: &Connection,
    until: &str,
    closed: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<OpenFiling>, FilingsError> {
    let mut statement = db.prepare(OPEN_FILINGS)?;
    let rows = statement
        .query_map([until], |row| {
            Ok(OpenFiling {
                accession: row.get(0)?,
                index_day: row.get(1)?,
                form: row.get(2)?,
                lowest_cik: row.get(3)?,
            })
        })?
        .filter(|row| {
            row.as_ref()
                .map_or(true, |row| !closed.contains_key(&row.accession))
        })
        .collect::<Result<Vec<OpenFiling>, _>>()?;
    let mut open: std::collections::BTreeMap<String, OpenFiling> =
        std::collections::BTreeMap::new();
    for row in rows {
        match open.get_mut(&row.accession) {
            None => {
                open.insert(row.accession.clone(), row);
            }
            Some(first) => {
                let lower = (row.lowest_cik.len(), &row.lowest_cik)
                    < (first.lowest_cik.len(), &first.lowest_cik);
                if lower {
                    first.lowest_cik = row.lowest_cik;
                }
            }
        }
    }
    let mut open: Vec<OpenFiling> = open.into_values().collect();
    open.sort_by(|left, right| {
        (&left.index_day, &left.accession).cmp(&(&right.index_day, &right.accession))
    });
    Ok(open)
}

const FAILED_RUNS: &str = "SELECT CASE kind WHEN 'manifest' THEN target
                   ELSE substr(target, 1, instr(target, '/') - 1) END, count(DISTINCT run_id)
  FROM attempts
 WHERE kind IN ('manifest', 'document') AND verdict = 'transient_failure' AND closed_at <= ?1
 GROUP BY 1";

/// Per accession, the collect runs that closed a `transient_failure` on its manifest or one of
/// its documents by `until`.
pub fn transient_failure_runs_at(
    db: &Connection,
    until: &str,
) -> Result<std::collections::BTreeMap<String, u64>, FilingsError> {
    let mut statement = db.prepare(FAILED_RUNS)?;
    let rows = statement
        .query_map([until], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(accession, runs)| Ok((accession, counted(runs)?)))
        .collect()
}

/// The outcome, verdict and close of the last manifest attempt on `accession` closed by `until`, or `None`
/// when none was: "asked and failed" and "never asked" stay apart.
pub fn last_manifest_attempt(
    db: &Connection,
    accession: &str,
    until: &str,
) -> Result<Option<serde_json::Value>, FilingsError> {
    let found = db
        .query_row(
            "SELECT outcome, verdict, closed_at FROM attempts
              WHERE kind = 'manifest' AND target = ?1 AND closed_at <= ?2
              ORDER BY closed_at DESC, seq DESC LIMIT 1",
            [accession, until],
            |row| {
                Ok(serde_json::json!({
                    "outcome": row.get::<_, Option<String>>(0)?,
                    "verdict": row.get::<_, Option<String>>(1)?,
                    "closed_at": row.get::<_, String>(2)?,
                }))
            },
        )
        .optional()?;
    Ok(found)
}

/// The rows a usable manifest closed by `until` committed for `accession`, or `None`.
pub fn filed_at(
    db: &Connection,
    accession: &str,
    until: &str,
) -> Result<Option<serde_json::Value>, FilingsError> {
    let found = db
        .query_row(
            "SELECT f.form, f.period, f.filed_day, f.acceptance_raw, f.valid_at, f.valid_day,
                    f.valid_tz, f.observed_at, f.provenance, f.lowest_cik, f.manifest_seq,
                    f.manifest_version
               FROM filings f JOIN attempts a ON a.seq = f.manifest_seq
              WHERE f.accession = ?1 AND a.closed_at <= ?2",
            [accession, until],
            |row| {
                let valid_at: Option<String> = row.get(4)?;
                let valid_day: Option<String> = row.get(5)?;
                let valid_tz: Option<String> = row.get(6)?;
                Ok(serde_json::json!({
                    "form": row.get::<_, String>(0)?,
                    "period": row.get::<_, Option<String>>(1)?,
                    "filed_day": row.get::<_, String>(2)?,
                    "acceptance_raw": row.get::<_, Option<String>>(3)?,
                    "valid": match valid_at {
                        Some(at) => serde_json::json!({"at": at}),
                        None => serde_json::json!({"day": valid_day, "tz": valid_tz}),
                    },
                    "observed_at": row.get::<_, String>(7)?,
                    "provenance": row.get::<_, String>(8)?,
                    "lowest_cik": row.get::<_, String>(9)?,
                    "manifest_seq": row.get::<_, i64>(10)?,
                    "manifest_version": row.get::<_, String>(11)?,
                }))
            },
        )
        .optional()?;
    let Some(mut filed) = found else {
        return Ok(None);
    };
    let mut filers = db.prepare(
        "SELECT cik, name, sic, state_of_incorporation, former_names FROM filers
          WHERE accession = ?1 ORDER BY length(cik), cik",
    )?;
    let filers = filers
        .query_map([accession], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut read = Vec::with_capacity(filers.len());
    for (cik, name, sic, state, former) in filers {
        let former: serde_json::Value =
            serde_json::from_str(&former).map_err(|why| FilingsError::Unparseable {
                what: format!("the former names of {cik} in {accession}"),
                why: why.to_string(),
            })?;
        read.push(serde_json::json!({
            "cik": cik,
            "name": name,
            "sic": sic,
            "state_of_incorporation": state,
            "former_names": former,
        }));
    }
    filed["filers"] = read.into();
    let mut documents = db.prepare(
        "SELECT file, type, sequence FROM documents WHERE accession = ?1 ORDER BY sequence, file",
    )?;
    let documents = documents
        .query_map([accession], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut read = Vec::with_capacity(documents.len());
    for (file, kind, sequence) in documents {
        let last = last_document_attempt(db, &format!("{accession}/{file}"), until)?;
        read.push(serde_json::json!({
            "file": file,
            "type": kind,
            "sequence": sequence,
            "last_attempt": last,
        }));
    }
    filed["documents"] = read.into();
    Ok(Some(filed))
}

/// The greatest `seq` at or below which every attempt is closed, 0 for an empty log: the prefix
/// `filings show --through-seq` may name, which no later commit changes.
pub fn seq_high_water(db: &Connection) -> Result<i64, FilingsError> {
    Ok(db.query_row(
        "SELECT coalesce((SELECT min(seq) - 1 FROM attempts WHERE closed_at IS NULL),
                         (SELECT max(seq) FROM attempts), 0)",
        [],
        |row| row.get(0),
    )?)
}

/// A `listings` row with its first attempt's `received_at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListingRow {
    pub index_day: NaiveDate,
    pub cik: String,
    pub accession: String,
    pub form: String,
    pub filed_day: NaiveDate,
    pub first_seq: i64,
    pub received: Option<String>,
}

/// Every `listings` row first listed at or below `through`.
pub fn listings_through(db: &Connection, through: i64) -> Result<Vec<ListingRow>, FilingsError> {
    let mut statement = db.prepare(
        "SELECT l.index_day, l.cik, l.accession, l.form, l.filed_day, l.first_seq, a.received_at
           FROM listings l JOIN attempts a ON a.seq = l.first_seq
          WHERE l.first_seq <= ?1
          ORDER BY l.index_day, l.accession, length(l.cik), l.cik",
    )?;
    let rows = statement
        .query_map([through], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut listed = Vec::with_capacity(rows.len());
    for (index_day, cik, accession, form, filed_day, first_seq, received) in rows {
        listed.push(ListingRow {
            index_day: day_of(&index_day)?,
            cik,
            accession,
            form,
            filed_day: day_of(&filed_day)?,
            first_seq,
            received,
        });
    }
    Ok(listed)
}

/// A `filings` row with its manifest attempt's `received_at`, the fetch the header fields date by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilingRow {
    pub accession: String,
    pub form: String,
    pub period: Option<String>,
    pub valid_at: Option<String>,
    pub valid_day: Option<String>,
    pub valid_tz: Option<String>,
    pub observed_at: String,
    pub provenance: String,
    pub fetched: Option<String>,
}

/// Every `filings` row whose manifest attempt is at or below `through`.
pub fn filings_through(db: &Connection, through: i64) -> Result<Vec<FilingRow>, FilingsError> {
    let mut statement = db.prepare(
        "SELECT f.accession, f.form, f.period, f.valid_at, f.valid_day, f.valid_tz, f.observed_at,
                f.provenance, a.received_at
           FROM filings f JOIN attempts a ON a.seq = f.manifest_seq
          WHERE f.manifest_seq <= ?1 ORDER BY f.accession",
    )?;
    let rows = statement
        .query_map([through], |row| {
            Ok(FilingRow {
                accession: row.get(0)?,
                form: row.get(1)?,
                period: row.get(2)?,
                valid_at: row.get(3)?,
                valid_day: row.get(4)?,
                valid_tz: row.get(5)?,
                observed_at: row.get(6)?,
                provenance: row.get(7)?,
                fetched: row.get(8)?,
            })
        })?
        .collect::<Result<Vec<FilingRow>, _>>()?;
    Ok(rows)
}

/// A `filers` row, `former_names` parsed.
#[derive(Debug, Clone, PartialEq)]
pub struct FilerRow {
    pub name: String,
    pub sic: Option<String>,
    pub state_of_incorporation: Option<String>,
    pub former_names: serde_json::Value,
}

pub fn filer(
    db: &Connection,
    accession: &str,
    cik: &str,
) -> Result<Option<FilerRow>, FilingsError> {
    let found = db
        .query_row(
            "SELECT name, sic, state_of_incorporation, former_names FROM filers
              WHERE accession = ?1 AND cik = ?2",
            [accession, cik],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((name, sic, state_of_incorporation, former)) = found else {
        return Ok(None);
    };
    let former_names = serde_json::from_str(&former).map_err(|why| FilingsError::Unparseable {
        what: format!("the former names of {cik} in {accession}"),
        why: why.to_string(),
    })?;
    Ok(Some(FilerRow {
        name,
        sic,
        state_of_incorporation,
        former_names,
    }))
}

/// A `documents` row and, when its `seq` is at or below the bound, the attempt that closed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentRow {
    pub file: String,
    pub kind: String,
    pub sequence: i64,
    pub closed: Option<ClosedDocument>,
}

/// The closing attempt of a document: its verdict, cut, blob and headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedDocument {
    pub verdict: Option<String>,
    pub truncated: Option<bool>,
    pub raw_blob: Option<String>,
    pub bytes: Option<i64>,
    pub stored_bytes: Option<i64>,
    pub headers: Option<String>,
}

/// The `documents` rows of `accession`, each closed only by an attempt at or below `through`.
pub fn documents_through(
    db: &Connection,
    accession: &str,
    through: i64,
) -> Result<Vec<DocumentRow>, FilingsError> {
    let mut statement = db.prepare(
        "SELECT d.file, d.type, d.sequence, a.seq, a.verdict, a.truncated, a.raw_blob, b.bytes,
                b.stored_bytes, a.response_headers
           FROM documents d
           LEFT JOIN attempts a ON a.seq = d.seq AND d.seq <= ?2
           LEFT JOIN blobs b ON b.digest = a.raw_blob
          WHERE d.accession = ?1 ORDER BY d.sequence, d.file",
    )?;
    let rows = statement
        .query_map(params![accession, through], |row| {
            let closed = row.get::<_, Option<i64>>(3)?.is_some();
            Ok(DocumentRow {
                file: row.get(0)?,
                kind: row.get(1)?,
                sequence: row.get(2)?,
                closed: closed
                    .then(|| -> rusqlite::Result<ClosedDocument> {
                        Ok(ClosedDocument {
                            verdict: row.get(4)?,
                            truncated: row.get(5)?,
                            raw_blob: row.get(6)?,
                            bytes: row.get(7)?,
                            stored_bytes: row.get(8)?,
                            headers: row.get(9)?,
                        })
                    })
                    .transpose()?,
            })
        })?
        .collect::<Result<Vec<DocumentRow>, _>>()?;
    Ok(rows)
}

/// The last attempt of `kind` on `target` closed at or below `through`, or `None`: "asked and
/// failed" and "never asked" stay apart.
pub fn last_attempt_through(
    db: &Connection,
    kind: Kind,
    target: &str,
    through: i64,
) -> Result<Option<serde_json::Value>, FilingsError> {
    let found = db
        .query_row(
            "SELECT outcome, verdict, status, closed_at FROM attempts
              WHERE kind = ?1 AND target = ?2 AND closed_at IS NOT NULL AND seq <= ?3
              ORDER BY seq DESC LIMIT 1",
            params![kind.name(), target, through],
            |row| {
                Ok(serde_json::json!({
                    "kind": kind.name(),
                    "outcome": row.get::<_, Option<String>>(0)?,
                    "verdict": row.get::<_, Option<String>>(1)?,
                    "status": row.get::<_, Option<i64>>(2)?,
                    "closed_at": row.get::<_, String>(3)?,
                }))
            },
        )
        .optional()?;
    Ok(found)
}

/// The last document attempt on `target` closed by `until`, or `None`: "asked and failed" and
/// "never asked" stay apart, as for a manifest.
fn last_document_attempt(
    db: &Connection,
    target: &str,
    until: &str,
) -> Result<Option<serde_json::Value>, FilingsError> {
    let found = db
        .query_row(
            "SELECT outcome, verdict, status, truncated, closed_at FROM attempts
              WHERE kind = 'document' AND target = ?1 AND closed_at <= ?2
              ORDER BY closed_at DESC, seq DESC LIMIT 1",
            [target, until],
            |row| {
                Ok(serde_json::json!({
                    "outcome": row.get::<_, Option<String>>(0)?,
                    "verdict": row.get::<_, Option<String>>(1)?,
                    "status": row.get::<_, Option<i64>>(2)?,
                    "truncated": row.get::<_, Option<bool>>(3)?,
                    "closed_at": row.get::<_, String>(4)?,
                }))
            },
        )
        .optional()?;
    Ok(found)
}

/// A held document with no `sections` row under a version: its blob, its filing's form, whether
/// its body was cut at the limit, and when its earliest usable attempt closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToCut {
    pub raw_blob: String,
    pub form: String,
    pub truncated: bool,
    pub closed_at: Option<String>,
}

/// Every document closed `usable` that its form's rule reads (the primary, typed as its filing's
/// form, and the rule's exhibits; the primary alone for a form with no rule), with no `business`
/// row under `extract_version`, once per (blob, form): truncated when any attempt stored the
/// blob truncated, as the key holds no `truncated`.
pub fn documents_to_cut(
    db: &Connection,
    extract_version: &str,
    rules: &Rules,
) -> Result<Vec<ToCut>, FilingsError> {
    let mut statement = db.prepare(
        "SELECT a.raw_blob, f.form, d.type, max(coalesce(a.truncated, 0)), min(a.closed_at)
           FROM documents d JOIN filings f ON f.accession = d.accession
           JOIN attempts a ON a.seq = d.seq
          WHERE a.verdict = 'usable' AND a.raw_blob IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM sections s
                             WHERE s.raw_blob = a.raw_blob AND s.form = f.form
                               AND s.extract_version = ?1 AND s.section = 'business')
          GROUP BY a.raw_blob, f.form, d.type",
    )?;
    let rows = statement
        .query_map([extract_version], |row| {
            Ok((
                row.get::<_, String>(2)?,
                ToCut {
                    raw_blob: row.get(0)?,
                    form: row.get(1)?,
                    truncated: row.get(3)?,
                    closed_at: row.get(4)?,
                },
            ))
        })?
        .collect::<Result<Vec<(String, ToCut)>, _>>()?;
    let mut planned: BTreeMap<(String, String), ToCut> = BTreeMap::new();
    for (kind, cut) in rows {
        let read = rules
            .rule_for(&cut.form)
            .map_or(kind == cut.form, |rule| rule.reads(&cut.form, &kind));
        if !read {
            continue;
        }
        match planned.entry((cut.raw_blob.clone(), cut.form.clone())) {
            Entry::Vacant(slot) => {
                slot.insert(cut);
            }
            Entry::Occupied(mut held) => {
                let held = held.get_mut();
                held.truncated |= cut.truncated;
                held.closed_at = [held.closed_at.take(), cut.closed_at]
                    .into_iter()
                    .flatten()
                    .min();
            }
        }
    }
    Ok(planned.into_values().collect())
}

/// One `sections` row; the span's columns are `None` for a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionRow {
    pub verdict: String,
    pub refusal: Option<String>,
    pub method: Option<String>,
    pub start_byte: Option<i64>,
    pub end_byte: Option<i64>,
    pub text_sha256: Option<String>,
    pub text_bytes: Option<i64>,
    pub words: Option<i64>,
    pub document_words: Option<i64>,
}

/// Writes the row of (`raw_blob`, `form`, `extract_version`); a second one fails on the key.
pub fn insert_section(
    db: &Connection,
    cut: &ToCut,
    extract_version: &str,
    row: &SectionRow,
) -> Result<(), FilingsError> {
    db.execute(
        "INSERT INTO sections (raw_blob, form, extract_version, section, verdict, refusal, method,
                               start_byte, end_byte, text_sha256, text_bytes, words,
                               document_words)
         VALUES (?1, ?2, ?3, 'business', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            cut.raw_blob,
            cut.form,
            extract_version,
            row.verdict,
            row.refusal,
            row.method,
            row.start_byte,
            row.end_byte,
            row.text_sha256,
            row.text_bytes,
            row.words,
            row.document_words,
        ],
    )?;
    Ok(())
}

const SECTION_COLUMNS: &str = "s.verdict, s.refusal, s.method, s.start_byte, s.end_byte,
    s.text_sha256, s.text_bytes, s.words, s.document_words";

fn section_row(row: &rusqlite::Row<'_>, from: usize) -> rusqlite::Result<SectionRow> {
    Ok(SectionRow {
        verdict: row.get(from)?,
        refusal: row.get(from + 1)?,
        method: row.get(from + 2)?,
        start_byte: row.get(from + 3)?,
        end_byte: row.get(from + 4)?,
        text_sha256: row.get(from + 5)?,
        text_bytes: row.get(from + 6)?,
        words: row.get(from + 7)?,
        document_words: row.get(from + 8)?,
    })
}

/// The `business` row of a blob read as `form` under one version, whenever it was written: the
/// caller bounds the document, and the row is a function of its bytes and the version.
pub fn section_of(
    db: &Connection,
    raw_blob: &str,
    form: &str,
    extract_version: &str,
) -> Result<Option<SectionRow>, FilingsError> {
    let found = db
        .query_row(
            &format!(
                "SELECT {SECTION_COLUMNS} FROM sections s
                  WHERE s.raw_blob = ?1 AND s.form = ?2 AND s.extract_version = ?3
                    AND s.section = 'business'"
            ),
            params![raw_blob, form, extract_version],
            |row| section_row(row, 0),
        )
        .optional()?;
    Ok(found)
}

/// A `business` row with its filing: the filer it is grouped by and the period it is ordered by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiledSection {
    pub cik: String,
    pub accession: String,
    pub form: String,
    pub period: Option<String>,
    pub raw_blob: String,
    pub row: SectionRow,
}

/// Every `business` row under one version, once per filing whose primary document is its blob.
pub fn sections_of_version(
    db: &Connection,
    extract_version: &str,
) -> Result<Vec<FiledSection>, FilingsError> {
    let mut statement = db.prepare(&format!(
        "SELECT f.lowest_cik, f.accession, f.form, f.period, s.raw_blob, {SECTION_COLUMNS}
           FROM sections s JOIN attempts a ON a.raw_blob = s.raw_blob AND a.verdict = 'usable'
           JOIN documents d ON d.seq = a.seq
           JOIN filings f ON f.accession = d.accession AND d.type = f.form AND f.form = s.form
          WHERE s.extract_version = ?1 AND s.section = 'business'
          ORDER BY f.lowest_cik, f.period, f.accession"
    ))?;
    let rows = statement
        .query_map([extract_version], |row| {
            Ok(FiledSection {
                cik: row.get(0)?,
                accession: row.get(1)?,
                form: row.get(2)?,
                period: row.get(3)?,
                raw_blob: row.get(4)?,
                row: section_row(row, 5)?,
            })
        })?
        .collect::<Result<Vec<FiledSection>, _>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn run() -> RunId {
        RunId::new("filings-test")
    }

    fn test_lag() -> MeasuredLag {
        MeasuredLag {
            probe_id: "a test probe".to_owned(),
            probes: 1,
            leaks: 0,
            seconds: 1,
        }
    }

    /// Mutation 2026-11-27, any `user_version` accepted: red here.
    #[test]
    fn a_store_is_created_once_and_another_version_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        drop(Writer::open(temp.path(), &run())?);
        drop(Writer::open(temp.path(), &run())?);
        let version = |db: &Connection| -> rusqlite::Result<i64> {
            db.query_row("PRAGMA user_version", [], |row| row.get(0))
        };
        let created = version(&open_read(temp.path())?)?;
        let refused_at = |found: i64| -> Result<[Option<&str>; 2], Box<dyn std::error::Error>> {
            connect(&temp.path().join(LOG), OpenFlags::default())?
                .execute_batch(&format!("PRAGMA user_version = {found}"))?;
            let refused = Writer::open(temp.path(), &run()).err();
            let read = open_read(temp.path()).err();
            Ok([refused, read].map(|why| why.map(|why| why.code().name())))
        };
        let refused = [refused_at(1)?, refused_at(4)?];
        let mismatch = Some("input_schema_mismatch");
        assert_eq!(
            (created, refused),
            (3, [[mismatch, mismatch], [mismatch, mismatch]])
        );
        Ok(())
    }

    /// A store written before step 15 is read by no reader until a writer adds `sections`, and
    /// the writer keeps every row. Mutation 2026-12-01, the version 2 arm removed: red here.
    #[test]
    fn a_version_2_store_is_brought_to_3_by_a_writer_and_keeps_its_rows() -> TestResult {
        let temp = TempDir::new()?;
        let log = temp.path().join(LOG);
        let before = connect(&log, OpenFlags::default())?;
        before.execute_batch(&format!("{SCHEMA} PRAGMA user_version = 2;"))?;
        before.execute(
            "INSERT INTO blobs (digest, bytes, stored_bytes) VALUES ('kept', 1, 1)",
            [],
        )?;
        drop(before);
        let unread = open_read(temp.path()).err().map(|why| why.code().name());
        drop(Writer::open(temp.path(), &run())?);
        let db = open_read(temp.path())?;
        let kept: String = db.query_row("SELECT digest FROM blobs", [], |row| row.get(0))?;
        let sections: i64 = db.query_row("SELECT count(*) FROM sections", [], |row| row.get(0))?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        assert_eq!(
            (unread, kept.as_str(), sections, version),
            (Some("input_schema_mismatch"), "kept", 0, 3)
        );
        Ok(())
    }

    /// Mutation 2026-11-27, `WRITE_POLICY` `RawUntilDictionary`: red here.
    #[test]
    fn a_filings_store_writes_every_payload_as_a_plain_frame() -> TestResult {
        let temp = TempDir::new()?;
        let writer = Writer::open(temp.path(), &run())?;
        let stored = writer.put(b"a payload of the filings store")?;
        let blobs = writer.blobs();
        assert_eq!(
            (
                blobs.path_of(&stored.digest).exists(),
                std::fs::metadata(blobs.compressed_path_of(&stored.digest))?.len(),
            ),
            (false, stored.stored_bytes)
        );
        Ok(())
    }

    /// `EXPLAIN QUERY PLAN` of the ledger and planner reads names each index. Mutations 2026-11-27,
    /// `attempts_by_target` dropped from the schema; 2026-11-28, `listings_by_accession`
    /// dropped: red here.
    #[test]
    fn each_ledger_read_uses_its_index() -> TestResult {
        let temp = TempDir::new()?;
        let writer = Writer::open(temp.path(), &run())?;
        let plan = |sql: &str| -> rusqlite::Result<String> {
            let mut statement = writer.db().prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let unbound = vec![Option::<String>::None; statement.parameter_count()];
            let details = statement
                .query_map(rusqlite::params_from_iter(unbound), |row| {
                    row.get::<_, String>(3)
                })?
                .collect::<Result<Vec<String>, _>>()?;
            Ok(details.join("; "))
        };
        let reads = [INDEX_ATTEMPTS, HELD_LISTINGS];
        for read in reads {
            let plan = plan(read)?;
            assert!(plan.contains("attempts_by_target"), "{plan}");
        }
        let manifests = plan(FILINGS_TO_ASK)?;
        assert!(
            manifests.contains("listings_by_accession") && manifests.contains("attempts_by_target"),
            "{manifests}"
        );
        let documents = plan(OPEN_DOCUMENTS)?;
        assert!(
            documents.contains("sqlite_autoindex_documents_1"),
            "{documents}"
        );
        let closed = plan(CLOSED_FILINGS)?;
        assert!(closed.contains("attempts_by_target"), "{closed}");
        Ok(())
    }

    /// The store refuses a row its keys or CHECKs exclude, and a slot whose described request is
    /// not the one sent. Mutations 2026-11-27, each red here: both pragmas dropped (foreign keys
    /// off); the `forms` CHECK dropped; the slot's window check dropped. Mutations 2026-11-28, each
    /// red here: the `runs.stopped_by`, `runs.budget` and `runs.planned` CHECKs dropped. Mutations
    /// 2026-11-28, each red here: the `rules_version`, `valid_at` and `valid_tz` CHECKs, the
    /// `runs.closed` CHECK and the `filers` foreign key dropped; `document` left out of the kind
    /// CHECK; the `documents.seq` and `filings.closed_seq` foreign keys dropped. Since 2026-11-29
    /// the two `runs.lag_*` `NOT NULL`s; no `CHECK` on the seconds, which `pit` refuses below 0.
    #[test]
    fn the_store_refuses_a_row_its_schema_or_its_slot_does_not_describe() -> TestResult {
        let temp = TempDir::new()?;
        let mut writer = Writer::open(temp.path(), &run())?;
        writer.start_run(DateTime::UNIX_EPOCH, 0, &test_lag())?;
        let refused = |sql: &str| writer.db().execute(sql, []).is_err();
        let orphan = refused(
            "INSERT INTO listings (index_day, cik, accession, form, filed_day, first_seq)
             VALUES ('2026-11-10', '1', '0000000001-26-000001', '10-K', '2026-11-10', 99)",
        );
        let robots_with_forms = refused(
            "INSERT INTO attempts (attempt_id, run_id, kind, target, url, forms, body_limit,
                                   opened_at)
             VALUES ('a', 'filings-test', 'robots', 'h', 'u', '[]', 1, 't')",
        );
        let runs = [
            "UPDATE runs SET stopped_by = 'bogus'",
            "UPDATE runs SET budget = -1",
            "UPDATE runs SET planned = -1",
            "UPDATE runs SET closed = -1",
            "UPDATE runs SET left_open = -1",
            "UPDATE runs SET lag_seconds = NULL",
            "UPDATE runs SET lag_probe_id = NULL",
        ]
        .map(refused);
        let attempt = |id: &str, kind: &str, rules: &str| {
            format!(
                "INSERT INTO attempts (attempt_id, run_id, kind, target, url, body_limit,
                                       opened_at, rules_version)
                 VALUES ('{id}', 'filings-test', '{kind}', 'x', 'u', 1, 't', {rules})"
            )
        };
        let rules_versions = [
            refused(&attempt("m0", "manifest", "NULL")),
            refused(&attempt("r1", "robots", "'r'")),
            refused(&attempt("m1", "manifest", "'r'")),
        ];
        let filing = |accession: &str, valid: &str| {
            format!(
                "INSERT INTO filings (accession, form, filed_day, valid_at, valid_day, valid_tz,
                                      observed_at, provenance, lowest_cik, manifest_seq,
                                      manifest_version)
                 SELECT '{accession}', '10-K', '2026-11-10', {valid}, 't', 'vendor_archive', '1',
                        seq, 'v' FROM attempts WHERE attempt_id = 'm1'"
            )
        };
        let filings = [
            refused(&filing("a", "'t', '2026-11-10', 'America/New_York'")),
            refused(&filing("b", "NULL, NULL, NULL")),
            refused(&filing("c", "NULL, '2026-11-10', NULL")),
            refused(&filing("d", "'t', NULL, NULL")),
        ];
        let orphans = [
            "INSERT INTO filers (accession, cik, name, former_names) VALUES ('z', '1', 'n', '[]')",
            "INSERT INTO documents (accession, file, type, sequence) VALUES ('z', 'f', 'T', 1)",
        ]
        .map(refused);
        let (document, bogus) = (
            attempt("d1", "document", "NULL"),
            attempt("b1", "bogus", "NULL"),
        );
        let closes = [
            document.as_str(),
            bogus.as_str(),
            "INSERT INTO documents (accession, file, type, sequence) VALUES ('d', 'f', 'T', 1)",
            "UPDATE documents SET seq = 999 WHERE accession = 'd'",
            "UPDATE filings SET closed_seq = 999 WHERE accession = 'd'",
        ]
        .map(refused);
        let listing = crate::discover::listing_ask(sec_edgar::Quarter::of(NaiveDate::MIN));
        let sent = crate::discover::request(&listing, news_provider::Provenance::LiveIngest);
        let at = ObservationTime::new(DateTime::UNIX_EPOCH);
        let other = writer
            .open_slot(crate::discover::robots_ask(), &sent, 0, at)
            .is_err();
        assert_eq!(
            (
                orphan,
                robots_with_forms,
                runs,
                rules_versions,
                filings,
                orphans,
                closes,
                other
            ),
            (
                true,
                true,
                [true; 7],
                [true, true, false],
                [true, true, true, false],
                [true; 2],
                [false, true, false, true, true],
                true
            )
        );
        Ok(())
    }
    /// A document's close is written once: a second close of a closed row fails and keeps the
    /// first `seq`, and a filing already closed keeps its `closed_seq` when another row closes.
    #[test]
    fn a_documents_close_is_written_once() -> TestResult {
        let temp = TempDir::new()?;
        let mut writer = Writer::open(temp.path(), &run())?;
        writer.start_run(DateTime::UNIX_EPOCH, 0, &test_lag())?;
        writer.db().execute_batch(
            "INSERT INTO attempts (attempt_id, run_id, kind, target, url, body_limit, opened_at,
                                   rules_version)
             VALUES ('m', 'filings-test', 'manifest', 'a', 'u', 1, 't', 'r');
             INSERT INTO attempts (attempt_id, run_id, kind, target, url, body_limit, opened_at)
             VALUES ('d1', 'filings-test', 'document', 'a/f', 'u', 1, 't'),
                    ('d2', 'filings-test', 'document', 'a/f', 'u', 1, 't'),
                    ('d3', 'filings-test', 'document', 'a/g', 'u', 1, 't');
             INSERT INTO filings (accession, form, filed_day, valid_at, valid_day, valid_tz,
                                  observed_at, provenance, lowest_cik, manifest_seq,
                                  manifest_version)
             SELECT 'a', '10-K', '2026-11-10', 't', NULL, NULL, 't', 'vendor_archive', '1', seq,
                    'v' FROM attempts WHERE attempt_id = 'm';
             INSERT INTO documents (accession, file, type, sequence) VALUES ('a', 'f', '10-K', 1);",
        )?;
        let document = |file: &str| DocumentToAsk {
            accession: "a".to_owned(),
            file: file.to_owned(),
            lowest_cik: "1".to_owned(),
        };
        let transaction = writer.db.transaction()?;
        close_document(&transaction, &AttemptId::recorded("d1"), &document("f"))?;
        let again = close_document(&transaction, &AttemptId::recorded("d2"), &document("f"));
        transaction.execute(
            "INSERT INTO documents (accession, file, type, sequence) VALUES ('a', 'g', 'EX-1', 2)",
            [],
        )?;
        close_document(&transaction, &AttemptId::recorded("d3"), &document("g"))?;
        let first: (bool, bool) = transaction.query_row(
            "SELECT (SELECT seq FROM documents WHERE file = 'f') = a.seq,
                    (SELECT closed_seq FROM filings) = a.seq
               FROM attempts a WHERE a.attempt_id = 'd1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!((again.is_err(), first), (true, (true, true)));
        Ok(())
    }
}
