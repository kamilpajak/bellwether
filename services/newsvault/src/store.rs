//! The commit log, the `seq` assigner and the one door an item enters by. The blob layout is
//! architecture.md section 3.9, the partition key section 10 D3 and the ledger row section 3.2;
//! none is restated.
//!
//! An item with no closed attempt:
//!
//! ```compile_fail
//! use newsvault::store::{Committer, ItemRow};
//! # fn illegal(committer: &mut Committer, rows: &[ItemRow], at: pit::ObservationTime) {
//! let _committed = committer.record(rows, at); // E0061: an argument is missing
//! # }
//! ```
//!
//! **The positive control for the block above.** A `compile_fail` block passes whenever its
//! snippet stops compiling for *any* reason, so on its own it tests "this does not compile" and
//! not "an item needs a closed attempt". This block carries the same `use` line and the legal
//! form. Same pairing, same reason, as `pit`'s and `news-provider`'s pairs - architecture.md
//! section 8 rows R2 and R4.
//!
//! ```no_run
//! use newsvault::store::{Committer, ItemRow};
//! # use canon::digest::{item_id, story_id, ItemFields};
//! # use canon::Stamp;
//! # use chrono::DateTime;
//! # use news_provider::{Baseline, Counts, Outcome, Provenance, RawResponse, Request, RequestPhase,
//! #                     RunId, SourceId, TargetWindow, ValidSource, Verdict};
//! # use pit::datedness::Published;
//! # use pit::{ObservationTime, ValidTime};
//! # fn legal(root: std::path::PathBuf) -> Result<(), Box<dyn std::error::Error>> {
//! let run = RunId::new("2026-11-13T00:00:00Z");
//! let mut committer = Committer::open(root, &run)?;
//! let request = Request {
//!     source: SourceId::new("edgar_press"),
//!     target_window: TargetWindow::new("2026-11-10"),
//!     phase: RequestPhase::Index,
//!     provenance: Provenance::LiveIngest,
//!     url: "https://example.test/filing".to_owned(),
//!     headers: Vec::new(),
//!     params: Vec::new(),
//!     universe_version: canon::FileDigest::of(b"{}"),
//!     listed_date: None,
//!     names_ticker: false,
//!     hosts_version: None,
//!     extract_version: None,
//! };
//! let at = ObservationTime::new(DateTime::UNIX_EPOCH);
//! let raw = committer.put_blob(b"{}")?;
//! let mut slot = news_provider::open_slot(&mut committer, &request, None, None, &run, 0, at)?;
//! let answer = RawResponse::new(slot.attempt_id().clone(), 200, b"{}".to_vec(), at, at);
//! let counts = Counts { vendor_rows: 1, listing_unusable: 0, robots_disallowed: 0 };
//! let outcome = Outcome::decide(&Verdict::Usable, counts, &Baseline::from_trailing_ok(&[1]));
//! let closed = slot.close(&mut committer, outcome, &Ok(answer), at)?;
//! let rows = [ItemRow {
//!     item_id: item_id(&ItemFields {
//!         source: "edgar_press",
//!         source_item_id: "0000320193-26-000071",
//!         url: "https://example.test/filing",
//!         valid: Stamp::Instant(DateTime::UNIX_EPOCH),
//!         title: "A filing",
//!         body_ref: None,
//!     })
//!     .map_err(|failure| failure.to_string())?,
//!     story_id: story_id("edgar_press", "0000320193-26-000071")
//!         .map_err(|failure| failure.to_string())?,
//!     doc_id: None,
//!     valid: Published::At(ValidTime::new(DateTime::UNIX_EPOCH)),
//!     valid_raw: "19700101000000".to_owned(),
//!     valid_field: "ACCEPTANCE-DATETIME".to_owned(),
//!     valid_source: ValidSource::VendorPublished,
//!     observed: at,
//!     raw_blob: raw,
//!     body_blob: None,
//! }];
//! let _committed = committer.record(closed, None, &rows, at)?;
//! # Ok(())
//! # }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use canon::{Digest, FileDigest};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use news_provider::request::RequestPhase;
use news_provider::{
    AttemptEvent, AttemptReceipt, AttemptSlot, Closing, Cost, Deferred, LedgerError, OpenDeferred,
    Opening, OutcomeKind, Payload, ReleasedCut, Relisted, RunId, Sink, SourceId, TargetWindow,
    ValidSource, Verdict, WireRequest,
};
use pit::datedness::{Datedness, Published};
use pit::{ObservationTime, Visibility};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use vault_core::blobs::{BlobDigest, BlobStore, Dictionary, WritePolicy};
use vault_core::lease::Lease;
use vault_core::sqlite::{connect, read_only};
use vault_core::{BlobError, LeaseError};

use crate::cmd_robots::ROBOTS_SOURCE;

pub(crate) const LOCK_FILE: &str = "LOCK";
/// The layout, in one place because a reader and the writer may not disagree about it.
pub const COMMIT_LOG: &str = "commit.sqlite3";
pub const RUNS_DIR: &str = "runs";
pub const ITEMS_DIR: &str = "items";
/// Where a hashed collect input is kept under its own digest, so a run that dated items by a
/// measured lag keeps the bytes that stated it.
pub const POLICY_DIR: &str = "policy";
const BLOB_DIR: &str = "blobs";
/// The news store's blob policy: architecture.md section 3.9, row "compression".
const WRITE_POLICY: WritePolicy = WritePolicy::RawUntilDictionary;
/// One constant for the label `record` writes and `ok_vendor_rows` reads, so the two cannot drift.
const OUTCOME_OK: &str = "ok";
/// Statuses a permanent failure is not held under: owner decision of 2026-11-15 (§10).
pub(crate) const REDIRECTS: std::ops::RangeInclusive<u16> = 300..=399;
/// The one 3xx a provider follows (`Provider::redirect_to_follow`).
const MOVED_PERMANENTLY: u16 = 301;

/// Per connection, so set on every open and never part of a schema version.
const CONNECTION: &str = "
PRAGMA foreign_keys = ON;
PRAGMA synchronous = FULL;
";
/// SQLite's name for a database that is no file.
const IN_MEMORY: &str = ":memory:";

/// The `PRAGMA user_version` this build writes. [`require_current_version`] accepts it alone;
/// [`refuse_an_unreadable_version`] accepts 0 to it, each version below it of that version's shape
/// and this one holding both dictionary tables.
pub const SCHEMA_VERSION: i32 = 18;

/// Version `i + 1` is reached from version `i` by `MIGRATIONS[i]`, run by [`migrate`] with
/// foreign keys off, as SQLite's twelve-step table rebuild (lang_altertable.html) requires.
const MIGRATIONS: [&str; 18] = [
    "
-- The hosts file a run was admitted under: architecture.md section 2's `hosts_version` row. NULL
-- for a provider that reads no hosts file.
ALTER TABLE attempts ADD COLUMN hosts_version TEXT;
-- A CHECK cannot be altered in place, so `items` is rebuilt. The evidence columns stay nullable:
-- a row committed at user_version 0 has none, and an invented value is the empty fallback.
CREATE TABLE items_v1 (
    seq               INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id           TEXT NOT NULL,
    story_id          TEXT NOT NULL,
    doc_id            TEXT,
    attempt_id        TEXT NOT NULL REFERENCES attempts(attempt_id),
    valid_at          TEXT,
    valid_day         TEXT,
    valid_tz          TEXT,
    -- A publication MINUTE as its first microsecond, the text `item_id` digests beside the tag
    -- `minute`. Never in `valid_at`, where a reader would take it for the instant at :00.
    valid_minute      TEXT,
    valid_refused     TEXT,
    observed_at       TEXT NOT NULL,
    valid_disputed    INTEGER NOT NULL,
    earliest_valid_at TEXT,
    raw_blob          TEXT NOT NULL REFERENCES blobs(digest),
    body_blob         TEXT REFERENCES blobs(digest),
    committed_at      TEXT NOT NULL,
    valid_raw         TEXT,
    valid_field       TEXT,
    valid_source      TEXT,
    UNIQUE(item_id, attempt_id),
    CHECK ((valid_at IS NOT NULL) + (valid_day IS NOT NULL) + (valid_minute IS NOT NULL)
           + (valid_refused IS NOT NULL) = 1),
    CHECK ((valid_day IS NULL) = (valid_tz IS NULL)),
    CHECK (valid_source IN ('vendor_published', 'our_extraction'))
);
INSERT INTO items_v1
    (seq, item_id, story_id, doc_id, attempt_id, valid_at, valid_day, valid_tz, valid_refused,
     observed_at, valid_disputed, earliest_valid_at, raw_blob, body_blob, committed_at)
SELECT seq, item_id, story_id, doc_id, attempt_id, valid_at, valid_day, valid_tz, valid_refused,
       observed_at, valid_disputed, earliest_valid_at, raw_blob, body_blob, committed_at
FROM items;
DROP TABLE items;
ALTER TABLE items_v1 RENAME TO items;
CREATE INDEX items_by_story ON items(story_id);
CREATE INDEX items_by_doc ON items(doc_id);
",
    "
-- One row per answered robots.txt fetch: architecture.md section 3.1's robots table. A blob only
-- when the answer is `present`, which `RobotsAnswer` holds and no CHECK repeats.
CREATE TABLE robots (
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(attempt_id),
    host       TEXT NOT NULL,
    answer     TEXT NOT NULL CHECK (answer IN ('present', 'absent')),
    blob       TEXT REFERENCES blobs(digest)
);
",
    "
-- `news_provider::Verdict::name`, which tells a permanent failure from a transient one where
-- `outcome` says `failed` for both: architecture.md section 11.1. NULL for an abandoned attempt
-- and for every row closed before user_version 3, because a backfill from `failed` is a guess.
ALTER TABLE attempts ADD COLUMN verdict TEXT
    CHECK (verdict IN ('usable', 'empty', 'permanent_failure', 'transient_failure'));
-- The story a Document attempt fetched, from `Provider::story_of` at open: section 11.1's held
-- key. NULL for an index or robots attempt and for every row opened before user_version 3.
ALTER TABLE attempts ADD COLUMN story_id TEXT;
-- Section 11.1's `held`: follow-ups a LIVE index attempt did not issue because the store already
-- held them, `matched - issued`. NULL on every other row and on every row before user_version 3.
ALTER TABLE attempts ADD COLUMN held INTEGER;
",
    "
-- `news_provider::Counts::listing_unusable`: unusable rows the index row decided (section 11.1).
-- NULL for an abandoned attempt and for every row closed before user_version 4, not backfilled.
ALTER TABLE attempts ADD COLUMN listing_unusable INTEGER;
",
    "
-- The extraction version an answer was read under, rules plus code: architecture.md section 2's
-- `extract_version` row. NULL for a provider that does not version its code and for every row
-- opened before user_version 5, not backfilled.
ALTER TABLE attempts ADD COLUMN extract_version TEXT;
",
    "
-- P10's link (architecture.md section 3.9): one row per attempt that got an HTTP answer, naming
-- its payload as received, cut at `body_limit` when `truncated`. `headers` is
-- `news_provider::Headers::to_json`. From this version a robots body is named here only.
CREATE TABLE payloads (
    attempt_id  TEXT PRIMARY KEY REFERENCES attempts(attempt_id),
    url         TEXT NOT NULL,
    phase       TEXT NOT NULL CHECK (phase IN ('index', 'document')),
    listed_date TEXT,
    raw_blob    TEXT NOT NULL REFERENCES blobs(digest),
    headers     TEXT NOT NULL,
    truncated   INTEGER NOT NULL CHECK (truncated IN (0, 1))
);
",
    "
-- Section 8 row R15's re-listed case (decision 10): a live index attempt listed a held story
-- under another minute than the item first sighting kept. Written beside the arriving index
-- attempt; the item row is never updated.
CREATE TABLE relisted (
    attempt_id    TEXT NOT NULL REFERENCES attempts(attempt_id),
    story_id      TEXT NOT NULL,
    listed_raw    TEXT NOT NULL,
    listed_minute TEXT NOT NULL,
    stored_minute TEXT NOT NULL,
    PRIMARY KEY (attempt_id, story_id),
    CHECK (listed_minute <> stored_minute)
);
",
    "
-- Decision x (2026-11-16): held stories a live index attempt compared with a kept minute, equal
-- or not, so a `relisted_disputed` of 0 can be told from nothing compared. NULL on every other
-- row and on every row before user_version 8, not backfilled.
ALTER TABLE attempts ADD COLUMN relisted_compared INTEGER;
",
    "
-- `news_provider::Counts::robots_disallowed`: index rows not followed because the host's pinned
-- robots.txt disallows their url (owner decision 2026-11-17, section 11.1). NULL for an abandoned
-- attempt and for every row closed before user_version 9, not backfilled.
ALTER TABLE attempts ADD COLUMN robots_disallowed INTEGER;
",
    "
-- `open_web_feed::Continuity::name`: how a paged index's poll joins the poll before it (section
-- 11.2), on the poll's usable page-1 attempt. NULL on every other attempt, on a poll that read no
-- usable page and on every row before user_version 10, not backfilled.
ALTER TABLE attempts ADD COLUMN continuity TEXT
    CHECK (continuity IN ('complete', 'boundary_no_shared_key', 'no_previous_key', 'first_poll',
                          'next_page_unread'));
",
    "
-- `open_web_feed::Generation`: the poll's page boundaries that shared no key, one count per
-- label (section 11.2), written with `continuity` and NULL wherever it is.
ALTER TABLE attempts ADD COLUMN boundary_same_generation INTEGER
    CHECK (boundary_same_generation >= 0);
ALTER TABLE attempts ADD COLUMN boundary_older_generation INTEGER
    CHECK (boundary_older_generation >= 0);
ALTER TABLE attempts ADD COLUMN boundary_newer_generation INTEGER
    CHECK (boundary_newer_generation >= 0);
ALTER TABLE attempts ADD COLUMN boundary_generation_unknown INTEGER
    CHECK (boundary_generation_unknown >= 0);
",
    "
-- GNW's id walk (section 11.2): `continuity` takes `id_unread` and `range_unread`, and a CHECK
-- cannot be altered in place, so `attempts` is rebuilt, every column and row carried. The walk
-- columns (section 3.2) sit on the walked index's usable attempt, NULL on every other row and on
-- every row before user_version 12. No `--` comment inside the column list: with one there, CI's
-- SQLite (Ubuntu 24.04) failed a test's DROP COLUMN, `incomplete input` (run 44192197582).
CREATE TABLE attempts_v12 (
    attempt_id                  TEXT PRIMARY KEY,
    run_id                      TEXT NOT NULL,
    source                      TEXT NOT NULL,
    target_window               TEXT NOT NULL,
    filter_params               TEXT NOT NULL,
    universe_version            TEXT NOT NULL,
    opened_at                   TEXT NOT NULL,
    requested_at                TEXT,
    received_at                 TEXT,
    transport_status            INTEGER,
    clock_nonmonotonic          INTEGER,
    outcome                     TEXT,
    vendor_rows                 INTEGER,
    items_new                   INTEGER,
    matched                     INTEGER,
    baseline_count              INTEGER,
    baseline_window             INTEGER,
    baseline_construction       TEXT,
    baseline_ratio              REAL,
    slots                       INTEGER,
    closed_at                   TEXT,
    noticed_at                  TEXT,
    noticed_by                  TEXT,
    hosts_version               TEXT,
    verdict                     TEXT
        CHECK (verdict IN ('usable', 'empty', 'permanent_failure', 'transient_failure')),
    story_id                    TEXT,
    held                        INTEGER,
    listing_unusable            INTEGER,
    extract_version             TEXT,
    relisted_compared           INTEGER,
    robots_disallowed           INTEGER,
    continuity                  TEXT
        CHECK (continuity IN ('complete', 'boundary_no_shared_key', 'no_previous_key',
                              'first_poll', 'next_page_unread', 'id_unread', 'range_unread')),
    boundary_same_generation    INTEGER CHECK (boundary_same_generation >= 0),
    boundary_older_generation   INTEGER CHECK (boundary_older_generation >= 0),
    boundary_newer_generation   INTEGER CHECK (boundary_newer_generation >= 0),
    boundary_generation_unknown INTEGER CHECK (boundary_generation_unknown >= 0),
    walk_through                INTEGER CHECK (walk_through >= 0),
    walk_gone                   INTEGER CHECK (walk_gone >= 0),
    walk_other_language         INTEGER CHECK (walk_other_language >= 0),
    walk_unread                 INTEGER CHECK (walk_unread >= 0)
);
INSERT INTO attempts_v12
    (attempt_id, run_id, source, target_window, filter_params, universe_version, opened_at,
     requested_at, received_at, transport_status, clock_nonmonotonic, outcome, vendor_rows,
     items_new, matched, baseline_count, baseline_window, baseline_construction, baseline_ratio,
     slots, closed_at, noticed_at, noticed_by, hosts_version, verdict, story_id, held,
     listing_unusable, extract_version, relisted_compared, robots_disallowed, continuity,
     boundary_same_generation, boundary_older_generation, boundary_newer_generation,
     boundary_generation_unknown)
SELECT attempt_id, run_id, source, target_window, filter_params, universe_version, opened_at,
       requested_at, received_at, transport_status, clock_nonmonotonic, outcome, vendor_rows,
       items_new, matched, baseline_count, baseline_window, baseline_construction, baseline_ratio,
       slots, closed_at, noticed_at, noticed_by, hosts_version, verdict, story_id, held,
       listing_unusable, extract_version, relisted_compared, robots_disallowed, continuity,
       boundary_same_generation, boundary_older_generation, boundary_newer_generation,
       boundary_generation_unknown
FROM attempts;
DROP TABLE attempts;
ALTER TABLE attempts_v12 RENAME TO attempts;
",
    "
-- S7-D4 (architecture.md section 3.2): one row per request a run did not ask, never an attempt
-- row. `reason` admits PR 3's two reasons now, so their producer needs no rebuild; only
-- `follow_up_cap` has a producer at user_version 13. No key: a url deferred twice is two facts.
CREATE TABLE deferred (
    run_id        TEXT NOT NULL,
    source        TEXT NOT NULL,
    target_window TEXT NOT NULL,
    host          TEXT,
    url           TEXT NOT NULL,
    phase         TEXT NOT NULL CHECK (phase IN ('index', 'document')),
    story_id      TEXT,
    listed_date   TEXT,
    reason        TEXT NOT NULL
        CHECK (reason IN ('run_deadline', 'host_held', 'follow_up_cap')),
    deferred_at   TEXT NOT NULL
);
",
    "
-- S7-D5 (architecture.md section 3.2): `deferred` gains a key, its rowid, so a closing row can
-- name it; `deferred_closed` closes a row once and is never updated.
CREATE TABLE deferred_v14 (
    deferred_id   INTEGER PRIMARY KEY,
    run_id        TEXT NOT NULL,
    source        TEXT NOT NULL,
    target_window TEXT NOT NULL,
    host          TEXT,
    url           TEXT NOT NULL,
    phase         TEXT NOT NULL CHECK (phase IN ('index', 'document')),
    story_id      TEXT,
    listed_date   TEXT,
    reason        TEXT NOT NULL
        CHECK (reason IN ('run_deadline', 'host_held', 'follow_up_cap')),
    deferred_at   TEXT NOT NULL
);
INSERT INTO deferred_v14
    (deferred_id, run_id, source, target_window, host, url, phase, story_id, listed_date, reason,
     deferred_at)
SELECT rowid, run_id, source, target_window, host, url, phase, story_id, listed_date, reason,
       deferred_at
FROM deferred;
DROP TABLE deferred;
ALTER TABLE deferred_v14 RENAME TO deferred;
CREATE TABLE deferred_closed (
    deferred_id INTEGER PRIMARY KEY REFERENCES deferred (deferred_id),
    run_id      TEXT NOT NULL,
    closed_as   TEXT NOT NULL CHECK (closed_as IN ('answered', 'held', 'expired')),
    attempt_id  TEXT REFERENCES attempts (attempt_id),
    closed_at   TEXT NOT NULL,
    CHECK ((closed_as = 'answered') = (attempt_id IS NOT NULL))
);
",
    "
-- Section 8 row R22: the index attempt whose answer listed a Document attempt's story, or a
-- deferred document's, carried to the attempt a later run asks it under. NULL for any other
-- request and on every row before user_version 15, not backfilled.
ALTER TABLE attempts ADD COLUMN listed_by TEXT REFERENCES attempts (attempt_id);
ALTER TABLE deferred ADD COLUMN listed_by TEXT REFERENCES attempts (attempt_id);
",
    "
-- Section 3.9's compression row: each zstd dictionary `blobs dictionary train` stored as
-- `blobs/dictionaries/<digest>`, and every activation of one; `put` compresses with the newest.
-- Neither table is updated or deleted from, and no file they name is ever removed.
CREATE TABLE dictionaries (
    digest       TEXT PRIMARY KEY,
    bytes        INTEGER NOT NULL,
    samples      INTEGER NOT NULL,
    sample_bytes INTEGER NOT NULL,
    run_id       TEXT NOT NULL,
    trained_at   TEXT NOT NULL
);
CREATE TABLE dictionary_activations (
    activation   INTEGER PRIMARY KEY AUTOINCREMENT,
    digest       TEXT NOT NULL REFERENCES dictionaries (digest),
    run_id       TEXT NOT NULL,
    activated_at TEXT NOT NULL
);
",
    "
-- `news_provider::Provenance::name`, from `Request.provenance` via `Opened` (section 3.2). NULL
-- means not recorded: nullable, because a default would be an invented value.
ALTER TABLE attempts ADD COLUMN provenance TEXT
    CHECK (provenance IN ('live_ingest', 'vendor_archive', 'bulk_dataset'));
-- Code facts: every open-web and robots `Request` is built with a `LiveIngest` literal (section
-- 3.1). `edgar_press` rows stay NULL: its rule reads the run's `--at`, which no table stores.
UPDATE attempts SET provenance = 'live_ingest' WHERE source IN ('open_web_wires', 'robots');
-- Set once, by the opening INSERT: no UPDATE changes the value, a NULL one included (section 3.2).
CREATE TRIGGER attempts_provenance_set_once
BEFORE UPDATE OF provenance ON attempts
WHEN NEW.provenance IS NOT OLD.provenance
BEGIN
    SELECT RAISE(ABORT, 'attempts.provenance is set once');
END;
",
    "
-- Section 12.8 step 9b: `reason` admits `gate_refused` (section 3.2). A CHECK cannot be altered
-- in place, so `deferred` is rebuilt, every column and row carried and each `deferred_id` kept,
-- which `deferred_closed` names.
CREATE TABLE deferred_v18 (
    deferred_id   INTEGER PRIMARY KEY,
    run_id        TEXT NOT NULL,
    source        TEXT NOT NULL,
    target_window TEXT NOT NULL,
    host          TEXT,
    url           TEXT NOT NULL,
    phase         TEXT NOT NULL CHECK (phase IN ('index', 'document')),
    story_id      TEXT,
    listed_date   TEXT,
    reason        TEXT NOT NULL
        CHECK (reason IN ('run_deadline', 'host_held', 'follow_up_cap', 'gate_refused')),
    deferred_at   TEXT NOT NULL,
    listed_by     TEXT REFERENCES attempts (attempt_id)
);
INSERT INTO deferred_v18
    (deferred_id, run_id, source, target_window, host, url, phase, story_id, listed_date, reason,
     deferred_at, listed_by)
SELECT deferred_id, run_id, source, target_window, host, url, phase, story_id, listed_date, reason,
       deferred_at, listed_by
FROM deferred;
DROP TABLE deferred;
ALTER TABLE deferred_v18 RENAME TO deferred;
",
];

/// The frozen user_version 0 DDL; how a store reaches user_version 1: architecture.md §3.1.
///
/// `seq` is `INTEGER PRIMARY KEY AUTOINCREMENT` so the column never reuses a value after a delete,
/// and the value itself comes from a committed `seq_reservations` row: measured 2026-11-13 on
/// SQLite 3.54.0, two inserts inside one transaction took 2 and 3, and after `ROLLBACK`
/// `sqlite_sequence` was back to 1 and the next insert took 2 again.
const SCHEMA_V0: &str = "
CREATE TABLE IF NOT EXISTS attempts (
    attempt_id            TEXT PRIMARY KEY,
    run_id                TEXT NOT NULL,
    source                TEXT NOT NULL,
    target_window         TEXT NOT NULL,
    filter_params         TEXT NOT NULL,
    -- The roster the run filtered by, which decides at COLLECTION time how many of a payload's
    -- rows enter the archive: architecture.md section 2's `universe_version` row. NOT NULL,
    -- because an attempt that cannot name its roster cannot say what it looked at.
    universe_version      TEXT NOT NULL,
    opened_at             TEXT NOT NULL,
    requested_at          TEXT,
    received_at           TEXT,
    transport_status      INTEGER,
    clock_nonmonotonic    INTEGER,
    outcome               TEXT,
    vendor_rows           INTEGER,
    items_new             INTEGER,
    -- How many in-universe follow-ups an INDEX attempt named: the coverage denominator §8 row R20
    -- compares committed rows against. NULL on a document attempt and on a sweep, which is how the
    -- reader tells an index attempt apart without a phase column. Not the matched accessions
    -- themselves: those are a read over `items`, computed from the index row, never a second copy.
    matched               INTEGER,
    baseline_count        INTEGER,
    baseline_window       INTEGER,
    baseline_construction TEXT,
    baseline_ratio        REAL,
    slots                 INTEGER,
    closed_at             TEXT,
    noticed_at            TEXT,
    noticed_by            TEXT
);
CREATE TABLE IF NOT EXISTS blobs (
    digest           TEXT PRIMARY KEY,
    bytes            INTEGER NOT NULL,
    first_indexed_at TEXT NOT NULL
);
-- `item_id` is not unique and the dedup key is `story_id`: a vendor that publishes A, corrects it
-- to B and reverts to A files a third row here, where a uniqueness index over the content digest
-- files nothing on the third act and keeps B as current (read of that store's schema, 2026-11-13).
CREATE TABLE IF NOT EXISTS items (
    seq               INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id           TEXT NOT NULL,
    story_id          TEXT NOT NULL,
    doc_id            TEXT,
    attempt_id        TEXT NOT NULL REFERENCES attempts(attempt_id),
    valid_at          TEXT,
    -- A publication DATE with no hour, and the calendar it is a day in. Its own pair of columns
    -- because folding a date into a midnight instant admits the whole day before the close:
    -- architecture.md section 3.1's `valid_precision` row.
    valid_day         TEXT,
    valid_tz          TEXT,
    valid_refused     TEXT,
    observed_at       TEXT NOT NULL,
    valid_disputed    INTEGER NOT NULL,
    earliest_valid_at TEXT,
    raw_blob          TEXT NOT NULL REFERENCES blobs(digest),
    body_blob         TEXT REFERENCES blobs(digest),
    committed_at      TEXT NOT NULL,
    UNIQUE(item_id, attempt_id),
    -- `valid_refused` is the publication value an observation preceded: section 5 row 4.
    -- No reachable failure today: `publication()` returns exactly one of the three on every path,
    -- so nothing in this crate can trip either clause. They bind a later writer.
    CHECK ((valid_at IS NOT NULL) + (valid_day IS NOT NULL) + (valid_refused IS NOT NULL) = 1),
    CHECK ((valid_day IS NULL) = (valid_tz IS NULL))
);
CREATE INDEX IF NOT EXISTS items_by_story ON items(story_id);
CREATE INDEX IF NOT EXISTS items_by_doc ON items(doc_id);
CREATE TABLE IF NOT EXISTS seq_reservations (
    reservation  INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id   TEXT NOT NULL,
    seq_lo       INTEGER NOT NULL,
    seq_hi       INTEGER NOT NULL,
    reserved_at  TEXT NOT NULL
);
-- One row per exported segment, committed only once the file is at its final name. The grain is
-- (run, publication day) and not the attempt, as the `publish` module header states.
CREATE TABLE IF NOT EXISTS published (
    segment_digest TEXT PRIMARY KEY,
    run_id         TEXT NOT NULL,
    valid_date     TEXT NOT NULL,
    path           TEXT NOT NULL,
    seq_lo         INTEGER NOT NULL,
    seq_hi         INTEGER NOT NULL,
    rows           INTEGER NOT NULL,
    published_at   TEXT NOT NULL
);
";

/// Which publication day a row is partitioned under: decision D3, taken by default
/// (architecture.md section 10). The items CHECK makes exactly one of the four columns non-null,
/// so every row has one. A minute's day is its UTC day, the calendar its value is stated in.
pub(crate) const VALID_DATE: &str =
    "substr(COALESCE(i.valid_at, i.valid_day, i.valid_minute, i.valid_refused), 1, 10)";

/// Whether a segment already carries a row: the same publication day AND inside that segment's
/// seq range. Never the range alone - one run exports several days and their ranges interleave.
/// Built from [`VALID_DATE`] rather than repeating it: review 2026-11-13 found the expression in
/// three places and changed one of them to a different key with the whole suite green.
fn covered_by_a_segment() -> String {
    format!(
        "EXISTS (SELECT 1 FROM published p
     WHERE p.valid_date = {VALID_DATE}
       AND i.seq BETWEEN p.seq_lo AND p.seq_hi)"
    )
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("another run holds the lease on {0}")]
    LeaseHeld(PathBuf),
    #[error("attempt {attempt} has no opened row in this store")]
    AttemptNotOpened { attempt: String },
    #[error(
        "attempt {attempt} was closed against another sink, so this store holds no finalised \
             event for it"
    )]
    AttemptNotClosed { attempt: String },
    /// `abandon` writes a `Finalised` event too, so an attempt the next run's sweep gave up on
    /// satisfied the door and could be handed item rows - found by review 2026-11-13. Such a row
    /// would carry archive content under an attempt nobody measured.
    #[error("attempt {attempt} was abandoned, so it may not carry items")]
    ItemsUnderAbandonedAttempt { attempt: String },
    /// The item's label picks its `observed_at` (`cmd_collect`'s `rows_of`) and the attempt's is
    /// the stored one (section 3.2), so the two may not disagree. `None`: not recorded.
    #[error(
        "item {item} is {offered} and its attempt {attempt} is {}",
        .recorded.as_deref().unwrap_or("not recorded")
    )]
    ProvenanceDiffersFromAttempt {
        attempt: String,
        item: String,
        offered: &'static str,
        recorded: Option<String>,
    },
    /// An item with no publication value has no identity to take over it, which is why its
    /// producer files such a row as a `news_provider::UnusableRow`. The door refuses one rather
    /// than inventing a value for the column the schema requires.
    #[error("item {item} offers no publication value, so it cannot be stored as an item")]
    ItemHasNoPublicationValue { item: String },
    /// A `vendor_archive` item whose observation the provider could not place. The fetch instant
    /// is the wrong answer and the only other one available, so the row is refused: dating an
    /// archived item by when WE read it claims we knew it the moment it was published, which is
    /// the leak §8 row R11 exists to refuse.
    #[error("item {item} is a vendor archive row with no observation the probed lag could place")]
    ArchiveItemHasNoObservation { item: String },
    /// A `live_ingest` item's observation is the fetch instant the driver holds; one the provider
    /// placed would override it, and an earlier one is lookahead.
    #[error("item {item} is a live ingest row that placed an observation of its own")]
    LiveItemPlacedItsOwnObservation { item: String },
    /// A replay must be a no-op, which it can only be when it is the SAME claim: a second
    /// `record` of one attempt carrying a different item set is a different claim and was
    /// accepted silently, returning `changed: false` and filing nothing - found by review
    /// 2026-11-13.
    #[error("attempt {attempt} was already recorded with a different item set")]
    ReplayWithDifferentItems { attempt: String },
    #[error("no blob is stored under {digest}")]
    BlobAbsent { digest: String },
    /// `BlobStore::put` keeps a file that exists, so a refresh cannot repair this one.
    #[error("the blob stored under {digest} now hashes to {found}")]
    BlobAltered { digest: String, found: String },
    /// A `.zst` copy whose header or frame zstd cannot read back to one payload.
    #[error("the compressed blob {digest} cannot be decoded: {why}")]
    BlobUndecodable { digest: String, why: String },
    /// A file in the blob tree named neither `<digest>` nor `<digest>.zst`.
    #[error("{} is in the blob tree and names no digest", .path.display())]
    BlobStray { path: PathBuf },
    /// A dictionary a blob or the activation log names is not on disk; never read as "none".
    #[error("the zstd dictionary {dictionary} is not in the store")]
    DictionaryAbsent { dictionary: String },
    #[error("the zstd dictionary stored under {dictionary} now hashes to {found}")]
    DictionaryAltered { dictionary: String, found: String },
    /// `record_robots`' replay rule; a robots attempt carries no items, so it is not
    /// `ReplayWithDifferentItems`. Each side is `host answer [digest]`.
    #[error("robots attempt {attempt} was recorded as {recorded}, and its replay says {replayed}")]
    RobotsReplayDiffers {
        attempt: String,
        recorded: String,
        replayed: String,
    },
    /// `record`'s replay rule over P10's link row: a second claim about one answer's payload.
    #[error("attempt {attempt} was already recorded with a different payload row")]
    ReplayWithDifferentPayload { attempt: String },
    /// A present robots answer is its payload's body, so the two digests name one blob.
    #[error("robots attempt {attempt} answers {answer} and its payload is {payload}")]
    RobotsAnswerIsNotItsPayload {
        attempt: String,
        answer: String,
        payload: String,
    },
    /// A `present` robots row from user_version 6 names its body only through `payloads`.
    #[error("robots attempt {attempt} is present and no row names its body")]
    RobotsBodyUnlinked { attempt: String },
    /// `canon` refuses a value holding a canonical-form separator and an instant whose seconds
    /// field is 60, and an item whose fields cannot be put in canonical form has no identity.
    #[error("item {item} has no canonical identity: {why}")]
    ItemIdentityRefused { item: String, why: String },
    /// A writer refuses only a version above its own; a read-only reader cannot migrate, so it
    /// refuses every version but its own. Code `input_schema_mismatch` (architecture.md 5.1).
    #[error("the commit log is at schema user_version {found}; this build reads {expected}")]
    SchemaVersion { found: i32, expected: i32 },
    /// SQLite's rebuild procedure checks foreign keys before it commits, because they are off
    /// while it runs; a v0 row naming an absent parent is refused rather than carried forward.
    #[error("the migration found {table} row {rowid} naming a parent row the store does not hold")]
    MigrationFoundADanglingReference { table: String, rowid: i64 },
    /// `SCHEMA_V0` is `CREATE TABLE IF NOT EXISTS`, so it cannot add a column to a v0 table an
    /// older binary wrote: `attempts` before `matched` (067a0bd) migrated to 1 without it.
    #[error(
        "the commit log at user_version {found} differs from {} in {}; no migration repairs \
         that, so the store is left at user_version {found}",
        declared_by(*.found),
        .columns.join(", ")
    )]
    ShapeDiffers { found: usize, columns: Vec<String> },
    /// `cause` is SQLite's message alone: the error rusqlite returns carries the whole batch.
    #[error(
        "migrating the commit log from user_version {from} failed {step}: {cause}; the store is \
         left at user_version {from}"
    )]
    MigrationFailed {
        from: usize,
        step: MigrationStep,
        cause: String,
    },
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<BlobError> for StoreError {
    fn from(failure: BlobError) -> Self {
        match failure {
            BlobError::BlobAbsent { digest } => Self::BlobAbsent { digest },
            BlobError::BlobAltered { digest, found } => Self::BlobAltered { digest, found },
            BlobError::BlobUndecodable { digest, why } => Self::BlobUndecodable { digest, why },
            BlobError::BlobStray { path } => Self::BlobStray { path },
            BlobError::DictionaryAbsent { dictionary } => Self::DictionaryAbsent { dictionary },
            BlobError::DictionaryAltered { dictionary, found } => {
                Self::DictionaryAltered { dictionary, found }
            }
            BlobError::Io(failure) => Self::Io(failure),
        }
    }
}

impl From<LeaseError> for StoreError {
    fn from(failure: LeaseError) -> Self {
        match failure {
            LeaseError::LeaseHeld(lock) => Self::LeaseHeld(lock),
            LeaseError::Io(failure) => Self::Io(failure),
        }
    }
}

/// A refusal of the store as a whole, met at its open: section 5.1's code and the facts behind it;
/// and the code of every other store failure a command ends with.
impl StoreError {
    /// Section 5.1's stderr code of any store failure, one table for every command. A wait for
    /// the log that ran out is `lease_held`, as `cut` and `snapshot` name it.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self.refusal_code() {
            Some(code) => code,
            None => match self {
                Self::Sqlite(failure) if is_busy(failure) => "lease_held",
                Self::DictionaryAbsent { .. } => "input_absent",
                Self::BlobAltered { .. } => "blob_altered",
                Self::DictionaryAltered { .. } => "input_unparseable",
                _ => "io_failed",
            },
        }
    }

    #[must_use]
    pub const fn refusal_code(&self) -> Option<&'static str> {
        match self {
            Self::LeaseHeld(_) => Some("lease_held"),
            Self::SchemaVersion { .. }
            | Self::ShapeDiffers { .. }
            | Self::MigrationFailed { .. }
            | Self::MigrationFoundADanglingReference { .. } => Some("input_schema_mismatch"),
            _ => None,
        }
    }

    #[must_use]
    pub fn retryable(&self) -> bool {
        crate::error_code::registered(self.code()).retryable
    }

    /// The error object's `details`; `{}` for a failure with no refusal code.
    #[must_use]
    pub fn refusal_details(&self) -> serde_json::Value {
        match self {
            Self::LeaseHeld(lock) => lease_details(lock),
            Self::SchemaVersion { found, expected } => {
                serde_json::json!({"user_version": found, "expected": expected})
            }
            Self::ShapeDiffers { found, columns } => {
                serde_json::json!({"user_version": found, "columns": columns})
            }
            Self::MigrationFailed { from, step, cause } => {
                serde_json::json!({"user_version": from, "step": step.to_string(), "cause": cause})
            }
            Self::MigrationFoundADanglingReference { table, rowid } => {
                serde_json::json!({"table": table, "rowid": rowid})
            }
            _ => serde_json::json!({}),
        }
    }
}

/// `lease_held`'s `details` for a held lock file, in every command that names one.
#[must_use]
pub fn lease_details(lock: &Path) -> serde_json::Value {
    serde_json::json!({"lock": lock.display().to_string()})
}

/// Another connection held the log past this connection's busy timeout.
#[must_use]
pub fn is_busy(failure: &rusqlite::Error) -> bool {
    matches!(
        failure.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// What the shape of a store at `found` is compared against, as the refusal names it.
fn declared_by(found: usize) -> String {
    match found {
        0 => "SCHEMA_V0".to_owned(),
        _ => format!("SCHEMA_V0 plus MIGRATIONS[..{found}]"),
    }
}

/// Where a migration stopped: `SCHEMA_V0` is not a step to a version, so it is named on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationStep {
    CreatingTheV0Tables,
    ToUserVersion(usize),
}

impl std::fmt::Display for MigrationStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CreatingTheV0Tables => f.write_str("creating the v0 tables the store lacks"),
            Self::ToUserVersion(version) => write!(f, "at the step to user_version {version}"),
        }
    }
}

/// One item as the store takes it. The extraction evidence (title, url, lang, the vendor's own
/// tagging) arrives with its producer, the provider's `extract`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRow {
    pub item_id: Digest,
    /// The dedup key, over the vendor row's own identity: architecture.md section 2.
    pub story_id: Digest,
    /// Cross-source identity. Absent until a canonicalised url exists for the row, because the
    /// canonicalisation is a hashed rule the provider owns.
    pub doc_id: Option<Digest>,
    /// The publication value with its precision, never an instant a date was folded into:
    /// `Published::On` reaches `items.valid_day` and `items.valid_tz`, `Published::AtMinute`
    /// reaches `items.valid_minute`, and no cutoff reads either as an instant. [`Published::Unknown`] is refused by [`Committer::record`].
    pub valid: Published,
    /// The publication value as the payload spelled it, the field it came from and who stated
    /// it: `news_provider::CollectedItem`'s evidence columns, stored so a replay can re-parse it.
    pub valid_raw: String,
    pub valid_field: String,
    pub valid_source: ValidSource,
    pub observed: ObservationTime,
    pub raw_blob: BlobDigest,
    pub body_blob: Option<BlobDigest>,
}

/// What a robots.txt fetch answered (architecture.md section 11.1): a 200 is `Present` with the
/// body as received, a 404 is `Absent` and pins no digest. Any other status files no robots row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RobotsAnswer {
    Present(BlobDigest),
    Absent,
}

impl RobotsAnswer {
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Present(_) => "present",
            Self::Absent => "absent",
        }
    }

    #[must_use]
    pub const fn blob(&self) -> Option<&BlobDigest> {
        match self {
            Self::Present(digest) => Some(digest),
            Self::Absent => None,
        }
    }
}

/// One `payloads` row as stored: `phase` by `RequestPhase::name`, `headers` as
/// `news_provider::Headers::to_json` wrote them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayloadRow {
    pub url: String,
    pub phase: String,
    pub listed_date: Option<String>,
    pub raw_blob: String,
    pub headers: String,
    pub truncated: bool,
}

/// One index payload as `Committer::index_payloads` lists it; `received_at` is the attempt's,
/// `headers` the stored `news_provider::Headers::to_json` text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPayload {
    pub attempt_id: String,
    pub url: String,
    pub raw_blob: String,
    pub received_at: String,
    pub headers: String,
}

impl PayloadRow {
    #[must_use]
    pub fn of(payload: &Payload) -> Self {
        Self {
            url: payload.url.clone(),
            phase: payload.phase.name().to_owned(),
            listed_date: payload.listed_date.clone(),
            raw_blob: payload.raw_blob.clone(),
            headers: payload.headers.to_json(),
            truncated: payload.truncated,
        }
    }
}

/// What one [`Committer::record`] committed. `changed` is false for a replay, which returns the
/// standing range rather than raising, and `blobs_indexed`/`bytes` count only what this
/// transaction added to the index, so a payload already stored costs neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitReceipt {
    pub attempt_id: String,
    pub seq_lo: Option<i64>,
    pub seq_hi: Option<i64>,
    pub items_committed: u32,
    pub blobs_indexed: u32,
    pub bytes: u64,
    pub changed: bool,
}

/// One item row as a segment carries it. Every instant is the stored string and is never
/// re-rendered: `item_id` digests that exact text, so a second rendering could disagree with the
/// value it names (architecture.md section 2, canonical form).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportRow {
    pub seq: i64,
    pub item_id: String,
    pub story_id: String,
    pub doc_id: Option<String>,
    pub attempt_id: String,
    pub source: String,
    pub valid_at: Option<String>,
    pub valid_day: Option<String>,
    pub valid_tz: Option<String>,
    pub valid_minute: Option<String>,
    pub valid_refused: Option<String>,
    pub observed_at: String,
    pub valid_disputed: bool,
    pub earliest_valid_at: Option<String>,
    pub raw_blob: String,
    pub body_blob: Option<String>,
    pub committed_at: String,
    /// The partition the row belongs under, by [`VALID_DATE`].
    pub valid_date: String,
}

/// An inclusive span of `seq`. Both ends, because a span with one end is a claim about rows the
/// store may not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct SeqRange {
    pub seq_lo: i64,
    pub seq_hi: i64,
}

/// A segment at its final name. The row this describes commits after the rename and never before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedSegment {
    pub segment_digest: String,
    pub run_id: String,
    pub valid_date: String,
    pub path: String,
    pub seq_lo: i64,
    pub seq_hi: i64,
    pub rows: u32,
}

/// Coverage per (source, target window): how many accessions an index attempt planned to cover,
/// against how many distinct stories the store holds a committed item for. Only a window an index
/// attempt recorded a `matched` count for appears, so `covered < planned` is a real gap and not a
/// window nobody read. Point-in-time, like every ledger read: a row committed after the cutoff is
/// not yet covered, and an index attempt opened after it does not count toward the denominator.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WindowCoverage {
    pub source: String,
    pub target_window: String,
    pub planned: i64,
    pub covered: i64,
}

/// The coverage rows up to `at`. `planned` is the MAX `matched` over the window's index attempts,
/// because each run's index records the same count and summing them would multiply by the run
/// number; `covered` is the distinct committed stories. §8 row R20.
pub fn coverage_up_to(db: &Connection, at: &str) -> Result<Vec<WindowCoverage>, StoreError> {
    let mut statement = db.prepare(
        "SELECT a.source, a.target_window, MAX(a.matched),
                (SELECT COUNT(DISTINCT i.story_id)
                   FROM items i JOIN attempts c ON c.attempt_id = i.attempt_id
                  WHERE c.source = a.source AND c.target_window = a.target_window
                    AND i.committed_at <= ?1 AND c.opened_at <= ?1)
         FROM attempts a
         WHERE a.matched IS NOT NULL AND a.opened_at <= ?1
         GROUP BY a.source, a.target_window
         ORDER BY a.source, a.target_window",
    )?;
    let rows = statement
        .query_map([at], |row| {
            Ok(WindowCoverage {
                source: row.get(0)?,
                target_window: row.get(1)?,
                planned: row.get(2)?,
                covered: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<WindowCoverage>, _>>()?;
    Ok(rows)
}

/// The `seq` of every committed item no segment carries, as contiguous spans. A hole in the
/// sequence is a range a transaction reserved and rolled back (see [`SCHEMA_V0`]), so the spans
/// break across it rather than claiming a row the store does not hold.
pub fn unpublished_seq_ranges(db: &Connection) -> Result<Vec<SeqRange>, StoreError> {
    let mut statement = db.prepare(&format!(
        "SELECT i.seq FROM items i WHERE NOT {} ORDER BY i.seq",
        covered_by_a_segment()
    ))?;
    let seqs = statement
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<Result<Vec<i64>, _>>()?;
    Ok(contiguous(&seqs))
}

const _: () = assert!(MIGRATIONS.len() == SCHEMA_VERSION as usize);

fn user_version(db: &Connection) -> Result<i32, StoreError> {
    Ok(db.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

/// The check a read-only reader makes before its first query: a reader cannot migrate, so a store
/// at any other version is refused by name rather than failing on a column it lacks.
pub fn require_current_version(db: &Connection) -> Result<(), StoreError> {
    let found = user_version(db)?;
    if found == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(StoreError::SchemaVersion {
            found,
            expected: SCHEMA_VERSION,
        })
    }
}

/// A writer's check, its dry run's too, before it writes anything into `root`, the lease and a run
/// record included: [`migrate`] and `Committer::open` refuse the same version, v0 shape and missing
/// dictionary table only after taking the lease. An absent commit log is a new store, which
/// `Committer::open` creates.
pub fn refuse_an_unreadable_version(root: &Path) -> Result<(), StoreError> {
    let log = root.join(COMMIT_LOG);
    if !log.exists() {
        return Ok(());
    }
    let db = read_only(&log)?;
    let found = user_version(&db)?;
    if !(0..=SCHEMA_VERSION).contains(&found) {
        return Err(StoreError::SchemaVersion {
            found,
            expected: SCHEMA_VERSION,
        });
    }
    match usize::try_from(found) {
        Ok(older) if older < MIGRATIONS.len() => refuse_another_shape(&db, older),
        _ => refuse_a_current_log_without_its_dictionary_tables(&db),
    }
}

/// The bytes of the blob `hex` names in the store at `root`, `None` when no such file is there.
/// Read without the commit log: the pinned robots body `collect` parses (section 11.2). Bytes
/// that no longer hash to `hex` are `BlobAltered`.
pub fn blob_bytes(root: &Path, hex: &str) -> Result<Option<Vec<u8>>, StoreError> {
    let blobs = BlobStore::new(root.join(BLOB_DIR), WRITE_POLICY);
    match blobs.named(hex) {
        Some(digest) => Ok(Some(blobs.read_verified(&digest)?)),
        None => Ok(None),
    }
}

/// The blob tree of the store at `root`, with no dictionary active: a reader's.
#[must_use]
pub fn blob_store(root: &Path) -> BlobStore {
    BlobStore::new(root.join(BLOB_DIR), WRITE_POLICY)
}

/// How a dictionary was trained, as `dictionaries` records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trained {
    pub samples: u64,
    pub sample_bytes: u64,
}

/// The dictionary `put` compresses with: the newest activation, `None` before the first one and
/// in a log from before user_version 16, which holds no activation table.
fn active_dictionary(db: &Connection) -> Result<Option<String>, StoreError> {
    if !holds_table(db, "dictionary_activations")? {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT digest FROM dictionary_activations ORDER BY activation DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?)
}

/// One `dictionaries` row and when it was last activated.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DictionaryRow {
    pub digest: String,
    pub bytes: i64,
    pub samples: i64,
    pub sample_bytes: i64,
    pub run_id: String,
    pub trained_at: String,
    pub last_activated_at: Option<String>,
}

/// A log at `SCHEMA_VERSION` lacking either dictionary table is `ShapeDiffers`: read as no
/// dictionary, a writer stores files and frames no row records (owner decision 2026-11-29). Below
/// it, [`refuse_another_shape`] compares the whole shape.
fn refuse_a_current_log_without_its_dictionary_tables(db: &Connection) -> Result<(), StoreError> {
    refuse_a_log_without_its_dictionary_tables(db, MIGRATIONS.len())
}

fn refuse_a_log_without_its_dictionary_tables(
    db: &Connection,
    found: usize,
) -> Result<(), StoreError> {
    if holds_table(db, "dictionaries")? && holds_table(db, "dictionary_activations")? {
        return Ok(());
    }
    Err(StoreError::ShapeDiffers {
        found,
        columns: columns_that_differ(db, found)?,
    })
}

/// The first `PRAGMA user_version` holding `dictionaries` and `dictionary_activations`:
/// `MIGRATIONS[15]`.
const DICTIONARY_VERSION: i32 = 16;

/// Whether the commit log `db` has dictionary rows to read: `false` below user_version 16; from
/// 16 on both tables, else `ShapeDiffers` (owner decision 2026-11-29). A version outside
/// 0..=SCHEMA_VERSION is `SchemaVersion`, and either table below 16 `ShapeDiffers`, whose rows
/// `blobs pack` would otherwise skip. Its only version check.
pub fn holds_dictionary_tables(db: &Connection) -> Result<bool, StoreError> {
    let found = user_version(db)?;
    let Some(at) = usize::try_from(found)
        .ok()
        .filter(|at| *at <= MIGRATIONS.len())
    else {
        return Err(StoreError::SchemaVersion {
            found,
            expected: SCHEMA_VERSION,
        });
    };
    if found >= DICTIONARY_VERSION {
        refuse_a_log_without_its_dictionary_tables(db, at)?;
        return Ok(true);
    }
    let mut columns = Vec::new();
    for table in ["dictionaries", "dictionary_activations"] {
        columns.extend(
            columns_of(db, table)?
                .into_keys()
                .map(|c| format!("{table}.{c}")),
        );
    }
    if columns.is_empty() {
        Ok(false)
    } else {
        Err(StoreError::ShapeDiffers { found: at, columns })
    }
}

/// What the commit log at `root` records about dictionaries, read-only: the active one and every
/// row. Empty with no log or a log from before user_version 16; a log a writer would refuse, one
/// from 16 on without either dictionary table included (`ShapeDiffers`), is refused here too.
pub fn recorded_dictionaries(
    root: &Path,
) -> Result<(Option<String>, Vec<DictionaryRow>), StoreError> {
    refuse_an_unreadable_version(root)?;
    let log = root.join(COMMIT_LOG);
    if !log.exists() {
        return Ok((None, Vec::new()));
    }
    let db = read_only(&log)?;
    if !holds_table(&db, "dictionaries")? {
        return Ok((active_dictionary(&db)?, Vec::new()));
    }
    let active = active_dictionary(&db)?;
    let rows = db
        .prepare(
            "SELECT d.digest, d.bytes, d.samples, d.sample_bytes, d.run_id, d.trained_at,
                    (SELECT MAX(a.activated_at) FROM dictionary_activations a
                      WHERE a.digest = d.digest)
               FROM dictionaries d ORDER BY d.trained_at, d.digest",
        )?
        .query_map([], |row| {
            Ok(DictionaryRow {
                digest: row.get(0)?,
                bytes: row.get(1)?,
                samples: row.get(2)?,
                sample_bytes: row.get(3)?,
                run_id: row.get(4)?,
                trained_at: row.get(5)?,
                last_activated_at: row.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok((active, rows))
}

/// The first `PRAGMA user_version` whose attempts record a continuity: `MIGRATIONS[9]`.
const CONTINUITY_VERSION: i32 = 10;

/// The usable index pages of the newest run whose attempt at `index_url` recorded a continuity in
/// `kept`, read-only before the lease (section 11.2), which migrates a store from 10 after it. Empty
/// with no commit log and below 10; a newer log is refused before any send.
pub fn basis_pages(
    root: &Path,
    source: &SourceId,
    index_url: &str,
    kept: &[&str],
) -> Result<Vec<IndexPayload>, StoreError> {
    let log = root.join(COMMIT_LOG);
    if !log.exists() {
        return Ok(Vec::new());
    }
    let db = read_only(&log)?;
    if !(CONTINUITY_VERSION..=SCHEMA_VERSION).contains(&user_version(&db)?) {
        return Ok(Vec::new());
    }
    let marks = vec!["?"; kept.len()].join(", ");
    let newest: Option<String> = db
        .query_row(
            &format!(
                "SELECT a.run_id FROM attempts a JOIN payloads p ON p.attempt_id = a.attempt_id
                  WHERE a.source = ? AND p.url = ? AND a.continuity IN ({marks})
                  ORDER BY a.received_at DESC, a.attempt_id DESC LIMIT 1"
            ),
            rusqlite::params_from_iter(
                [source.as_str(), index_url]
                    .into_iter()
                    .chain(kept.iter().copied()),
            ),
            |row| row.get(0),
        )
        .optional()?;
    match newest {
        Some(run) => index_pages(&db, &run, source, Verdict::Usable),
        None => Ok(Vec::new()),
    }
}

/// The first `PRAGMA user_version` whose attempts record a walk: `MIGRATIONS[11]`.
const WALK_VERSION: i32 = 12;

/// What a walked index's next poll reads before the lease (section 11.2): the newest usable
/// answer of the index received by the frontier cutoff, whether a younger one exists, the newest
/// poll whose continuity is in `kept` with the id it walked through and its answer, and the url
/// of every answered document attempt of `source`.
#[derive(Debug, Default)]
pub struct WalkRead {
    pub previous: Option<String>,
    pub younger: bool,
    pub basis: Option<(Option<u64>, String)>,
    pub answered: Vec<String>,
}

/// `WalkRead` from the store at `root`, read-only. Empty with no commit log and below
/// user_version 12, where no poll walked: the run then records `first_poll`. An answer received
/// at `frontier_by` exactly is old enough.
pub fn walk_read(
    root: &Path,
    source: &SourceId,
    index_url: &str,
    kept: &[&str],
    frontier_by: DateTime<Utc>,
) -> Result<WalkRead, StoreError> {
    let log = root.join(COMMIT_LOG);
    if !log.exists() {
        return Ok(WalkRead::default());
    }
    let db = read_only(&log)?;
    if !(WALK_VERSION..=SCHEMA_VERSION).contains(&user_version(&db)?) {
        return Ok(WalkRead::default());
    }
    let usable = "FROM attempts a JOIN payloads p ON p.attempt_id = a.attempt_id
                  WHERE a.source = ?1 AND p.url = ?2 AND p.phase = 'index' AND a.verdict = ?3";
    let cutoff = stamp(frontier_by);
    let previous = db
        .query_row(
            &format!(
                "SELECT p.raw_blob {usable} AND a.received_at < ?4
                  ORDER BY a.received_at DESC, a.attempt_id DESC LIMIT 1"
            ),
            params![source.as_str(), index_url, Verdict::Usable.name(), cutoff],
            |row| row.get(0),
        )
        .optional()?;
    let younger = db.query_row(
        &format!("SELECT EXISTS (SELECT 1 {usable} AND a.received_at >= ?4)"),
        params![source.as_str(), index_url, Verdict::Usable.name(), cutoff],
        |row| row.get(0),
    )?;
    let marks = vec!["?"; kept.len()].join(", ");
    let basis = db
        .query_row(
            &format!(
                "SELECT a.walk_through, p.raw_blob FROM attempts a
                   JOIN payloads p ON p.attempt_id = a.attempt_id
                  WHERE a.source = ? AND p.url = ? AND a.continuity IN ({marks})
                  ORDER BY a.received_at DESC, a.attempt_id DESC LIMIT 1"
            ),
            rusqlite::params_from_iter(
                [source.as_str(), index_url]
                    .into_iter()
                    .chain(kept.iter().copied()),
            ),
            |row| Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let basis = basis
        .map(|(through, blob): (Option<i64>, String)| {
            let through = through
                .map(|value| {
                    u64::try_from(value)
                        .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, value))
                })
                .transpose()?;
            Ok::<_, StoreError>((through, blob))
        })
        .transpose()?;
    Ok(WalkRead {
        previous,
        younger,
        basis,
        answered: answered_urls(&db, source)?,
    })
}

/// The url of every document attempt of `source` closed usable, empty or permanent: an id
/// answered in any language, a 3xx included, which a walk never asks again (section 11.2). A 301
/// is not while its story has another attempt and none of them answered: a failed follow.
fn answered_urls(db: &Connection, source: &SourceId) -> Result<Vec<String>, StoreError> {
    let mut statement = db.prepare(
        "SELECT DISTINCT p.url FROM payloads p JOIN attempts a ON a.attempt_id = p.attempt_id
          WHERE a.source = ?1 AND p.phase = 'document' AND a.closed_at IS NOT NULL
            AND a.verdict IN (?2, ?3, ?4)
            AND NOT (a.transport_status = ?5
                 AND EXISTS (SELECT 1 FROM attempts f
                              WHERE f.story_id = a.story_id
                                AND f.attempt_id <> a.attempt_id)
                 AND NOT EXISTS (SELECT 1 FROM attempts f
                                  WHERE f.story_id = a.story_id
                                    AND f.attempt_id <> a.attempt_id
                                    AND f.closed_at IS NOT NULL
                                    AND f.verdict IN (?2, ?3, ?4)))
          ORDER BY p.url",
    )?;
    let urls = statement
        .query_map(
            params![
                source.as_str(),
                Verdict::Usable.name(),
                Verdict::Empty.name(),
                Verdict::PermanentFailure.name(),
                MOVED_PERMANENTLY
            ],
            |row| row.get(0),
        )?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(urls)
}

/// One walked poll as `Committer::record_walk` writes it on the index's usable attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkRecord<'a> {
    pub continuity: &'a str,
    pub through: Option<u64>,
    pub gone: u32,
    pub other_language: u32,
    pub unread: u32,
}

/// Every index payload one run of `source` filed under `verdict`, earliest answer first.
fn index_pages(
    db: &Connection,
    run: &str,
    source: &SourceId,
    verdict: Verdict,
) -> Result<Vec<IndexPayload>, StoreError> {
    let mut statement = db.prepare(
        "SELECT p.attempt_id, p.url, p.raw_blob, a.received_at, p.headers
           FROM payloads p JOIN attempts a ON a.attempt_id = p.attempt_id
          WHERE a.run_id = ?1 AND a.source = ?2 AND p.phase = 'index' AND a.verdict = ?3
          ORDER BY a.received_at, p.attempt_id",
    )?;
    let rows = statement
        .query_map(params![run, source.as_str(), verdict.name()], |row| {
            Ok(IndexPayload {
                attempt_id: row.get(0)?,
                url: row.get(1)?,
                raw_blob: row.get(2)?,
                received_at: row.get(3)?,
                headers: row.get(4)?,
            })
        })?
        .collect::<Result<Vec<IndexPayload>, _>>()?;
    Ok(rows)
}

/// One robots row as `StoreError::RobotsReplayDiffers` names it.
fn described(host: &str, answer: &RobotsAnswer) -> String {
    match answer.blob() {
        Some(blob) => format!("{host} {} {}", answer.name(), blob.hex()),
        None => format!("{host} {}", answer.name()),
    }
}

/// The robots facts `collect` checks before its lease (architecture.md section 11.2), read-only.
/// No commit log, and a log at a version before the `robots` table, hold no fetch.
#[derive(Debug)]
pub struct RobotsLedger {
    db: Option<Connection>,
    /// Whether the log holds `payloads` (user_version 6), where a newer robots body is named.
    linked: bool,
    blobs: BlobStore,
}

/// Whether the commit log holds a table of this name.
fn holds_table(db: &Connection, table: &str) -> Result<bool, StoreError> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )?)
}

/// The body of a robots row: `robots.blob` before user_version 6, the payload's after it.
const ROBOTS_BODY: &str = "COALESCE(r.blob, p.raw_blob)";
const ROBOTS_PAYLOAD: &str = "LEFT JOIN payloads p ON p.attempt_id = r.attempt_id";

/// One robots row as an answer. The `answer` column decides, because a 404's body is a payload too.
fn robots_answer(
    blobs: &BlobStore,
    attempt: String,
    answer: &str,
    body: Option<String>,
) -> Result<RobotsAnswer, StoreError> {
    if answer != RobotsAnswer::Absent.name() {
        let Some(hex) = body else {
            return Err(StoreError::RobotsBodyUnlinked { attempt });
        };
        return match blobs.named(&hex) {
            Some(blob) => Ok(RobotsAnswer::Present(blob)),
            None => Err(StoreError::BlobAbsent { digest: hex }),
        };
    }
    Ok(RobotsAnswer::Absent)
}

impl RobotsLedger {
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        let blobs = BlobStore::new(root.join(BLOB_DIR), WRITE_POLICY);
        let log = root.join(COMMIT_LOG);
        if !log.exists() {
            return Ok(Self {
                db: None,
                linked: false,
                blobs,
            });
        }
        let db = read_only(&log)?;
        let found = user_version(&db)?;
        if found > SCHEMA_VERSION {
            return Err(StoreError::SchemaVersion {
                found,
                expected: SCHEMA_VERSION,
            });
        }
        let has_robots = holds_table(&db, "robots")?;
        let linked = holds_table(&db, "payloads")?;
        Ok(Self {
            db: has_robots.then_some(db),
            linked,
            blobs,
        })
    }

    /// The newest ANSWERED fetch of `host`, by `closed_at` then `attempt_id`: a failed fetch files
    /// no robots row and is skipped. A present answer whose blob is not on disk is `BlobAbsent`.
    pub fn newest_robots(&self, host: &str) -> Result<Option<RobotsAnswer>, StoreError> {
        let Some(db) = self.db.as_ref() else {
            return Ok(None);
        };
        let (body, join) = if self.linked {
            (ROBOTS_BODY, ROBOTS_PAYLOAD)
        } else {
            ("r.blob", "")
        };
        let row: Option<(String, String, Option<String>)> = db
            .query_row(
                &format!(
                    "SELECT r.attempt_id, r.answer, {body} FROM robots r
                       JOIN attempts a ON a.attempt_id = r.attempt_id {join}
                      WHERE a.source = ?1 AND a.target_window = ?2 AND r.host = ?2
                      ORDER BY a.closed_at DESC, a.attempt_id DESC
                      LIMIT 1"
                ),
                params![ROBOTS_SOURCE, host],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        row.map(|(attempt, answer, body)| robots_answer(&self.blobs, attempt, &answer, body))
            .transpose()
    }
}

fn refuse_another_shape(db: &Connection, found: usize) -> Result<(), StoreError> {
    let columns = columns_that_differ(db, found)?;
    if columns.is_empty() {
        Ok(())
    } else {
        Err(StoreError::ShapeDiffers { found, columns })
    }
}

/// Brings a store from the version it holds to [`SCHEMA_VERSION`] in one transaction, so a crash
/// mid-migration leaves the old version whole. A version above ours is refused before any write.
fn migrate(db: &mut Connection) -> Result<(), StoreError> {
    let found = user_version(db)?;
    let Some(from) = usize::try_from(found)
        .ok()
        .filter(|from| *from <= MIGRATIONS.len())
    else {
        return Err(StoreError::SchemaVersion {
            found,
            expected: SCHEMA_VERSION,
        });
    };
    if from == MIGRATIONS.len() {
        return Ok(());
    }
    // A no-op inside a transaction (SQLite docs, PRAGMA foreign_keys), so set around it.
    db.pragma_update(None, "foreign_keys", false)?;
    let migrated = migrate_from(db, from);
    db.pragma_update(None, "foreign_keys", true)?;
    migrated
}

fn migrate_from(db: &mut Connection, from: usize) -> Result<(), StoreError> {
    let transaction = db.transaction()?;
    refuse_another_shape(&transaction, from)?;
    if from == 0 {
        transaction
            .execute_batch(SCHEMA_V0)
            .map_err(step_failed(from, MigrationStep::CreatingTheV0Tables))?;
    }
    for (index, step) in MIGRATIONS.iter().enumerate().skip(from) {
        transaction
            .execute_batch(step)
            .map_err(step_failed(from, MigrationStep::ToUserVersion(index + 1)))?;
    }
    let dangling: Option<(String, i64)> = transaction
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    if let Some((table, rowid)) = dangling {
        return Err(StoreError::MigrationFoundADanglingReference { table, rowid });
    }
    transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    transaction.commit()?;
    Ok(())
}

fn step_failed(from: usize, step: MigrationStep) -> impl FnOnce(rusqlite::Error) -> StoreError {
    move |failure| StoreError::MigrationFailed {
        from,
        step,
        cause: match failure {
            rusqlite::Error::SqlInputError { msg, .. } => msg,
            other => other.to_string(),
        },
    }
}

/// A column as `PRAGMA table_info` states it: declared type, NOT NULL, default, primary key rank.
type ColumnShape = (String, bool, Option<String>, i64);

fn columns_of(db: &Connection, table: &str) -> Result<BTreeMap<String, ColumnShape>, StoreError> {
    let mut statement =
        db.prepare("SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1)")?;
    let columns = statement
        .query_map([table], |row| {
            Ok((
                row.get(0)?,
                (row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?),
            ))
        })?
        .collect::<Result<BTreeMap<String, ColumnShape>, _>>()?;
    Ok(columns)
}

/// Every `table.column` whose shape differs from the one a store at `found` was written with:
/// `SCHEMA_V0` replayed with `MIGRATIONS[..found]`. A table a v0 store lacks is absent here,
/// because `SCHEMA_V0` creates it whole; a table a later version lacks names each of its columns.
fn columns_that_differ(db: &Connection, found: usize) -> Result<Vec<String>, StoreError> {
    let frozen = connect(Path::new(IN_MEMORY), OpenFlags::default())?;
    frozen.execute_batch(SCHEMA_V0)?;
    for step in MIGRATIONS.iter().take(found) {
        frozen.execute_batch(step)?;
    }
    let mut statement = frozen.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
         ORDER BY name",
    )?;
    let tables = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<String>, _>>()?;
    let mut differing = Vec::new();
    for table in tables {
        let held = columns_of(db, &table)?;
        if held.is_empty() && found == 0 {
            continue;
        }
        let declared = columns_of(&frozen, &table)?;
        let names: BTreeSet<&String> = declared.keys().chain(held.keys()).collect();
        differing.extend(
            names
                .into_iter()
                .filter(|name| declared.get(*name) != held.get(*name))
                .map(|name| format!("{table}.{name}")),
        );
    }
    Ok(differing)
}

fn contiguous(seqs: &[i64]) -> Vec<SeqRange> {
    let mut spans: Vec<SeqRange> = Vec::new();
    for &seq in seqs {
        match spans.last_mut() {
            Some(span) if span.seq_hi + 1 == seq => span.seq_hi = seq,
            _ => spans.push(SeqRange {
                seq_lo: seq,
                seq_hi: seq,
            }),
        }
    }
    spans
}

/// The single writer. Holds the lease for its whole life, because dropping the lock file releases
/// the flock.
#[derive(Debug)]
pub struct Committer {
    root: PathBuf,
    run: RunId,
    db: Connection,
    blobs: BlobStore,
    /// `Answered` and `Finalised` wait here until [`Committer::record`] opens the one transaction
    /// that commits them with the item and blob rows. `Opened` does not wait: it is durable
    /// before the socket, which is what records a hang.
    pending: Vec<AttemptEvent>,
    /// The news part of the one `Opened` that [`Committer::open_described`] is writing.
    described: Option<Opening>,
    lease: Lease,
}

impl Committer {
    /// Takes the lease and opens the commit log, creating both if they are absent.
    pub fn open(root: impl Into<PathBuf>, run: &RunId) -> Result<Self, StoreError> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        let lease = Lease::take(&root.join(LOCK_FILE))?;
        let mut db = connect(&root.join(COMMIT_LOG), OpenFlags::default())?;
        db.execute_batch(CONNECTION)?;
        migrate(&mut db)?;
        refuse_a_current_log_without_its_dictionary_tables(&db)?;
        let blobs = BlobStore::new(root.join(BLOB_DIR), WRITE_POLICY);
        if let Some(hex) = active_dictionary(&db)? {
            blobs.activate(&blobs.load_dictionary(&hex)?)?;
        }
        Ok(Self {
            blobs,
            root,
            run: run.clone(),
            db,
            pending: Vec::new(),
            described: None,
            lease,
        })
    }

    /// Opens `request`'s slot under its news part: `news_provider::open_slot`'s call. The
    /// description is held for this one `Opened` and dropped whatever the result, so an open that
    /// fails before its write leaves none for another request's row.
    pub fn open_described(
        &mut self,
        opening: Opening,
        request: &WireRequest,
        run: &RunId,
        ordinal: u32,
        at: ObservationTime,
    ) -> Result<AttemptSlot, LedgerError> {
        self.described = Some(opening);
        let opened = AttemptSlot::open(self, request, run, ordinal, at);
        self.described = None;
        opened
    }

    #[must_use]
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    #[must_use]
    pub fn run(&self) -> &RunId {
        &self.run
    }

    /// Every committed item no segment carries, oldest `seq` first, with the publication day each
    /// one belongs under.
    pub fn unpublished_rows(&self) -> Result<Vec<ExportRow>, StoreError> {
        let mut statement = self.db.prepare(&format!(
            "SELECT i.seq, i.item_id, i.story_id, i.doc_id, i.attempt_id, a.source,
                    i.valid_at, i.valid_day, i.valid_tz, i.valid_minute, i.valid_refused,
                    i.observed_at, i.valid_disputed, i.earliest_valid_at, i.raw_blob,
                    i.body_blob, i.committed_at, {VALID_DATE}
             FROM items i JOIN attempts a ON a.attempt_id = i.attempt_id
             WHERE NOT {}
             ORDER BY i.seq",
            covered_by_a_segment()
        ))?;
        let rows = statement
            .query_map([], |row| {
                Ok(ExportRow {
                    seq: row.get(0)?,
                    item_id: row.get(1)?,
                    story_id: row.get(2)?,
                    doc_id: row.get(3)?,
                    attempt_id: row.get(4)?,
                    source: row.get(5)?,
                    valid_at: row.get(6)?,
                    valid_day: row.get(7)?,
                    valid_tz: row.get(8)?,
                    valid_minute: row.get(9)?,
                    valid_refused: row.get(10)?,
                    observed_at: row.get(11)?,
                    valid_disputed: row.get(12)?,
                    earliest_valid_at: row.get(13)?,
                    raw_blob: row.get(14)?,
                    body_blob: row.get(15)?,
                    committed_at: row.get(16)?,
                    valid_date: row.get(17)?,
                })
            })?
            .collect::<Result<Vec<ExportRow>, _>>()?;
        Ok(rows)
    }

    pub fn unpublished_seq_ranges(&self) -> Result<Vec<SeqRange>, StoreError> {
        unpublished_seq_ranges(&self.db)
    }

    /// Files a segment that is already at its final name. Called after the rename and never
    /// before: a row about a file that is not there is accepted attack A2.6's own failure.
    pub fn record_published(
        &mut self,
        segment: &PublishedSegment,
        at: ObservationTime,
    ) -> Result<(), StoreError> {
        self.db.execute(
            "INSERT INTO published
                 (segment_digest, run_id, valid_date, path, seq_lo, seq_hi, rows, published_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                segment.segment_digest,
                segment.run_id,
                segment.valid_date,
                segment.path,
                segment.seq_lo,
                segment.seq_hi,
                segment.rows,
                stamp(at.inner())
            ],
        )?;
        Ok(())
    }

    /// Stores a payload under its own digest, before any transaction opens.
    pub fn put_blob(&self, payload: &[u8]) -> Result<BlobDigest, StoreError> {
        Ok(self.blobs.put(self.run.as_str(), payload)?.digest)
    }

    /// The blob tree this writer puts into, under its lease.
    #[must_use]
    pub fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    /// Removes every staging file in the blob tree: under this lease no other write is in
    /// flight, so each is what a crash or a failed write left (§3.9, `blobs compress`).
    pub fn remove_staging_leftovers(&self) -> Result<usize, StoreError> {
        Ok(self.blobs.remove_staging_files(&self.lease)?)
    }

    /// Files a dictionary already stored by [`BlobStore::store_dictionary`] and makes it the one
    /// `put` compresses with. `false` when it was already the active one. The file is loaded
    /// first, so no activation row ever names a dictionary the store does not hold.
    pub fn record_dictionary(
        &mut self,
        dictionary: &Dictionary,
        trained: &Trained,
        at: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        self.blobs.load_dictionary(dictionary.hex())?;
        let stamped = stamp(at);
        let transaction = self.db.transaction()?;
        transaction.execute(
            "INSERT INTO dictionaries (digest, bytes, samples, sample_bytes, run_id, trained_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT(digest) DO NOTHING",
            params![
                dictionary.hex(),
                i64::try_from(dictionary.bytes().len()).unwrap_or(i64::MAX),
                i64::try_from(trained.samples).unwrap_or(i64::MAX),
                i64::try_from(trained.sample_bytes).unwrap_or(i64::MAX),
                self.run.as_str(),
                stamped
            ],
        )?;
        let changed = active_dictionary(&transaction)?.as_deref() != Some(dictionary.hex());
        if changed {
            transaction.execute(
                "INSERT INTO dictionary_activations (digest, run_id, activated_at)
                 VALUES (?1, ?2, ?3)",
                params![dictionary.hex(), self.run.as_str(), stamped],
            )?;
        }
        transaction.commit()?;
        self.blobs.activate(dictionary)?;
        Ok(changed)
    }

    /// A payload this store already holds, named by its hex.
    pub fn blob_named(&self, hex: &str) -> Result<BlobDigest, StoreError> {
        self.blobs.named(hex).ok_or_else(|| StoreError::BlobAbsent {
            digest: hex.to_owned(),
        })
    }

    /// The counts `news_provider::Outcome::decide` is asked against, oldest first. How many of
    /// them make a baseline is the caller's: `Baseline::from_trailing_ok` states the attempt
    /// count it used, and no floor fires in this slice (architecture.md section 3.2, `collapsed`).
    pub fn ok_vendor_rows(&self, source: &SourceId) -> Result<Vec<u32>, StoreError> {
        let mut statement = self.db.prepare(
            "SELECT vendor_rows FROM attempts
             WHERE source = ?1 AND outcome = ?2 AND vendor_rows IS NOT NULL
             ORDER BY closed_at, attempt_id",
        )?;
        let counts = statement
            .query_map(params![source.as_str(), OUTCOME_OK], |row| row.get(0))?
            .collect::<Result<Vec<u32>, _>>()?;
        Ok(counts)
    }

    /// The story ids this store already holds a COMMITTED item for, under one (source, target
    /// window). "Covered" is a committed item and never an attempt that merely returned ok: an ok
    /// attempt that committed nothing is a gap the next run must still close, and keying this on
    /// the attempt outcome would hide it. The driver hands this set to the provider so a
    /// `vendor_archive` re-run fetches only the uncovered accessions (§8 row R20). No cutoff: the
    /// driver holds the write lease and plans against everything the store already holds.
    pub fn covered_story_ids(
        &self,
        source: &SourceId,
        target: &TargetWindow,
    ) -> Result<BTreeSet<String>, StoreError> {
        let mut statement = self.db.prepare(
            "SELECT DISTINCT i.story_id FROM items i
             JOIN attempts a ON a.attempt_id = i.attempt_id
             WHERE a.source = ?1 AND a.target_window = ?2",
        )?;
        let covered = statement
            .query_map(params![source.as_str(), target.as_str()], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<Result<BTreeSet<String>, _>>()?;
        Ok(covered)
    }

    /// Section 11.1's held read. A NULL status or count is held through the `COALESCE`s: without
    /// them SQLite evaluates the `NOT (...)` to NULL and drops the row. `body_limit` is the
    /// body limit in force now: a cut body is exactly the limit it was cut at (section 3.9).
    pub fn held_story_ids(
        &self,
        source: &SourceId,
        body_limit: u64,
    ) -> Result<BTreeSet<String>, StoreError> {
        let mut statement = self.db.prepare(
            "SELECT i.story_id FROM items i
             JOIN attempts a ON a.attempt_id = i.attempt_id
             WHERE a.source = ?1
             UNION
             SELECT story_id FROM attempts
             WHERE source = ?1 AND story_id IS NOT NULL AND closed_at IS NOT NULL
               AND verdict IN (?2, ?3, ?4)
               AND NOT (verdict = ?4 AND COALESCE(transport_status, 0) BETWEEN ?5 AND ?6)
               AND NOT (verdict = ?4 AND EXISTS (
                        SELECT 1 FROM payloads p JOIN blobs b ON b.digest = p.raw_blob
                         WHERE p.attempt_id = attempts.attempt_id AND p.truncated = 1
                           AND b.bytes < ?7))
               AND NOT (verdict = ?2 AND COALESCE(listing_unusable, 0) > 0)",
        )?;
        let held = statement
            .query_map(
                params![
                    source.as_str(),
                    Verdict::Usable.name(),
                    Verdict::Empty.name(),
                    Verdict::PermanentFailure.name(),
                    REDIRECTS.start(),
                    REDIRECTS.end(),
                    i64::try_from(body_limit).unwrap_or(i64::MAX)
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<BTreeSet<String>, _>>()?;
        Ok(held)
    }

    /// Records how many in-universe follow-ups an index attempt named. One count per index
    /// attempt, stable across runs, so the coverage reader takes the MAX. A plain annotation
    /// column and not an item-row invariant, so it is its own `UPDATE` rather than part of the
    /// one commit transaction.
    pub fn record_planned_coverage(
        &mut self,
        attempt_id: &str,
        matched: u32,
    ) -> Result<(), StoreError> {
        self.db.execute(
            "UPDATE attempts SET matched = ?2 WHERE attempt_id = ?1",
            params![attempt_id, matched],
        )?;
        Ok(())
    }

    /// Records how many follow-ups a live index attempt left unissued because the store held them:
    /// section 11.1's `held`, the number `ledger --check` subtracts. Same shape as
    /// [`Committer::record_planned_coverage`]: its own `UPDATE` after the commit.
    pub fn record_held(&mut self, attempt_id: &str, held: u32) -> Result<(), StoreError> {
        self.db.execute(
            "UPDATE attempts SET held = ?2 WHERE attempt_id = ?1",
            params![attempt_id, held],
        )?;
        Ok(())
    }

    /// Section 8 row R15 for a story a live index did not fetch: a listed minute that differs from
    /// the minute of the item first sighting kept is one `relisted` row on `attempt_id`. A listing
    /// that is not a minute, and a story with no minute-dated item, are not compared. How many
    /// were compared, equal or not, is `attempts.relisted_compared`, written whatever the count.
    pub fn record_relisted(
        &mut self,
        attempt_id: &str,
        relisted: &[Relisted],
    ) -> Result<(), StoreError> {
        let transaction = self.db.transaction()?;
        let mut compared: u32 = 0;
        for one in relisted {
            let (Published::AtMinute(minute), Some(raw)) = (&one.listed, &one.listed_raw) else {
                continue;
            };
            let listed = stamp(minute.start());
            let kept: Option<Option<String>> = transaction
                .query_row(
                    "SELECT valid_minute FROM items WHERE story_id = ?1
                      ORDER BY observed_at, seq LIMIT 1",
                    params![one.story_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(stored) = kept.flatten() else {
                continue;
            };
            compared = compared.saturating_add(1);
            if stored != listed {
                transaction.execute(
                    "INSERT INTO relisted
                         (attempt_id, story_id, listed_raw, listed_minute, stored_minute)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![attempt_id, one.story_id, raw, listed, stored],
                )?;
            }
        }
        transaction.execute(
            "UPDATE attempts SET relisted_compared = ?2 WHERE attempt_id = ?1",
            params![attempt_id, compared],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// One `deferred` row under this store's run (S7-D4): a request the run did not ask.
    pub fn record_deferred(&mut self, deferred: &Deferred) -> Result<(), StoreError> {
        self.db.execute(
            "INSERT INTO deferred
                 (run_id, source, target_window, host, url, phase, story_id, listed_date, reason,
                  deferred_at, listed_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                self.run.as_str(),
                deferred.source,
                deferred.target_window,
                deferred.host,
                deferred.url,
                deferred.phase.name(),
                deferred.story_id,
                deferred.listed_date,
                deferred.reason.name(),
                stamp(deferred.at.inner()),
                deferred.listed_by
            ],
        )?;
        Ok(())
    }

    /// S7-D5's reader: `source`'s `document` rows no `deferred_closed` row names, oldest first.
    /// An `index` row is never carried and never closed: the next run asks its indexes anyway.
    pub fn open_deferred(&self, source: &SourceId) -> Result<Vec<OpenDeferred>, StoreError> {
        let mut statement = self.db.prepare(
            "SELECT d.deferred_id, d.target_window, d.url, d.story_id, d.listed_date, d.deferred_at,
                    d.listed_by
               FROM deferred d
              WHERE d.source = ?1 AND d.phase = ?2
                AND NOT EXISTS (SELECT 1 FROM deferred_closed c
                                 WHERE c.deferred_id = d.deferred_id)
              ORDER BY d.deferred_at, d.deferred_id",
        )?;
        let rows = statement
            .query_map(
                params![source.as_str(), RequestPhase::Document.name()],
                |row| {
                    let at: String = row.get(5)?;
                    let deferred_at = DateTime::parse_from_rfc3339(&at)
                        .map_err(|failure| {
                            rusqlite::Error::FromSqlConversionFailure(
                                5,
                                rusqlite::types::Type::Text,
                                Box::new(failure),
                            )
                        })?
                        .with_timezone(&Utc);
                    Ok(OpenDeferred {
                        deferred_id: row.get(0)?,
                        target_window: row.get(1)?,
                        url: row.get(2)?,
                        story_id: row.get(3)?,
                        listed_date: row.get(4)?,
                        deferred_at,
                        listed_by: row.get(6)?,
                    })
                },
            )?
            .collect::<Result<Vec<OpenDeferred>, _>>()?;
        Ok(rows)
    }

    /// Section 11.1's released cuts: each story of `source` whose latest attempt (by rowid, the
    /// order attempts are opened in) is a permanent failure stored cut shorter than
    /// `body_limit`. A later attempt of the story, whatever its answer, ends the release, so a
    /// re-ask is asked once.
    pub fn released_cuts(
        &self,
        source: &SourceId,
        body_limit: u64,
    ) -> Result<Vec<ReleasedCut>, StoreError> {
        let mut statement = self.db.prepare(
            "SELECT a.story_id, a.target_window, p.url, p.listed_date, a.listed_by, a.closed_at
               FROM attempts a
               JOIN payloads p ON p.attempt_id = a.attempt_id
               JOIN blobs b ON b.digest = p.raw_blob
              WHERE a.source = ?1 AND a.story_id IS NOT NULL AND a.verdict = ?2
                AND p.truncated = 1 AND b.bytes < ?3
                AND NOT EXISTS (SELECT 1 FROM attempts later
                                 WHERE later.source = a.source AND later.story_id = a.story_id
                                   AND later.rowid > a.rowid)
              ORDER BY a.closed_at, a.attempt_id",
        )?;
        let released = statement
            .query_map(
                params![
                    source.as_str(),
                    Verdict::PermanentFailure.name(),
                    i64::try_from(body_limit).unwrap_or(i64::MAX),
                ],
                |row| {
                    let at: String = row.get(5)?;
                    let closed_at = DateTime::parse_from_rfc3339(&at)
                        .map_err(|failure| {
                            rusqlite::Error::FromSqlConversionFailure(
                                5,
                                rusqlite::types::Type::Text,
                                Box::new(failure),
                            )
                        })?
                        .with_timezone(&Utc);
                    Ok(ReleasedCut {
                        story_id: row.get(0)?,
                        target_window: row.get(1)?,
                        url: row.get(2)?,
                        listed_date: row.get(3)?,
                        listed_by: row.get(4)?,
                        closed_at,
                    })
                },
            )?
            .collect::<Result<Vec<ReleasedCut>, _>>()?;
        Ok(released)
    }

    /// One `deferred_closed` row per id under this store's run, in one transaction; a row closed
    /// before is refused by its key and nothing of the call is kept.
    pub fn close_deferred(
        &mut self,
        deferred_ids: &[i64],
        closing: &Closing,
        at: ObservationTime,
    ) -> Result<(), StoreError> {
        let transaction = self.db.transaction()?;
        for id in deferred_ids {
            transaction.execute(
                "INSERT INTO deferred_closed (deferred_id, run_id, closed_as, attempt_id, closed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    id,
                    self.run.as_str(),
                    closing.name(),
                    closing.attempt_id(),
                    stamp(at.inner())
                ],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Every attempt this store opened and never finalised, oldest first. The startup sweep's
    /// input: without it an attempt killed between `open` and `close` is in flight forever with a
    /// growing age (architecture.md section 3.2's `Abandoned` row).
    pub fn attempts_in_flight(&self) -> Result<Vec<String>, StoreError> {
        let mut statement = self.db.prepare(
            "SELECT attempt_id FROM attempts WHERE closed_at IS NULL ORDER BY opened_at,
                 attempt_id",
        )?;
        let open = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(open)
    }

    /// The ONLY way an item enters the archive. It takes the closed attempt, so there is no
    /// signature that stores a row without storing how it got there, and no `add_items`.
    pub fn record(
        &mut self,
        closed: AttemptReceipt,
        payload: Option<&Payload>,
        rows: &[ItemRow],
        committed_at: ObservationTime,
    ) -> Result<CommitReceipt, StoreError> {
        let attempt = closed.attempt_id().hex().to_owned();
        if let Some(standing) = self.standing(&attempt)? {
            if !self.holds_exactly(&attempt, rows)? {
                return Err(StoreError::ReplayWithDifferentItems { attempt });
            }
            if self.payload_of(&attempt)? != payload.map(PayloadRow::of) {
                return Err(StoreError::ReplayWithDifferentPayload { attempt });
            }
            self.pending.retain(|event| attempt_of(event) != attempt);
            return Ok(standing);
        }
        self.admits(&attempt, &closed, !rows.is_empty() || payload.is_some())?;
        let lengths = self.lengths_of(blobs_of(payload, rows))?;
        let reserved = self.reserve(&attempt, rows.len(), committed_at)?;
        let events = self.pending_of(&attempt);
        let stamped = stamp(committed_at.inner());
        let transaction = self.db.transaction()?;
        for event in &events {
            apply(&transaction, event)?;
        }
        let (blobs_indexed, bytes) = index_blobs(&transaction, &lengths, &stamped)?;
        if let Some(payload) = payload {
            link(&transaction, &attempt, payload)?;
        }
        let mut items_new: i64 = 0;
        if let Some((seq_lo, _)) = reserved {
            for (offset, row) in rows.iter().enumerate() {
                let story = row.story_id.hex();
                let observed_at = stamp(row.observed.inner());
                let published = publication(row)?;
                let (disputed, earliest) = dispute(&transaction, story, &published)?;
                if wins(first_observed(&transaction, story)?.as_ref(), &observed_at) {
                    items_new += 1;
                }
                transaction.execute(
                    "INSERT INTO items
                         (seq, item_id, story_id, doc_id, attempt_id, valid_at, valid_day,
                          valid_tz, valid_refused, observed_at, valid_disputed, earliest_valid_at,
                          raw_blob, body_blob, committed_at, valid_raw, valid_field, valid_source,
                          valid_minute)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                             ?16, ?17, ?18, ?19)",
                    params![
                        seq_lo + i64::try_from(offset).unwrap_or(0),
                        row.item_id.hex(),
                        story,
                        row.doc_id.as_ref().map(Digest::hex),
                        attempt,
                        published.instant,
                        published.day,
                        published.zone,
                        published.refused,
                        observed_at,
                        disputed,
                        earliest,
                        row.raw_blob.hex(),
                        row.body_blob.as_ref().map(BlobDigest::hex),
                        stamped,
                        row.valid_raw,
                        row.valid_field,
                        row.valid_source.name(),
                        published.minute
                    ],
                )?;
            }
        }
        transaction.execute(
            "UPDATE attempts SET items_new = ?2 WHERE attempt_id = ?1",
            params![attempt, items_new],
        )?;
        transaction.commit()?;
        self.pending.retain(|event| attempt_of(event) != attempt);
        Ok(CommitReceipt {
            attempt_id: attempt,
            seq_lo: reserved.map(|(lo, _)| lo),
            seq_hi: reserved.map(|(_, hi)| hi),
            items_committed: u32::try_from(rows.len()).unwrap_or(u32::MAX),
            blobs_indexed,
            bytes,
            changed: true,
        })
    }

    /// The door for a robots.txt answer: `record`'s checks, then the attempt's pending events, the
    /// blob's index row, the payload row and the `robots` row in one transaction (architecture.md
    /// section 3.2). The body is named by the payload row alone, so `robots.blob` is NULL.
    pub fn record_robots(
        &mut self,
        closed: AttemptReceipt,
        host: &str,
        answer: &RobotsAnswer,
        payload: &Payload,
        committed_at: ObservationTime,
    ) -> Result<CommitReceipt, StoreError> {
        let attempt = closed.attempt_id().hex().to_owned();
        if let Some(blob) = answer.blob() {
            if blob.hex() != payload.raw_blob {
                return Err(StoreError::RobotsAnswerIsNotItsPayload {
                    attempt,
                    answer: blob.hex().to_owned(),
                    payload: payload.raw_blob.clone(),
                });
            }
        }
        if let Some(standing) = self.standing(&attempt)? {
            let recorded = self.robots_row(&attempt)?;
            let replayed = (host.to_owned(), answer.clone());
            if recorded.as_ref() != Some(&replayed) {
                return Err(StoreError::RobotsReplayDiffers {
                    attempt,
                    recorded: recorded.as_ref().map_or_else(
                        || "no robots row".to_owned(),
                        |(host, answer)| described(host, answer),
                    ),
                    replayed: described(&replayed.0, &replayed.1),
                });
            }
            if self.payload_of(&attempt)? != Some(PayloadRow::of(payload)) {
                return Err(StoreError::ReplayWithDifferentPayload { attempt });
            }
            self.pending.retain(|event| attempt_of(event) != attempt);
            return Ok(standing);
        }
        self.admits(&attempt, &closed, true)?;
        let lengths = self.lengths_of(blobs_of(Some(payload), &[]))?;
        let events = self.pending_of(&attempt);
        let stamped = stamp(committed_at.inner());
        let transaction = self.db.transaction()?;
        for event in &events {
            apply(&transaction, event)?;
        }
        let (blobs_indexed, bytes) = index_blobs(&transaction, &lengths, &stamped)?;
        link(&transaction, &attempt, payload)?;
        transaction.execute(
            "INSERT INTO robots (attempt_id, host, answer, blob) VALUES (?1, ?2, ?3, NULL)",
            params![attempt, host, answer.name()],
        )?;
        transaction.commit()?;
        self.pending.retain(|event| attempt_of(event) != attempt);
        Ok(CommitReceipt {
            attempt_id: attempt,
            seq_lo: None,
            seq_hi: None,
            items_committed: 0,
            blobs_indexed,
            bytes,
            changed: true,
        })
    }

    /// The robots row an attempt filed, as `record_robots` was handed it.
    fn robots_row(&self, attempt: &str) -> Result<Option<(String, RobotsAnswer)>, StoreError> {
        let row: Option<(String, String, Option<String>)> = self
            .db
            .query_row(
                &format!(
                    "SELECT r.host, r.answer, {ROBOTS_BODY} FROM robots r {ROBOTS_PAYLOAD}
                      WHERE r.attempt_id = ?1"
                ),
                params![attempt],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        row.map(|(host, answer, body)| {
            robots_answer(&self.blobs, attempt.to_owned(), &answer, body).map(|read| (host, read))
        })
        .transpose()
    }

    /// The link row P10 filed for `attempt`; `None` for an attempt with no answer and for every
    /// attempt closed before user_version 6.
    pub fn payload_of(&self, attempt: &str) -> Result<Option<PayloadRow>, StoreError> {
        Ok(self
            .db
            .query_row(
                "SELECT url, phase, listed_date, raw_blob, headers, truncated FROM payloads
                  WHERE attempt_id = ?1",
                params![attempt],
                |row| {
                    Ok(PayloadRow {
                        url: row.get(0)?,
                        phase: row.get(1)?,
                        listed_date: row.get(2)?,
                        raw_blob: row.get(3)?,
                        headers: row.get(4)?,
                        truncated: row.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    /// Every usable index payload this run's `source` attempts filed, earliest answer first: a
    /// paged index's pages (section 11.2).
    pub fn usable_index_pages(&self, source: &SourceId) -> Result<Vec<IndexPayload>, StoreError> {
        index_pages(&self.db, self.run.as_str(), source, Verdict::Usable)
    }

    /// Every index payload this run of `source` filed that answered with no row: a paged walk's
    /// end (section 11.2).
    pub fn empty_index_pages(&self, source: &SourceId) -> Result<Vec<IndexPayload>, StoreError> {
        index_pages(&self.db, self.run.as_str(), source, Verdict::Empty)
    }

    /// Records how a paged index's poll joins the poll before it, and its boundaries sharing no
    /// key by label (`boundaries`, in `open_web_feed::Generation::ALL` order), on its page-1
    /// attempt: its own `UPDATE` after the commit, as [`Committer::record_held`].
    pub fn record_continuity(
        &mut self,
        attempt_id: &str,
        continuity: &str,
        boundaries: [u32; 4],
    ) -> Result<(), StoreError> {
        let [same, older, newer, unknown] = boundaries;
        self.db.execute(
            "UPDATE attempts SET continuity = ?2, boundary_same_generation = ?3,
                    boundary_older_generation = ?4, boundary_newer_generation = ?5,
                    boundary_generation_unknown = ?6
              WHERE attempt_id = ?1",
            params![attempt_id, continuity, same, older, newer, unknown],
        )?;
        Ok(())
    }

    /// `walk_read`'s answered urls over this store, after this run's own attempts closed.
    pub fn answered_document_urls(&self, source: &SourceId) -> Result<Vec<String>, StoreError> {
        answered_urls(&self.db, source)
    }

    /// Records a walked poll on its index attempt: its own `UPDATE` after the commit, as
    /// [`Committer::record_continuity`].
    pub fn record_walk(&mut self, attempt_id: &str, walk: WalkRecord) -> Result<(), StoreError> {
        let through = walk
            .through
            .map(i64::try_from)
            .transpose()
            .map_err(|failure| rusqlite::Error::ToSqlConversionFailure(Box::new(failure)))?;
        self.db.execute(
            "UPDATE attempts SET continuity = ?2, walk_through = ?3, walk_gone = ?4,
                    walk_other_language = ?5, walk_unread = ?6
              WHERE attempt_id = ?1",
            params![
                attempt_id,
                walk.continuity,
                through,
                walk.gone,
                walk.other_language,
                walk.unread
            ],
        )?;
        Ok(())
    }

    /// Every index payload a `source` attempt filed, earliest answer first: the cross-check's
    /// input (architecture.md section 11.2, option C). Metadata only; `blob_bytes` reads one.
    pub fn index_payloads(&self, source: &SourceId) -> Result<Vec<IndexPayload>, StoreError> {
        let mut statement = self.db.prepare(
            "SELECT p.attempt_id, p.url, p.raw_blob, a.received_at, p.headers
               FROM payloads p JOIN attempts a ON a.attempt_id = p.attempt_id
              WHERE a.source = ?1 AND p.phase = 'index' AND a.received_at IS NOT NULL
              ORDER BY a.received_at, p.attempt_id",
        )?;
        let rows = statement
            .query_map(params![source.as_str()], |row| {
                Ok(IndexPayload {
                    attempt_id: row.get(0)?,
                    url: row.get(1)?,
                    raw_blob: row.get(2)?,
                    received_at: row.get(3)?,
                    headers: row.get(4)?,
                })
            })?
            .collect::<Result<Vec<IndexPayload>, _>>()?;
        Ok(rows)
    }

    /// The checks every door makes: the attempt was opened here, closed here, and an abandoned
    /// one carries nothing.
    fn admits(
        &self,
        attempt: &str,
        closed: &AttemptReceipt,
        carries: bool,
    ) -> Result<(), StoreError> {
        let attempt = attempt.to_owned();
        if !self.was_opened(&attempt)? {
            return Err(StoreError::AttemptNotOpened { attempt });
        }
        if !self.pending.iter().any(|event| closes(event, &attempt)) {
            return Err(StoreError::AttemptNotClosed { attempt });
        }
        if carries && closed.outcome().kind() == OutcomeKind::Interrupted {
            return Err(StoreError::ItemsUnderAbandonedAttempt { attempt });
        }
        Ok(())
    }

    fn lengths_of(&self, digests: Vec<String>) -> Result<Vec<(BlobDigest, u64)>, StoreError> {
        let mut lengths = Vec::new();
        for hex in digests {
            let digest = self.blob_named(&hex)?;
            let bytes = self.blobs.len_of(&digest)?;
            lengths.push((digest, bytes));
        }
        Ok(lengths)
    }

    fn pending_of(&self, attempt: &str) -> Vec<AttemptEvent> {
        self.pending
            .iter()
            .filter(|event| attempt_of(event) == attempt)
            .cloned()
            .collect()
    }

    /// The standing receipt of an attempt already closed in the log, so a replay is a no-op. A
    /// routine that cannot be run twice is a routine nobody can safely retry: the predecessor's
    /// pre-open feed died mid-file on 2026-09-10 on a UNIQUE violation because it had already run
    /// once that morning.
    fn standing(&self, attempt: &str) -> Result<Option<CommitReceipt>, StoreError> {
        let closed: Option<String> = self
            .db
            .query_row(
                "SELECT closed_at FROM attempts WHERE attempt_id = ?1 AND closed_at IS NOT NULL",
                params![attempt],
                |row| row.get(0),
            )
            .optional()?;
        if closed.is_none() {
            return Ok(None);
        }
        let (seq_lo, seq_hi, items): (Option<i64>, Option<i64>, i64) = self.db.query_row(
            "SELECT MIN(seq), MAX(seq), COUNT(*) FROM items WHERE attempt_id = ?1",
            params![attempt],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok(Some(CommitReceipt {
            attempt_id: attempt.to_owned(),
            seq_lo,
            seq_hi,
            items_committed: u32::try_from(items).unwrap_or(u32::MAX),
            blobs_indexed: 0,
            bytes: 0,
            changed: false,
        }))
    }

    /// Whether the `Opened` event for this attempt reached this store. Without it a receipt from
    /// another store commits nothing and reports success.
    /// Whether the rows already filed under `attempt` are exactly the ones offered again. The
    /// `item_id` set, not the count: two sets of one row each are not the same claim.
    fn holds_exactly(&self, attempt: &str, rows: &[ItemRow]) -> Result<bool, StoreError> {
        let mut statement = self
            .db
            .prepare("SELECT item_id FROM items WHERE attempt_id = ?1")?;
        let filed = statement
            .query_map(params![attempt], |row| row.get::<_, String>(0))?
            .collect::<Result<std::collections::BTreeSet<String>, _>>()?;
        let offered: std::collections::BTreeSet<String> = rows
            .iter()
            .map(|row| row.item_id.hex().to_owned())
            .collect();
        Ok(filed == offered)
    }

    /// The attempt's stored `provenance`, `None` when it is not recorded (section 3.2); an
    /// attempt with no row here is `AttemptNotOpened`, never "not recorded".
    pub fn provenance_of(&self, attempt: &str) -> Result<Option<String>, StoreError> {
        self.db
            .query_row(
                "SELECT provenance FROM attempts WHERE attempt_id = ?1",
                params![attempt],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| StoreError::AttemptNotOpened {
                attempt: attempt.to_owned(),
            })
    }

    fn was_opened(&self, attempt: &str) -> Result<bool, StoreError> {
        let opened: Option<String> = self
            .db
            .query_row(
                "SELECT opened_at FROM attempts WHERE attempt_id = ?1",
                params![attempt],
                |row| row.get(0),
            )
            .optional()?;
        Ok(opened.is_some())
    }

    /// Claims a `seq` range. Its own committed transaction, because a range the item transaction
    /// rolls back is otherwise handed out again (see [`SCHEMA_V0`]).
    fn reserve(
        &mut self,
        attempt: &str,
        count: usize,
        at: ObservationTime,
    ) -> Result<Option<(i64, i64)>, StoreError> {
        if count == 0 {
            return Ok(None);
        }
        let span = i64::try_from(count).unwrap_or(i64::MAX);
        let transaction = self.db.transaction()?;
        let high: i64 = transaction.query_row(
            "SELECT MAX((SELECT COALESCE(MAX(seq_hi), 0) FROM seq_reservations),
                        (SELECT COALESCE(MAX(seq), 0) FROM items))",
            [],
            |row| row.get(0),
        )?;
        let (seq_lo, seq_hi) = (high + 1, high + span);
        transaction.execute(
            "INSERT INTO seq_reservations (attempt_id, seq_lo, seq_hi, reserved_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![attempt, seq_lo, seq_hi, stamp(at.inner())],
        )?;
        transaction.commit()?;
        Ok(Some((seq_lo, seq_hi)))
    }

    fn commit_opened(&self, event: &AttemptEvent, opening: &Opening) -> Result<(), StoreError> {
        if let AttemptEvent::Opened {
            attempt_id,
            run,
            source,
            target_window,
            provenance,
            opened_at,
        } = event
        {
            self.db.execute(
                "INSERT INTO attempts
                     (attempt_id, run_id, source, target_window, filter_params, universe_version,
                      opened_at, hosts_version, story_id, extract_version, listed_by, provenance)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(attempt_id) DO NOTHING",
                params![
                    attempt_id.hex(),
                    run.as_str(),
                    source.as_str(),
                    target_window.as_str(),
                    opening.filter_params.hex(),
                    opening.universe_version.hex(),
                    stamp(opened_at.inner()),
                    opening.hosts_version.as_ref().map(FileDigest::hex),
                    opening.story_id.as_ref().map(Digest::hex),
                    opening.extract_version.as_ref().map(Digest::hex),
                    opening.listed_by,
                    provenance.name()
                ],
            )?;
        }
        Ok(())
    }
}

/// Why an `Opened` is refused: the roster, hosts and extraction versions, the story, `listed_by`
/// and `filter_params` of its row reach the store through `news_provider::open_slot` alone.
const UNDESCRIBED: &str = "the news store was not told what this attempt asks (open_slot)";

impl Sink for Committer {
    /// `Opened` commits here, under the `synchronous = FULL` of [`CONNECTION`], so it is on disk
    /// before the socket; the other three wait for [`Committer::record`]'s one transaction.
    fn write(&mut self, event: &AttemptEvent) -> Result<(), LedgerError> {
        match event {
            AttemptEvent::Opened { .. } => {
                let Some(opening) = self.described.as_ref() else {
                    return Err(LedgerError::WriteFailed {
                        event: event.name(),
                        detail: UNDESCRIBED.to_owned(),
                    });
                };
                self.commit_opened(event, opening)
                    .map_err(|failure| LedgerError::WriteFailed {
                        event: event.name(),
                        detail: failure.to_string(),
                    })
            }
            AttemptEvent::Answered { .. }
            | AttemptEvent::Finalised { .. }
            | AttemptEvent::Abandoned { .. } => {
                self.pending.push(event.clone());
                Ok(())
            }
        }
    }
}

/// Index rows for blobs already on disk; counts only the rows this transaction added.
fn index_blobs(
    db: &Connection,
    lengths: &[(BlobDigest, u64)],
    stamped: &str,
) -> Result<(u32, u64), StoreError> {
    let mut indexed = 0;
    let mut bytes = 0;
    for (digest, length) in lengths {
        let inserted = db.execute(
            "INSERT INTO blobs (digest, bytes, first_indexed_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(digest) DO NOTHING",
            params![
                digest.hex(),
                i64::try_from(*length).unwrap_or(i64::MAX),
                stamped
            ],
        )?;
        if inserted == 1 {
            indexed += 1;
            bytes += length;
        }
    }
    Ok((indexed, bytes))
}

/// Which attempt an event is about.
fn attempt_of(event: &AttemptEvent) -> &str {
    match event {
        AttemptEvent::Opened { attempt_id, .. }
        | AttemptEvent::Answered { attempt_id, .. }
        | AttemptEvent::Finalised { attempt_id, .. }
        | AttemptEvent::Abandoned { attempt_id, .. } => attempt_id.hex(),
    }
}

/// The distinct blob digests an answer's payload and its row set reference, raw and body alike.
/// The payload is named by hex, so one not on disk is `BlobAbsent` here, before any write.
fn blobs_of(payload: Option<&Payload>, rows: &[ItemRow]) -> Vec<String> {
    let mut digests: Vec<String> = payload
        .map(|payload| payload.raw_blob.clone())
        .into_iter()
        .chain(rows.iter().flat_map(|row| {
            std::iter::once(row.raw_blob.hex().to_owned())
                .chain(row.body_blob.as_ref().map(|body| body.hex().to_owned()))
        }))
        .collect();
    digests.sort();
    digests.dedup();
    digests
}

/// P10's link row, inside the transaction that closes its attempt.
fn link(db: &Connection, attempt: &str, payload: &Payload) -> Result<(), StoreError> {
    db.execute(
        "INSERT INTO payloads (attempt_id, url, phase, listed_date, raw_blob, headers, truncated)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            attempt,
            payload.url,
            payload.phase.name(),
            payload.listed_date,
            payload.raw_blob,
            payload.headers.to_json(),
            payload.truncated
        ],
    )?;
    Ok(())
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// Whether an event closes `attempt`. `record` commits the buffered events, so without this a
/// receipt closed against another `Sink` filed its rows under an attempt still in flight, and the
/// row was byte-identical to a crash between `open` and `close` - review 2026-11-13, 3 item rows.
fn closes(event: &AttemptEvent, attempt: &str) -> bool {
    attempt_of(event) == attempt && matches!(event, AttemptEvent::Finalised { .. })
}

/// Which visibility rule a row's publication value puts it under. [`Datedness::Undated`] is
/// reached by an observation that precedes its publication, which is stored with its evidence
/// rather than counted as unusable: architecture.md section 5 row 4.
fn datedness(row: &ItemRow) -> Datedness {
    match row.valid {
        Published::At(valid) => match Visibility::from_live(valid, row.observed) {
            Ok(window) => Datedness::Dated(window),
            Err(_) => Datedness::Undated {
                observed: row.observed,
            },
        },
        Published::AtMinute(minute) => Datedness::of_minute(minute, row.observed),
        Published::On { day, tz } => Datedness::DayDated {
            day,
            tz,
            observed: row.observed,
        },
        Published::Unknown => Datedness::Undated {
            observed: row.observed,
        },
    }
}

/// The publication value as its columns. Exactly one of the four carries it, which is what the
/// schema's own CHECK says.
#[derive(Default)]
struct Publication {
    instant: Option<String>,
    day: Option<String>,
    zone: Option<&'static str>,
    minute: Option<String>,
    refused: Option<String>,
}

impl Publication {
    fn instant(at: String) -> Self {
        Self {
            instant: Some(at),
            ..Self::default()
        }
    }

    fn minute(starts: String) -> Self {
        Self {
            minute: Some(starts),
            ..Self::default()
        }
    }

    fn day(day: NaiveDate, zone: &'static str) -> Self {
        Self {
            day: Some(day.to_string()),
            zone: Some(zone),
            ..Self::default()
        }
    }

    fn refused(at: String) -> Self {
        Self {
            refused: Some(at),
            ..Self::default()
        }
    }
}

/// A date reaches `valid_day` and `valid_tz`, an instant reaches `valid_at`, a minute reaches
/// `valid_minute`, and a value its own observation preceded reaches `valid_refused`. An item carrying no publication value at all
/// is refused rather than given an invented one.
fn publication(row: &ItemRow) -> Result<Publication, StoreError> {
    match datedness(row) {
        Datedness::Dated(window) => Ok(Publication::instant(stamp(window.valid().inner()))),
        Datedness::MinuteDated { minute, .. } => Ok(Publication::minute(stamp(minute.start()))),
        Datedness::DayDated { day, tz, .. } => Ok(Publication::day(day, tz)),
        // `lower_bound` is `None` for exactly one publication value, the unknown one, so this is
        // where a row with nothing to store in any of the three columns is turned away.
        Datedness::Undated { .. } => match row.valid.lower_bound() {
            Some(refused) => Ok(Publication::refused(stamp(refused))),
            None => Err(StoreError::ItemHasNoPublicationValue {
                item: row.item_id.hex().to_owned(),
            }),
        },
    }
}

/// The kept sighting's observation: first sighting wins, keyed on `story_id` and never on the
/// content digest. No row is updated, so the kept value is a query and not a column.
fn first_observed(db: &Connection, story: &str) -> Result<Option<String>, StoreError> {
    Ok(db.query_row(
        "SELECT MIN(observed_at) FROM items WHERE story_id = ?1",
        params![story],
        |row| row.get(0),
    )?)
}

fn wins(kept: Option<&String>, observed_at: &str) -> bool {
    match kept {
        Some(kept) => observed_at < kept.as_str(),
        None => true,
    }
}

/// `valid_disputed` and `earliest_valid_at` for a row about to be inserted, against the twins the
/// store already holds under its `story_id` IN THE SAME COLUMN, so `earliest_valid_at` has the
/// arriving row's precision. Set on the ARRIVING row, which leaves the earlier twin byte-identical.
fn dispute(
    db: &Connection,
    story: &str,
    published: &Publication,
) -> Result<(bool, Option<String>), StoreError> {
    let (column, valid_at) = match (&published.instant, &published.minute) {
        (Some(instant), _) => ("valid_at", instant),
        (None, Some(minute)) => ("valid_minute", minute),
        (None, None) => return Ok((false, None)),
    };
    let (low, high): (Option<String>, Option<String>) = db.query_row(
        &format!(
            "SELECT MIN({column}), MAX({column}) FROM items
             WHERE story_id = ?1 AND {column} IS NOT NULL"
        ),
        params![story],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let disputed = [low.as_deref(), high.as_deref()]
        .into_iter()
        .flatten()
        .any(|stored| stored != valid_at.as_str());
    let earliest = disputed.then(|| match low {
        Some(low) if low.as_str() < valid_at.as_str() => low,
        _ => valid_at.clone(),
    });
    Ok((disputed, earliest))
}

/// The newest publication value visible at `at` (RFC 3339 UTC, microseconds), for the ledger's
/// publication clock. A minute counts from the start of the NEXT minute, as `pit`'s minute arm
/// counts it, and is reported as the stored minute, never as an instant inside it.
pub fn newest_visible_publication(db: &Connection, at: &str) -> Result<Option<String>, StoreError> {
    Ok(db.query_row(
        "SELECT MAX(value) FROM (
             SELECT valid_at AS value FROM items WHERE valid_at <= ?1 AND observed_at <= ?1
             UNION ALL
             SELECT valid_minute FROM items
              WHERE strftime('%Y-%m-%dT%H:%M:%S.000000Z', valid_minute, '+1 minute') <= ?1
                AND observed_at <= ?1)",
        [at],
        |row| row.get(0),
    )?)
}

fn outcome_name(kind: OutcomeKind) -> &'static str {
    match kind {
        OutcomeKind::Ok => OUTCOME_OK,
        OutcomeKind::Empty => "empty",
        OutcomeKind::Failed => "failed",
        OutcomeKind::Interrupted => "interrupted",
        OutcomeKind::NotSent => "not_sent",
    }
}

/// One event onto the attempt's row. `Opened` is already committed when this runs.
fn apply(db: &Connection, event: &AttemptEvent) -> Result<(), StoreError> {
    match event {
        AttemptEvent::Opened { .. } => Ok(()),
        AttemptEvent::Answered {
            attempt_id,
            requested_at,
            received_at,
            transport_status,
            clock_nonmonotonic,
        } => {
            db.execute(
                "UPDATE attempts SET requested_at = ?2, received_at = ?3, transport_status = ?4,
                     clock_nonmonotonic = ?5
                 WHERE attempt_id = ?1",
                params![
                    attempt_id.hex(),
                    stamp(requested_at.inner()),
                    stamp(received_at.inner()),
                    transport_status,
                    clock_nonmonotonic
                ],
            )?;
            Ok(())
        }
        AttemptEvent::Finalised {
            attempt_id,
            outcome,
            cost,
            closed_at,
        } => {
            let counts = outcome.counts();
            let baseline = outcome.baseline();
            db.execute(
                "UPDATE attempts SET outcome = ?2, vendor_rows = ?3,
                     baseline_count = ?4, baseline_window = ?5, baseline_construction = ?6,
                     baseline_ratio = ?7, slots = ?8, closed_at = ?9, verdict = ?10,
                     listing_unusable = ?11, robots_disallowed = ?12
                 WHERE attempt_id = ?1",
                params![
                    attempt_id.hex(),
                    outcome_name(outcome.kind()),
                    counts.map(|counts| counts.vendor_rows),
                    baseline.map(|baseline| baseline.count),
                    baseline.map(|baseline| baseline.window),
                    baseline.map(|baseline| baseline.construction),
                    baseline.and_then(|baseline| baseline.ratio),
                    cost.map(|Cost::Slots(slots)| slots),
                    stamp(closed_at.inner()),
                    outcome.verdict().map(Verdict::name),
                    counts.map(|counts| counts.listing_unusable),
                    counts.map(|counts| counts.robots_disallowed)
                ],
            )?;
            Ok(())
        }
        AttemptEvent::Abandoned {
            attempt_id,
            noticed_at,
            by_run,
        } => {
            db.execute(
                "UPDATE attempts SET noticed_at = ?2, noticed_by = ?3 WHERE attempt_id = ?1",
                params![attempt_id.hex(), stamp(noticed_at.inner()), by_run.as_str()],
            )?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt as _;

    use canon::digest::{doc_id, item_id, story_id, ItemFields};
    use canon::{FileDigest, Stamp};
    use chrono::{DateTime, TimeDelta, Utc};
    use news_provider::{
        abandon, AttemptEvent, AttemptSlot, Baseline, Counts, Outcome, Provenance, RawResponse,
        Relisted, Request, RequestPhase, SourceId, TargetWindow, TransportError, ValidSource,
        Verdict,
    };
    use pit::datedness::{Minute, Published};
    use pit::ValidTime;
    use rusqlite::Connection;
    use tempfile::TempDir;

    use super::{
        first_observed, fs, newest_visible_publication, params, stamp, user_version, BTreeMap,
        BlobDigest, Committer, ItemRow, LedgerError, MigrationStep, ObservationTime, Payload,
        PayloadRow, RobotsAnswer, RobotsLedger, RunId, Sink, StoreError, WalkRecord, COMMIT_LOG,
        MIGRATIONS, SCHEMA_V0, SCHEMA_VERSION, UNDESCRIBED,
    };

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const RUN: &str = "2026-11-13T07:00:00Z";
    const SWEEPING_RUN: &str = "2026-11-13T08:00:00Z";
    const SOURCE: &str = "edgar_press";
    const OTHER_SOURCE: &str = "polygon";
    const WINDOW: &str = "2026-11-10";
    const URL: &str = "https://example.test/filing";
    const TITLE: &str = "A filing";
    const CORRECTED_TITLE: &str = "A filing, corrected";
    const STORY: &str = "0000320193-26-000071";
    const PAYLOAD: &[u8] = b"{\"filings\": 1}";
    /// The roster bytes every test attempt names. One value, because these tests are about the
    /// store and `universe_version` only has to be present and stable.
    const ROSTER: &[u8] = b"{\"320193\": \"AAPL\"}";
    const HOSTS: &[u8] = b"host,status\nrss.globenewswire.com,admitted\n";
    /// The acceptance field as an EDGAR filing header spells it, and the field's own name.
    const VALID_RAW: &str = "19700101000140";
    const VALID_FIELD: &str = "ACCEPTANCE-DATETIME";
    const UNKNOWN_HIGHER_VERSION: i32 = SCHEMA_VERSION + 1;
    const CORRECTED_PAYLOAD: &[u8] = b"{\"filings\": 2}";
    const STATUS_OK: u16 = 200;
    /// Distinct values, so a swap of the two columns is visible. 59 is the day the collapse
    /// outcome exists for (`news_provider::ledger`'s `TRAILING_MEDIAN` comment).
    const VENDOR_ROWS: u32 = 59;
    /// A permanent failure brought nothing back, so the two verdicts carry different counts and a
    /// swap of their outcome labels is visible in what the baseline reader returns.
    const FAILED_VENDOR_ROWS: u32 = 0;
    const TRAILING_OK: [u32; 3] = [181, 45, 11];
    const ITEM_COUNTS: [usize; 4] = [0, 1, 2, 17];

    const SECOND: i64 = 1_000_000;
    /// Three different vendor row counts, in the order the three attempts close.
    const FIRST_COUNT: u32 = 7;
    const SECOND_COUNT: u32 = 11;
    const THIRD_COUNT: u32 = 23;
    const VALID_AT: i64 = 100 * SECOND;
    const RE_STAMPED_AT: i64 = 160 * SECOND;
    const OBSERVED_AT: i64 = 200 * SECOND;
    const OBSERVED_EARLIER: i64 = 150 * SECOND;
    const OBSERVED_LATER: i64 = 300 * SECOND;
    const OBSERVED_LAST: i64 = 400 * SECOND;
    const OBSERVED_BEFORE_PUBLICATION: i64 = 50 * SECOND;
    /// Not a whole second, so coarsening the stored stamp is visible.
    const VALID_AT_PAST_THE_SECOND: i64 = VALID_AT + 123_456;
    /// A date with no hour, which is what a filing carrying no acceptance instant publishes at.
    const A_PUBLICATION_DAY: &str = "2026-11-10";
    /// 00:02, 00:03 and 00:01 UTC on 1970-01-01, whole minutes on the same clock as `VALID_AT`.
    const A_PUBLICATION_MINUTE: i64 = 120 * SECOND;
    const A_LATER_PUBLICATION_MINUTE: i64 = 180 * SECOND;
    const AN_EARLIER_PUBLICATION_MINUTE: i64 = 60 * SECOND;
    /// Inside `A_PUBLICATION_MINUTE`, its last microsecond, and the instant it closes.
    const INSIDE_THAT_MINUTE: &str = "1970-01-01T00:02:30.000000Z";
    const ONE_MICROSECOND_BEFORE_THAT_MINUTE_CLOSES: &str = "1970-01-01T00:02:59.999999Z";
    const THAT_MINUTE_CLOSES: &str = "1970-01-01T00:03:00.000000Z";
    const INSERTED_BY_HAND: &str = "INSERT INTO items (item_id, story_id, attempt_id, valid_at,
         valid_minute, observed_at, valid_disputed, raw_blob, committed_at, valid_source)
         SELECT 'by hand', 'by hand', attempt_id, ?1, ?2, ?3, 0, raw_blob, ?3, ?4 FROM items";
    const NEW_YORK: &str = "America/New_York";

    const DOC_IMPORT: &str = "use newsvault::store::{Committer, ItemRow};";
    const COMPILE_FAIL: &str = "compile_fail";
    const NO_RUN: &str = "no_run";
    const RECORD_WITHOUT_AN_ATTEMPT: &str = "committer.record(rows, at)";
    const RECORD_WITH_AN_ATTEMPT: &str = "committer.record(closed, None, &rows, at)";
    const ILLEGAL_BLOCK: usize = 0;
    const CONTROL_BLOCK: usize = 1;

    /// The header's fenced blocks, in order. The fence is assembled rather than written out, so
    /// this function's own text does not split the file it reads.
    fn doc_blocks() -> Vec<String> {
        let fence = format!("//! {}", "```");
        include_str!("store.rs")
            .split(&fence)
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    }

    fn block(index: usize) -> String {
        doc_blocks().get(index).cloned().unwrap_or_default()
    }

    fn annotation(block: &str) -> &str {
        block.lines().next().unwrap_or_default()
    }

    fn at(seconds: i64) -> ObservationTime {
        ObservationTime::new(DateTime::UNIX_EPOCH + TimeDelta::seconds(seconds))
    }

    fn instant(micros: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::microseconds(micros)
    }

    fn stamped(micros: i64) -> String {
        stamp(instant(micros))
    }

    fn request_from(source: &str) -> Request {
        Request {
            source: SourceId::new(source),
            target_window: TargetWindow::new(WINDOW),
            phase: RequestPhase::Index,
            provenance: Provenance::LiveIngest,
            url: URL.to_owned(),
            headers: Vec::new(),
            params: Vec::new(),
            universe_version: FileDigest::of(ROSTER),
            listed_date: None,
            names_ticker: false,
            hosts_version: None,
            extract_version: None,
        }
    }

    fn request() -> Request {
        request_from(SOURCE)
    }

    /// A slot of a request that names no story and no listing: `news_provider::open_slot`.
    fn opened(
        store: &mut Committer,
        request: &Request,
        run: &RunId,
        ordinal: u32,
        at: ObservationTime,
    ) -> Result<AttemptSlot, LedgerError> {
        news_provider::open_slot(store, request, None, None, run, ordinal, at)
    }

    /// One vendor row as a fixture states it. `source_item_id` fixes the story and `title` and
    /// `valid` fix the content, so a correction is a new `item_id` under one `story_id`.
    #[derive(Debug, Clone, Copy)]
    struct Spec<'a> {
        source: &'a str,
        source_item_id: &'a str,
        title: &'a str,
        valid: i64,
        observed: i64,
        payload: &'a [u8],
    }

    fn spec(source_item_id: &'static str) -> Spec<'static> {
        Spec {
            source: SOURCE,
            source_item_id,
            title: TITLE,
            valid: VALID_AT,
            observed: OBSERVED_AT,
            payload: PAYLOAD,
        }
    }

    fn row(store: &Committer, spec: &Spec) -> Result<ItemRow, Box<dyn std::error::Error>> {
        Ok(ItemRow {
            item_id: item_id(&ItemFields {
                source: spec.source,
                source_item_id: spec.source_item_id,
                url: URL,
                valid: Stamp::Instant(instant(spec.valid)),
                title: spec.title,
                body_ref: None,
            })
            .map_err(|failure| failure.to_string())?,
            story_id: story_id(spec.source, spec.source_item_id)
                .map_err(|failure| failure.to_string())?,
            doc_id: Some(doc_id(URL).map_err(|failure| failure.to_string())?),
            valid: Published::At(ValidTime::new(instant(spec.valid))),
            valid_raw: VALID_RAW.to_owned(),
            valid_field: VALID_FIELD.to_owned(),
            valid_source: ValidSource::VendorPublished,
            observed: ObservationTime::new(instant(spec.observed)),
            raw_blob: store.put_blob(spec.payload)?,
            body_blob: None,
        })
    }

    /// [`row`] restated as a minute: `item_id` digests the minute tag, and `valid` is a minute.
    fn minute_row(store: &Committer, spec: &Spec) -> Result<ItemRow, Box<dyn std::error::Error>> {
        let minute = Minute::new(instant(spec.valid)).map_err(|failure| failure.to_string())?;
        Ok(ItemRow {
            item_id: item_id(&ItemFields {
                source: spec.source,
                source_item_id: spec.source_item_id,
                url: URL,
                valid: Stamp::Minute(minute.start()),
                title: spec.title,
                body_ref: None,
            })
            .map_err(|failure| failure.to_string())?,
            valid: Published::AtMinute(minute),
            ..row(store, spec)?
        })
    }

    fn minute_spec() -> Spec<'static> {
        Spec {
            valid: A_PUBLICATION_MINUTE,
            ..spec(STORY)
        }
    }

    fn story_hex(source: &str, source_item_id: &str) -> String {
        match story_id(source, source_item_id) {
            Ok(digest) => digest.hex().to_owned(),
            Err(_) => String::new(),
        }
    }

    /// A, corrected to B, reverted to A: three attempts over one story, each committing one row.
    /// The third act's `item_id` is the first act's, which is the whole counter-example.
    fn three_act_revert(
        store: &mut Committer,
    ) -> Result<Vec<super::CommitReceipt>, Box<dyn std::error::Error>> {
        let acts = [
            (TITLE, PAYLOAD, OBSERVED_AT),
            (CORRECTED_TITLE, CORRECTED_PAYLOAD, OBSERVED_LATER),
            (TITLE, PAYLOAD, OBSERVED_LAST),
        ];
        let mut receipts = Vec::new();
        for (act, (title, payload, observed)) in acts.iter().enumerate() {
            let ordinal = u32::try_from(act).unwrap_or_default();
            let closed = closed_attempt(store, ordinal, Verdict::Usable)?;
            let committed = row(
                store,
                &Spec {
                    title,
                    payload,
                    observed: *observed,
                    ..spec(STORY)
                },
            )?;
            receipts.push(store.record(closed, None, &[committed], at(5))?);
        }
        Ok(receipts)
    }

    /// One attempt committing the story, then a second committing the same story's row under a
    /// LATER publication value: the re-stamp 501 ids of the predecessor's archive carry.
    fn commit_a_re_stamp(store: &mut Committer) -> Result<(), Box<dyn std::error::Error>> {
        let first = closed_attempt(store, 0, Verdict::Usable)?;
        let original = row(store, &spec(STORY))?;
        store.record(first, None, &[original], at(5))?;
        let re_stamped = closed_attempt(store, 1, Verdict::Usable)?;
        let twin = row(
            store,
            &Spec {
                valid: RE_STAMPED_AT,
                observed: OBSERVED_LATER,
                ..spec(STORY)
            },
        )?;
        store.record(re_stamped, None, &[twin], at(6))?;
        Ok(())
    }

    /// A sink that is not the store. `close` takes `&mut dyn Sink` and nothing in the type system
    /// says `open`, `close` and `record` share one, which is the route review 2026-11-13 found.
    struct Elsewhere;

    impl Sink for Elsewhere {
        fn write(&mut self, _event: &AttemptEvent) -> Result<(), LedgerError> {
            Ok(())
        }
    }

    fn open(root: &TempDir) -> Result<Committer, StoreError> {
        Committer::open(root.path(), &RunId::new(RUN))
    }

    /// Opens one attempt, answers it and closes it under `verdict`. The permit is left untaken:
    /// no socket exists in this crate, so the cost is `Slots(0)`.
    fn closed_attempt(
        store: &mut Committer,
        ordinal: u32,
        verdict: Verdict,
    ) -> Result<news_provider::AttemptReceipt, Box<dyn std::error::Error>> {
        closed_attempt_from(store, SOURCE, ordinal, verdict)
    }

    fn closed_attempt_from(
        store: &mut Committer,
        source: &str,
        ordinal: u32,
        verdict: Verdict,
    ) -> Result<news_provider::AttemptReceipt, Box<dyn std::error::Error>> {
        let slot = opened(
            store,
            &request_from(source),
            &RunId::new(RUN),
            ordinal,
            at(1),
        )?;
        let answer = RawResponse::new(
            slot.attempt_id().clone(),
            STATUS_OK,
            PAYLOAD.to_vec(),
            at(2),
            at(3),
        );
        let vendor_rows = match verdict {
            Verdict::Usable | Verdict::Empty => VENDOR_ROWS,
            Verdict::PermanentFailure | Verdict::TransientFailure => FAILED_VENDOR_ROWS,
        };
        let outcome = Outcome::decide(
            &verdict,
            Counts {
                vendor_rows,
                listing_unusable: 0,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&TRAILING_OK),
        );
        Ok(slot.close(store, outcome, &Ok(answer), at(4))?)
    }

    /// Like [`closed_attempt`], with the vendor's row count chosen by the caller: three attempts
    /// carrying one constant make any ordering of them look identical.
    fn closed_attempt_counting(
        store: &mut Committer,
        ordinal: u32,
        vendor_rows: u32,
    ) -> Result<news_provider::AttemptReceipt, Box<dyn std::error::Error>> {
        let slot = opened(
            store,
            &request_from(SOURCE),
            &RunId::new(RUN),
            ordinal,
            at(1),
        )?;
        let answer = RawResponse::new(
            slot.attempt_id().clone(),
            STATUS_OK,
            PAYLOAD.to_vec(),
            at(2),
            at(3),
        );
        let outcome = Outcome::decide(
            &Verdict::Usable,
            Counts {
                vendor_rows,
                listing_unusable: 0,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&TRAILING_OK),
        );
        Ok(slot.close(store, outcome, &Ok(answer), at(4 + i64::from(ordinal)))?)
    }

    /// `count` rows, each its own story and all sharing one stored payload.
    fn rows(store: &Committer, count: usize) -> Result<Vec<ItemRow>, Box<dyn std::error::Error>> {
        let mut rows = Vec::new();
        for index in 0..count {
            let source_item_id = index.to_string();
            rows.push(row(
                store,
                &Spec {
                    source_item_id: &source_item_id,
                    ..spec(STORY)
                },
            )?);
        }
        Ok(rows)
    }

    fn count(store: &Committer, table: &str) -> Result<i64, StoreError> {
        Ok(store
            .db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })?)
    }

    fn finalised(store: &Committer) -> Result<i64, StoreError> {
        Ok(store.db.query_row(
            "SELECT COUNT(*) FROM attempts WHERE closed_at IS NOT NULL",
            [],
            |row| row.get(0),
        )?)
    }

    fn outcome_column(store: &Committer) -> Result<String, StoreError> {
        Ok(store
            .db
            .query_row("SELECT outcome FROM attempts", [], |row| row.get(0))?)
    }

    fn items_new_of(store: &Committer, attempt: &str) -> Result<Option<i64>, StoreError> {
        Ok(store.db.query_row(
            "SELECT items_new FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )?)
    }

    fn disputes(store: &Committer) -> Result<Vec<(i64, Option<String>)>, StoreError> {
        let mut statement = store
            .db
            .prepare("SELECT valid_disputed, earliest_valid_at FROM items ORDER BY seq")?;
        let marked = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(marked)
    }

    /// Every column of one row as one string, so "byte-identical" is an equality and not a list
    /// of the columns somebody remembered to check.
    fn row_text(store: &Committer, seq: i64) -> Result<String, StoreError> {
        Ok(store.db.query_row(
            "SELECT seq || '|' || item_id || '|' || story_id || '|' || IFNULL(doc_id, '')
                 || '|' || attempt_id || '|' || IFNULL(valid_at, '')
                 || '|' || IFNULL(valid_day, '') || '|' || IFNULL(valid_tz, '')
                 || '|' || IFNULL(valid_minute, '')
                 || '|' || IFNULL(valid_refused, '') || '|' || observed_at
                 || '|' || valid_disputed || '|' || IFNULL(earliest_valid_at, '')
                 || '|' || raw_blob || '|' || IFNULL(body_blob, '') || '|' || committed_at
                 || '|' || IFNULL(valid_raw, '') || '|' || IFNULL(valid_field, '')
                 || '|' || IFNULL(valid_source, '')
             FROM items WHERE seq = ?1",
            params![seq],
            |row| row.get(0),
        )?)
    }

    #[test]
    fn there_is_no_way_to_add_an_item_without_a_closed_attempt() {
        let illegal = block(ILLEGAL_BLOCK);
        assert_eq!(annotation(&illegal), COMPILE_FAIL, "{illegal}");
        assert!(illegal.contains(DOC_IMPORT), "{illegal}");
        assert!(illegal.contains(RECORD_WITHOUT_AN_ATTEMPT), "{illegal}");
    }

    #[test]
    fn the_positive_control_for_that_block_records_an_item_through_a_closed_attempt() {
        let control = block(CONTROL_BLOCK);
        assert_eq!(annotation(&control), NO_RUN, "{control}");
        assert!(control.contains(DOC_IMPORT), "{control}");
        assert!(control.contains(RECORD_WITH_AN_ATTEMPT), "{control}");
    }

    /// The roster the run filtered by, on the row. Without it an unrecorded roster change is
    /// drift nothing can see, and the predecessor's own roster read returns an empty map on a read
    /// failure - a silent zero-item day (architecture.md section 2's `universe_version` row).
    #[test]
    fn the_opened_row_carries_the_roster_digest_the_request_was_built_from() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let request = request();
        let slot = opened(&mut store, &request, &RunId::new(RUN), 0, at(1))?;
        let stored: String = store.db.query_row(
            "SELECT universe_version FROM attempts WHERE attempt_id = ?1",
            params![slot.attempt_id().hex()],
            |row| row.get(0),
        )?;
        assert_eq!(stored, request.universe_version.hex());
        assert_eq!(stored, FileDigest::of(ROSTER).hex());
        Ok(())
    }

    #[test]
    fn the_opened_row_carries_the_hosts_version_the_request_was_built_from() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let request = Request {
            hosts_version: Some(FileDigest::of(HOSTS)),
            ..request()
        };
        let slot = opened(&mut store, &request, &RunId::new(RUN), 0, at(1))?;
        let stored: Option<String> = store.db.query_row(
            "SELECT hosts_version FROM attempts WHERE attempt_id = ?1",
            params![slot.attempt_id().hex()],
            |row| row.get(0),
        )?;
        assert_eq!(stored, Some(FileDigest::of(HOSTS).hex().to_owned()));
        Ok(())
    }

    /// Every column the user_version 0 `items` table holds, which the rebuild must carry unchanged.
    const V0_ITEM_COLUMNS: [&str; 15] = [
        "seq",
        "item_id",
        "story_id",
        "doc_id",
        "attempt_id",
        "valid_at",
        "valid_day",
        "valid_tz",
        "valid_refused",
        "observed_at",
        "valid_disputed",
        "earliest_valid_at",
        "raw_blob",
        "body_blob",
        "committed_at",
    ];
    const V0_ROWS: usize = 3;

    /// Each `items` row's v0 columns as one SQL-quoted text, so a NULL and an empty string differ.
    fn v0_items(db: &Connection) -> Result<Vec<String>, rusqlite::Error> {
        let quoted = V0_ITEM_COLUMNS.map(|column| format!("quote({column})"));
        let mut statement = db.prepare(&format!(
            "SELECT {} FROM items WHERE seq IN (7, 8, 9) ORDER BY seq",
            quoted.join(" || '|' || ")
        ))?;
        let rows = statement
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>();
        rows
    }

    fn item_indexes(db: &Connection) -> Result<Vec<String>, rusqlite::Error> {
        let mut statement = db.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'items'
               AND sql IS NOT NULL ORDER BY name",
        )?;
        let names = statement
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>();
        names
    }

    /// A v0 store holding one attempt and one item of each v0 precision (instant, day, refused),
    /// every nullable column set and no `seq` at 1, written with the frozen DDL and no migration.
    fn a_store_at_user_version_zero(temp: &TempDir) -> TestResult {
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(SCHEMA_V0)?;
        db.execute_batch(
            "INSERT INTO attempts (attempt_id, run_id, source, target_window, filter_params,
                 universe_version, opened_at)
             VALUES ('a v0 attempt', 'a v0 run', 'edgar_press', '2026-11-10', 'f', 'u',
                 '1970-01-01T00:00:01.000000Z');
             INSERT INTO blobs (digest, bytes, first_indexed_at)
             VALUES ('a v0 blob', 1, '1970-01-01T00:00:01.000000Z'),
                    ('a v0 body', 1, '1970-01-01T00:00:01.000000Z');
             INSERT INTO items (seq, item_id, story_id, doc_id, attempt_id, valid_at, valid_day,
                 valid_tz, valid_refused, observed_at, valid_disputed, earliest_valid_at,
                 raw_blob, body_blob, committed_at)
             VALUES
                 (7, 'a v0 instant', 'a v0 story', 'a v0 doc', 'a v0 attempt',
                  '1970-01-01T00:00:01.000000Z', NULL, NULL, NULL, '1970-01-01T00:00:02.000000Z',
                  1, '1970-01-01T00:00:00.500000Z', 'a v0 blob', 'a v0 body',
                  '1970-01-01T00:00:03.000000Z'),
                 (8, 'a v0 day', 'a v0 story', 'a v0 doc', 'a v0 attempt', NULL, '2026-11-10',
                  'America/New_York', NULL, '2026-11-11T05:00:00.000000Z', 1,
                  '1970-01-01T00:00:00.500000Z', 'a v0 blob', 'a v0 body',
                  '2026-11-11T05:00:01.000000Z'),
                 (9, 'a v0 refused', 'a v0 other story', 'a v0 doc', 'a v0 attempt', NULL, NULL,
                  NULL, '2026-11-12T00:00:00.000000Z', '2026-11-11T00:00:00.000000Z', 1,
                  '1970-01-01T00:00:00.500000Z', 'a v0 blob', 'a v0 body',
                  '2026-11-11T00:00:01.000000Z');",
        )?;
        Ok(())
    }

    /// §8 row M1. The v0 row keeps NULL in the evidence columns, the one state they may be NULL
    /// in, and a minute row lands in the column the rebuilt table added.
    #[test]
    fn a_store_at_the_previous_user_version_opens_migrates_and_takes_a_minute_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_zero(&temp)?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(closed, None, &[minute_row(&store, &minute_spec())?], at(5))?;
        let mut statement = store
            .db
            .prepare("SELECT valid_raw, valid_minute FROM items ORDER BY seq")?;
        let stored = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            (user_version(&store.db)?, stored),
            (
                SCHEMA_VERSION,
                [
                    vec![(None, None); V0_ROWS],
                    vec![(
                        Some(VALID_RAW.to_owned()),
                        Some(stamped(A_PUBLICATION_MINUTE))
                    )]
                ]
                .concat()
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half. Mutations 2026-11-15: `seq`, `doc_id`, `earliest_valid_at`
    /// and `body_blob` dropped from the copy, and both `CREATE INDEX` lines dropped, were green.
    #[test]
    fn a_migrated_v0_store_keeps_every_v0_column_of_every_row_and_both_indexes() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_zero(&temp)?;
        let v0 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = (v0_items(&v0)?, item_indexes(&v0)?);
        drop(v0);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        assert_eq!(before.0.len(), V0_ROWS);
        assert_eq!(
            before.1,
            vec!["items_by_doc".to_owned(), "items_by_story".to_owned()]
        );
        assert_eq!((v0_items(&store.db)?, item_indexes(&store.db)?), before);
        Ok(())
    }

    /// Foreign keys are off while the table is rebuilt (SQLite's procedure), so nothing but the
    /// closing `foreign_key_check` stops a v0 row whose attempt is absent from being carried on.
    #[test]
    fn a_v0_store_holding_an_item_with_no_attempt_is_refused_rather_than_migrated() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_zero(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute("DELETE FROM attempts", [])?;
        drop(db);
        let refused = open(&temp);
        assert!(
            matches!(
                &refused,
                Err(StoreError::MigrationFoundADanglingReference { table, rowid: 7 })
                    if table == "items"
            ),
            "{refused:?}"
        );
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        assert_eq!(user_version(&db)?, 0);
        Ok(())
    }

    /// Section 5.1's code, `retryable` and `details` of each refusal at the open, taken from the
    /// refusal its own producer returns; a failure inside a run carries no code (`{}` details).
    #[test]
    fn each_refusal_at_the_open_names_its_code_and_its_facts() -> TestResult {
        let (failed, dangling, held) = (TempDir::new()?, TempDir::new()?, TempDir::new()?);
        a_store_at_user_version_zero(&failed)?;
        Connection::open(failed.path().join(COMMIT_LOG))?
            .execute_batch("CREATE TABLE items_v1 (x)")?;
        a_store_at_user_version_zero(&dangling)?;
        Connection::open(dangling.path().join(COMMIT_LOG))?.execute("DELETE FROM attempts", [])?;
        let holder = open(&held)?;
        let facts = |refused: Result<Committer, StoreError>| {
            refused
                .err()
                .map(|why| (why.refusal_code(), why.retryable(), why.refusal_details()))
        };
        let in_a_run = StoreError::BlobAbsent {
            digest: FileDigest::of(PAYLOAD).hex().to_owned(),
        };
        let lock = held.path().join("LOCK").display().to_string();
        assert_eq!(
            [
                facts(open(&failed)),
                facts(open(&dangling)),
                facts(open(&held)),
                facts(Err(in_a_run)),
            ],
            [
                Some((
                    Some("input_schema_mismatch"),
                    false,
                    serde_json::json!({"user_version": 0, "step": "at the step to user_version 1",
                                       "cause": "table items_v1 already exists"}),
                )),
                Some((
                    Some("input_schema_mismatch"),
                    false,
                    serde_json::json!({"table": "items", "rowid": 7}),
                )),
                Some((Some("lease_held"), true, serde_json::json!({"lock": lock}))),
                Some((None, false, serde_json::json!({}))),
            ]
        );
        drop(holder);
        Ok(())
    }

    /// `attempts` as every binary before 067a0bd (2026-11-13) wrote it: `SCHEMA_V0` less `matched`.
    const ATTEMPTS_BEFORE_MATCHED: &str = "
        CREATE TABLE attempts (
            attempt_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, source TEXT NOT NULL,
            target_window TEXT NOT NULL, filter_params TEXT NOT NULL,
            universe_version TEXT NOT NULL, opened_at TEXT NOT NULL, requested_at TEXT,
            received_at TEXT, transport_status INTEGER, clock_nonmonotonic INTEGER,
            outcome TEXT, vendor_rows INTEGER, items_new INTEGER, baseline_count INTEGER,
            baseline_window INTEGER, baseline_construction TEXT, baseline_ratio REAL,
            slots INTEGER, closed_at TEXT, noticed_at TEXT, noticed_by TEXT
        );";

    /// §8 row M1, a v0 store an older binary wrote. Before this check it migrated to 1 with no
    /// `matched` and `ledger` then failed on `no such column: a.matched` (review 2026-11-15).
    #[test]
    fn a_v0_store_whose_attempts_predate_matched_is_refused_and_left_at_user_version_zero(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(ATTEMPTS_BEFORE_MATCHED)?;
        db.execute_batch(SCHEMA_V0)?;
        drop(db);
        let refused = open(&temp);
        assert!(
            matches!(
                &refused,
                Err(StoreError::ShapeDiffers { found: 0, columns }) if columns == &["attempts.matched"]
            ),
            "{refused:?}"
        );
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        assert_eq!(user_version(&db)?, 0);
        Ok(())
    }

    /// §8 row M1: every part of a column's shape is compared, not its name alone. Each fixture is
    /// `SCHEMA_V0` with one column's type, NOT NULL, default or primary key changed.
    #[test]
    fn a_v0_store_whose_column_differs_in_type_not_null_default_or_key_is_refused() -> TestResult {
        let fixtures = [
            (
                "slots                 INTEGER,",
                "slots TEXT,",
                "attempts.slots",
            ),
            (
                "run_id                TEXT NOT NULL,",
                "run_id TEXT,",
                "attempts.run_id",
            ),
            (
                "outcome               TEXT,",
                "outcome TEXT DEFAULT 'x',",
                "attempts.outcome",
            ),
            (
                "attempt_id            TEXT PRIMARY KEY,",
                "attempt_id TEXT UNIQUE,",
                "attempts.attempt_id",
            ),
        ];
        let mut named = Vec::new();
        for (declared, written, _) in fixtures {
            assert_eq!(SCHEMA_V0.matches(declared).count(), 1, "{declared}");
            let temp = TempDir::new()?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(&SCHEMA_V0.replacen(declared, written, 1))?;
            drop(db);
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 0, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures.map(|(_, _, column)| (vec![column.to_owned()], 0))
        );
        Ok(())
    }

    /// A step that fails names the versions and SQLite's message, never the 2 KB batch rusqlite
    /// puts in its error (review 2026-11-15, `items_v1` left in place).
    #[test]
    fn a_failed_migration_step_is_named_without_its_sql_and_leaves_user_version_zero() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_zero(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("CREATE TABLE items_v1 (x)")?;
        drop(db);
        let refused = open(&temp);
        assert!(
            matches!(
                &refused,
                Err(StoreError::MigrationFailed {
                    from: 0,
                    step: MigrationStep::ToUserVersion(1),
                    cause,
                }) if cause == "table items_v1 already exists"
            ),
            "{refused:?}"
        );
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        assert_eq!(user_version(&db)?, 0);
        Ok(())
    }

    /// A failure inside `SCHEMA_V0` is not named as a step to user_version 0 (review 2026-11-15:
    /// "failed at the step to user_version 0", read as a no-op step).
    #[test]
    fn a_failure_creating_the_v0_tables_is_named_as_that_step() -> TestResult {
        let temp = TempDir::new()?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("CREATE TABLE t (x); CREATE INDEX published ON t(x);")?;
        drop(db);
        let said = open(&temp).err().map(|error| error.to_string());
        assert_eq!(
            said.as_deref(),
            Some(
                "migrating the commit log from user_version 0 failed creating the v0 tables the \
                 store lacks: there is already an index named published; the store is left at \
                 user_version 0"
            )
        );
        Ok(())
    }

    /// Every table a user_version 1 store holds, in the order the carried test reads them.
    const V1_TABLES: [&str; 5] = [
        "attempts",
        "blobs",
        "items",
        "seq_reservations",
        "published",
    ];
    const ROBOTS_HOST: &str = "rss.globenewswire.com";
    /// Every table a user_version 2 store holds: the v1 five plus `robots`.
    const V2_TABLES: [&str; 6] = [
        "attempts",
        "blobs",
        "items",
        "seq_reservations",
        "published",
        "robots",
    ];
    const EVERY_VERDICT: [Verdict; 4] = [
        Verdict::Usable,
        Verdict::Empty,
        Verdict::PermanentFailure,
        Verdict::TransientFailure,
    ];

    /// A v1 store written with the frozen DDL replayed to user_version 1 and no later step: one
    /// row in every table, every nullable column set, a minute item and a hosts version.
    fn a_store_at_user_version_one(temp: &TempDir) -> TestResult {
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(SCHEMA_V0)?;
        db.execute_batch(MIGRATIONS[0])?;
        db.pragma_update(None, "user_version", 1)?;
        db.execute_batch(
            "INSERT INTO attempts VALUES ('a v1 attempt', 'a v1 run', 'open_web_wires',
                 '2026-11-14', 'f', 'u', '1970-01-01T00:00:01.000000Z',
                 '1970-01-01T00:00:02.000000Z', '1970-01-01T00:00:03.000000Z', 200, 0, 'ok', 3, 1,
                 3, 3, 1, 'trailing median', 1.5, 1, '1970-01-01T00:00:04.000000Z',
                 '1970-01-01T00:00:05.000000Z', 'a v1 sweep', 'a v1 hosts file');
             INSERT INTO blobs VALUES ('a v1 blob', 1, '1970-01-01T00:00:01.000000Z'),
                                      ('a v1 body', 2, '1970-01-01T00:00:01.000000Z');
             INSERT INTO items VALUES (11, 'a v1 minute', 'a v1 story', 'a v1 doc', 'a v1 attempt',
                 NULL, NULL, NULL, '2026-11-14T19:00:00.000000Z', NULL,
                 '2026-11-14T19:00:29.000000Z', 1, '2026-11-14T18:59:00.000000Z', 'a v1 blob',
                 'a v1 body', '2026-11-14T19:00:30.000000Z', 'Sat, 14 Nov 2026 19:00 GMT',
                 'pubDate', 'vendor_published');
             INSERT INTO seq_reservations VALUES (5, 'a v1 attempt', 11, 11,
                 '2026-11-14T19:00:30.000000Z');
             INSERT INTO published VALUES ('a v1 segment', 'a v1 run', '2026-11-14', 'items/x',
                 11, 11, 1, '2026-11-14T19:01:00.000000Z');",
        )?;
        Ok(())
    }

    /// Each row of each of `tables` as one SQL-quoted text over every column a store at
    /// `version` declares, in rowid order, so a column a later step adds is not compared.
    fn quoted_rows(
        db: &Connection,
        version: usize,
        tables: &[&str],
    ) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let declared = Connection::open_in_memory()?;
        declared.execute_batch(SCHEMA_V0)?;
        for step in MIGRATIONS.iter().take(version) {
            declared.execute_batch(step)?;
        }
        let mut rows = Vec::new();
        for &table in tables {
            let columns = super::columns_of(&declared, table)?;
            let quoted: Vec<String> = columns
                .keys()
                .map(|column| format!("quote({column})"))
                .collect();
            let mut statement = db.prepare(&format!(
                "SELECT '{table}|' || {} FROM {table} ORDER BY rowid",
                quoted.join(" || '|' || ")
            ))?;
            rows.extend(
                statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<String>, _>>()?,
            );
        }
        Ok(rows)
    }

    /// Opens one attempt for `ROBOTS_HOST` under source `robots` and closes it ok.
    fn closed_robots_attempt(
        store: &mut Committer,
    ) -> Result<news_provider::AttemptReceipt, Box<dyn std::error::Error>> {
        let request = Request {
            source: SourceId::new("robots"),
            target_window: TargetWindow::new(ROBOTS_HOST),
            ..request()
        };
        let slot = opened(store, &request, &RunId::new(RUN), 0, at(1))?;
        let answer = RawResponse::new(
            slot.attempt_id().clone(),
            STATUS_OK,
            PAYLOAD.to_vec(),
            at(2),
            at(3),
        );
        let outcome = Outcome::decide(
            &Verdict::Usable,
            Counts {
                vendor_rows: 0,
                listing_unusable: 0,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&[]),
        );
        Ok(slot.close(store, outcome, &Ok(answer), at(4))?)
    }

    /// The link row a robots answer of `body` files, as `newsvault robots refresh` builds it.
    fn robots_payload(body: &BlobDigest) -> news_provider::Payload {
        news_provider::Payload {
            raw_blob: body.hex().to_owned(),
            url: format!("https://{ROBOTS_HOST}/robots.txt"),
            phase: news_provider::RequestPhase::Index,
            listed_date: None,
            headers: news_provider::Headers::default(),
            truncated: false,
        }
    }

    /// Each robots row with the body it names, through `payloads` from user_version 6.
    fn robots_rows(store: &Committer) -> Result<Vec<(String, String, Option<String>)>, StoreError> {
        let mut statement = store.db.prepare(&format!(
            "SELECT r.host, r.answer, {} FROM robots r {}
              ORDER BY r.attempt_id",
            super::ROBOTS_BODY,
            super::ROBOTS_PAYLOAD
        ))?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// §8 row M1 from user_version 1: the step to 2 adds `robots`, and a robots answer lands in it.
    #[test]
    fn a_store_at_user_version_one_opens_migrates_to_two_and_takes_a_robots_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_one(&temp)?;
        let mut store = open(&temp)?;
        let closed = closed_robots_attempt(&mut store)?;
        let body = store.put_blob(PAYLOAD)?;
        store.record_robots(
            closed,
            ROBOTS_HOST,
            &RobotsAnswer::Present(body.clone()),
            &robots_payload(&body),
            at(5),
        )?;
        assert_eq!(
            (user_version(&store.db)?, robots_rows(&store)?),
            (
                SCHEMA_VERSION,
                vec![(
                    ROBOTS_HOST.to_owned(),
                    "present".to_owned(),
                    Some(body.hex().to_owned())
                )]
            )
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 1: a column of another type and a
    /// table the store lacks are each named, and the store stays at 1.
    #[test]
    fn a_v1_store_whose_columns_differ_is_refused_and_left_at_user_version_one() -> TestResult {
        let fixtures = [
            (
                "ALTER TABLE attempts DROP COLUMN hosts_version;
                 ALTER TABLE attempts ADD COLUMN hosts_version INTEGER;",
                vec!["attempts.hosts_version".to_owned()],
            ),
            (
                "DROP TABLE published;",
                [
                    "path",
                    "published_at",
                    "rows",
                    "run_id",
                    "segment_digest",
                    "seq_hi",
                    "seq_lo",
                    "valid_date",
                ]
                .map(|column| format!("published.{column}"))
                .to_vec(),
            ),
        ];
        let mut named = Vec::new();
        for (edit, _) in &fixtures {
            let temp = TempDir::new()?;
            a_store_at_user_version_one(&temp)?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(edit)?;
            drop(db);
            let read_only = match super::refuse_an_unreadable_version(temp.path()) {
                Err(StoreError::ShapeDiffers { found: 1, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 1, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, read_only, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures
                .into_iter()
                .map(|(_, columns)| (columns.clone(), columns, 1))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 1: every column of every row of every v1
    /// table, compared by `quote()` before and after.
    #[test]
    fn a_v1_store_keeps_every_v1_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_one(&temp)?;
        let v1 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v1, 1, &V1_TABLES)?;
        drop(v1);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        assert_eq!(before.len(), V1_TABLES.len() + 1);
        assert_eq!(quoted_rows(&store.db, 1, &V1_TABLES)?, before);
        Ok(())
    }

    /// A v2 store: the v1 fixture, `MIGRATIONS[1]` and no later step, plus one robots row.
    fn a_store_at_user_version_two(temp: &TempDir) -> TestResult {
        a_store_at_user_version_one(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[1])?;
        db.pragma_update(None, "user_version", 2)?;
        db.execute_batch(
            "INSERT INTO robots VALUES ('a v1 attempt', 'rss.globenewswire.com', 'present',
                 'a v1 blob');",
        )?;
        Ok(())
    }

    fn verdict_of(store: &Committer, attempt: &str) -> Result<Option<String>, StoreError> {
        Ok(store.db.query_row(
            "SELECT verdict FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )?)
    }

    const HELD: u32 = 2;

    /// §8 row M1 from user_version 2: the step to 3 adds `attempts.verdict`, `attempts.story_id`
    /// and `attempts.held`, and a verdict, a story and a held count land in them. Mutations
    /// 2026-11-15, `MIGRATIONS[2]` emptied and its `story_id` or `held` line alone removed: red.
    #[test]
    fn a_store_at_user_version_two_opens_migrates_to_three_and_takes_a_verdict() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_two(&temp)?;
        let mut store = open(&temp)?;
        a_document_closed(
            &mut store,
            (SOURCE, WINDOW),
            STORY,
            0,
            Verdict::PermanentFailure,
        )?;
        let attempt: String = store.db.query_row(
            "SELECT attempt_id FROM attempts WHERE story_id IS NOT NULL",
            [],
            |row| row.get(0),
        )?;
        store.record_held(&attempt, HELD)?;
        let held: Option<u32> = store.db.query_row(
            "SELECT held FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )?;
        assert_eq!(
            (
                user_version(&store.db)?,
                verdict_of(&store, &attempt)?,
                story_of_row(&store, &attempt)?,
                held
            ),
            (
                SCHEMA_VERSION,
                Some("permanent_failure".to_owned()),
                Some(story_hex(SOURCE, STORY)),
                Some(HELD)
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 2: every column of every row of every v2
    /// table, compared by `quote()`; the v2 attempt gains a NULL verdict, story and held and
    /// nothing else, because none is backfilled.
    #[test]
    fn a_v2_store_keeps_every_v2_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_two(&temp)?;
        let v2 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v2, 2, &V2_TABLES)?;
        drop(v2);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 2, &V2_TABLES)?;
        assert_eq!(before.len(), V2_TABLES.len() + 1);
        let held: Option<i64> = store.db.query_row(
            "SELECT held FROM attempts WHERE attempt_id = 'a v1 attempt'",
            [],
            |row| row.get(0),
        )?;
        let added = (
            verdict_of(&store, "a v1 attempt")?,
            story_of_row(&store, "a v1 attempt")?,
            held,
        );
        assert_eq!((after, added), (before, (None, None, None)));
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 2: a robots column of another type
    /// and a missing `robots` table are each named, and the store stays at 2.
    #[test]
    fn a_v2_store_whose_columns_differ_is_refused_and_left_at_user_version_two() -> TestResult {
        let fixtures = [
            (
                "ALTER TABLE robots DROP COLUMN host;
                 ALTER TABLE robots ADD COLUMN host INTEGER;",
                vec!["robots.host".to_owned()],
            ),
            (
                "DROP TABLE robots;",
                ["answer", "attempt_id", "blob", "host"]
                    .map(|column| format!("robots.{column}"))
                    .to_vec(),
            ),
        ];
        let mut named = Vec::new();
        for (edit, _) in &fixtures {
            let temp = TempDir::new()?;
            a_store_at_user_version_two(&temp)?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(edit)?;
            drop(db);
            let read_only = match super::refuse_an_unreadable_version(temp.path()) {
                Err(StoreError::ShapeDiffers { found: 2, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 2, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, read_only, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures
                .into_iter()
                .map(|(_, columns)| (columns.clone(), columns, 2))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// A v3 store: the v2 fixture, `MIGRATIONS[2]` and no later step, with the v1 attempt given a
    /// verdict, a story and a held count.
    fn a_store_at_user_version_three(temp: &TempDir) -> TestResult {
        a_store_at_user_version_two(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[2])?;
        db.pragma_update(None, "user_version", 3)?;
        db.execute_batch(
            "UPDATE attempts SET verdict = 'usable', story_id = 'a v3 story', held = 2
              WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    /// §8 row M1 from user_version 3: the step to 4 adds `attempts.listing_unusable`, and a
    /// document's count lands in it.
    #[test]
    fn a_store_at_user_version_three_opens_migrates_to_four_and_takes_a_listing_count() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_three(&temp)?;
        let mut store = open(&temp)?;
        let usable = (Verdict::Usable, Some(STATUS_OK));
        a_document_counted(&mut store, (SOURCE, WINDOW), (STORY, 0), usable, 1)?;
        let attempt: String = store.db.query_row(
            "SELECT attempt_id FROM attempts WHERE story_id = ?1",
            params![story_hex(SOURCE, STORY)],
            |row| row.get(0),
        )?;
        assert_eq!(
            (
                user_version(&store.db)?,
                listing_unusable_of(&store, &attempt)?
            ),
            (SCHEMA_VERSION, Some(1))
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 3: every column of every row of every v3
    /// table, compared by `quote()`; the v3 attempt gains a NULL `listing_unusable`, not backfilled.
    #[test]
    fn a_v3_store_keeps_every_v3_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_three(&temp)?;
        let v3 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v3, 3, &V2_TABLES)?;
        drop(v3);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 3, &V2_TABLES)?;
        assert_eq!(before.len(), V2_TABLES.len() + 1);
        assert_eq!(
            (after, listing_unusable_of(&store, "a v1 attempt")?),
            (before, None)
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 3: an attempts column of another
    /// type and a missing one are each named, and the store stays at 3.
    #[test]
    fn a_v3_store_whose_columns_differ_is_refused_and_left_at_user_version_three() -> TestResult {
        let fixtures = [
            (
                "ALTER TABLE attempts DROP COLUMN held;
                 ALTER TABLE attempts ADD COLUMN held TEXT;",
                vec!["attempts.held".to_owned()],
            ),
            (
                "ALTER TABLE attempts DROP COLUMN story_id;",
                vec!["attempts.story_id".to_owned()],
            ),
        ];
        let mut named = Vec::new();
        for (edit, _) in &fixtures {
            let temp = TempDir::new()?;
            a_store_at_user_version_three(&temp)?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(edit)?;
            drop(db);
            let read_only = match super::refuse_an_unreadable_version(temp.path()) {
                Err(StoreError::ShapeDiffers { found: 3, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 3, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, read_only, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures
                .into_iter()
                .map(|(_, columns)| (columns.clone(), columns, 3))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// A v4 store: the v3 fixture, `MIGRATIONS[3]` and no later step, with the v1 attempt given a
    /// listing count.
    fn a_store_at_user_version_four(temp: &TempDir) -> TestResult {
        a_store_at_user_version_three(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[3])?;
        db.pragma_update(None, "user_version", 4)?;
        db.execute_batch(
            "UPDATE attempts SET listing_unusable = 3 WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    fn extract_version_of(store: &Committer, attempt: &str) -> Result<Option<String>, StoreError> {
        Ok(store.db.query_row(
            "SELECT extract_version FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )?)
    }

    /// §8 row M1 from user_version 4: the step to 5 adds `attempts.extract_version`, and the
    /// version a request carries lands in it.
    #[test]
    fn a_store_at_user_version_four_opens_migrates_to_five_and_takes_an_extract_version(
    ) -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_four(&temp)?;
        let mut store = open(&temp)?;
        let version =
            canon::digest::extract_version("rules", &[]).map_err(|error| error.to_string())?;
        let request = Request {
            extract_version: Some(version.clone()),
            ..request()
        };
        let slot = opened(&mut store, &request, &RunId::new(RUN), 0, at(1))?;
        let attempt = slot.attempt_id().hex().to_owned();
        assert_eq!(
            (
                user_version(&store.db)?,
                extract_version_of(&store, &attempt)?
            ),
            (SCHEMA_VERSION, Some(version.hex().to_owned()))
        );
        // The shape check replays `MIGRATIONS[4]` against itself, so only this pins the declared
        // type. Mutation 2026-11-16, `BLOB` for `TEXT`: green until this line.
        assert_eq!(
            super::columns_of(&store.db, "attempts")?.get("extract_version"),
            Some(&("TEXT".to_owned(), false, None, 0))
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 4: every column of every row of every v4
    /// table, compared by `quote()`; the v4 attempt gains a NULL `extract_version`, not backfilled.
    #[test]
    fn a_v4_store_keeps_every_v4_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_four(&temp)?;
        let v4 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v4, 4, &V2_TABLES)?;
        drop(v4);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 4, &V2_TABLES)?;
        assert_eq!(before.len(), V2_TABLES.len() + 1);
        assert_eq!(
            (after, extract_version_of(&store, "a v1 attempt")?),
            (before, None)
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 4.
    #[test]
    fn a_v4_store_whose_columns_differ_is_refused_and_left_at_user_version_four() -> TestResult {
        let fixtures = [
            (
                "ALTER TABLE attempts DROP COLUMN listing_unusable;
                 ALTER TABLE attempts ADD COLUMN listing_unusable TEXT;",
                vec!["attempts.listing_unusable".to_owned()],
            ),
            (
                "ALTER TABLE attempts DROP COLUMN held;",
                vec!["attempts.held".to_owned()],
            ),
        ];
        let mut named = Vec::new();
        for (edit, _) in &fixtures {
            let temp = TempDir::new()?;
            a_store_at_user_version_four(&temp)?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(edit)?;
            drop(db);
            let read_only = match super::refuse_an_unreadable_version(temp.path()) {
                Err(StoreError::ShapeDiffers { found: 4, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 4, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, read_only, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures
                .into_iter()
                .map(|(_, columns)| (columns.clone(), columns, 4))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// A v5 store: the v4 fixture, `MIGRATIONS[4]` and no later step, with the v1 attempt given an
    /// extraction version.
    fn a_store_at_user_version_five(temp: &TempDir) -> TestResult {
        a_store_at_user_version_four(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[4])?;
        db.pragma_update(None, "user_version", 5)?;
        db.execute_batch(
            "UPDATE attempts SET extract_version = 'a v5 version'
              WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    /// A document's cut body, with two kept headers, as `collect` links it.
    fn a_payload(raw_blob: &BlobDigest) -> Payload {
        Payload {
            raw_blob: raw_blob.hex().to_owned(),
            url: "https://example.test/filing".to_owned(),
            phase: RequestPhase::Document,
            listed_date: Some("20261110".to_owned()),
            headers: news_provider::Headers::new(vec![
                ("content-type".to_owned(), "text/html".to_owned()),
                ("etag".to_owned(), "\"x\"".to_owned()),
            ]),
            truncated: true,
        }
    }

    /// §8 row M1 from user_version 5: the step to 6 adds `payloads`, and an answered attempt's
    /// link lands in it whole, headers as one JSON array.
    #[test]
    fn a_store_at_user_version_five_opens_migrates_to_six_and_takes_a_payload_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_five(&temp)?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::PermanentFailure)?;
        let attempt = closed.attempt_id().hex().to_owned();
        let raw = store.put_blob(PAYLOAD)?;
        store.record(closed, Some(&a_payload(&raw)), &[], at(5))?;
        assert_eq!(
            (user_version(&store.db)?, store.payload_of(&attempt)?),
            (
                SCHEMA_VERSION,
                Some(PayloadRow {
                    url: "https://example.test/filing".to_owned(),
                    phase: "document".to_owned(),
                    listed_date: Some("20261110".to_owned()),
                    raw_blob: raw.hex().to_owned(),
                    headers: "[[\"content-type\",\"text/html\"],[\"etag\",\"\\\"x\\\"\"]]"
                        .to_owned(),
                    truncated: true,
                })
            )
        );
        // The shape check replays `MIGRATIONS[5]` against itself, so only this pins the declared
        // shape (the same limit `MIGRATIONS[4]`'s test records).
        let text = |not_null: bool, pk: i64| ("TEXT".to_owned(), not_null, None, pk);
        assert_eq!(
            super::columns_of(&store.db, "payloads")?,
            BTreeMap::from([
                ("attempt_id".to_owned(), text(false, 1)),
                ("url".to_owned(), text(true, 0)),
                ("phase".to_owned(), text(true, 0)),
                ("listed_date".to_owned(), text(false, 0)),
                ("raw_blob".to_owned(), text(true, 0)),
                ("headers".to_owned(), text(true, 0)),
                (
                    "truncated".to_owned(),
                    ("INTEGER".to_owned(), true, None, 0)
                ),
            ])
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 5: every column of every row of every v5
    /// table, compared by `quote()`; the v5 attempt gains no `payloads` row, not backfilled.
    #[test]
    fn a_v5_store_keeps_every_v5_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_five(&temp)?;
        let v5 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v5, 5, &V2_TABLES)?;
        drop(v5);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 5, &V2_TABLES)?;
        assert_eq!(before.len(), V2_TABLES.len() + 1);
        assert_eq!(
            (
                after,
                store.payload_of("a v1 attempt")?,
                count(&store, "payloads")?
            ),
            (before, None, 0)
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 5.
    #[test]
    fn a_v5_store_whose_columns_differ_is_refused_and_left_at_user_version_five() -> TestResult {
        let fixtures = [
            (
                "ALTER TABLE attempts DROP COLUMN extract_version;
                 ALTER TABLE attempts ADD COLUMN extract_version BLOB;",
                vec!["attempts.extract_version".to_owned()],
            ),
            (
                "ALTER TABLE attempts DROP COLUMN listing_unusable;",
                vec!["attempts.listing_unusable".to_owned()],
            ),
        ];
        let mut named = Vec::new();
        for (edit, _) in &fixtures {
            let temp = TempDir::new()?;
            a_store_at_user_version_five(&temp)?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(edit)?;
            drop(db);
            let read_only = match super::refuse_an_unreadable_version(temp.path()) {
                Err(StoreError::ShapeDiffers { found: 5, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 5, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, read_only, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures
                .into_iter()
                .map(|(_, columns)| (columns.clone(), columns, 5))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// A v6 store: the v5 fixture, `MIGRATIONS[5]` and no later step, with the v1 attempt given a
    /// payload row.
    fn a_store_at_user_version_six(temp: &TempDir) -> TestResult {
        a_store_at_user_version_five(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[5])?;
        db.pragma_update(None, "user_version", 6)?;
        db.execute_batch(
            "INSERT INTO payloads VALUES ('a v1 attempt', 'https://example.test/v6', 'document',
                 'Sat, 14 Nov 2026 19:00 GMT', 'a v1 blob', '[]', 0);",
        )?;
        Ok(())
    }

    /// Every table a user_version 6 store holds: the v2 six plus `payloads`.
    const V6_TABLES: [&str; 7] = [
        "attempts",
        "blobs",
        "items",
        "seq_reservations",
        "published",
        "robots",
        "payloads",
    ];
    const LISTED_RAW: &str = "Thu, 01 Jan 1970 00:03 GMT";

    fn minute_at(micros: i64) -> Result<Published, Box<dyn std::error::Error>> {
        Ok(Published::AtMinute(
            Minute::new(instant(micros)).map_err(|failure| failure.to_string())?,
        ))
    }

    /// A held story as the driver hands it over, listed under `listed`.
    fn relisted(story: &str, listed: Published) -> Relisted {
        Relisted {
            story_id: story.to_owned(),
            listed,
            listed_raw: Some(LISTED_RAW.to_owned()),
        }
    }

    type RelistedRow = (String, String, String, String, String);

    fn relisted_rows(store: &Committer) -> Result<Vec<RelistedRow>, StoreError> {
        let mut statement = store.db.prepare(
            "SELECT attempt_id, story_id, listed_raw, listed_minute, stored_minute FROM relisted
              ORDER BY rowid",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// A store holding one minute-dated item for `STORY`, and a closed index attempt after it.
    /// Returns the item's seq and the index attempt's id.
    fn a_kept_minute_and_an_index(
        store: &mut Committer,
    ) -> Result<(i64, String), Box<dyn std::error::Error>> {
        let first = closed_attempt(store, 0, Verdict::Usable)?;
        let kept = minute_row(store, &minute_spec())?;
        let seq = store
            .record(first, None, &[kept], at(5))?
            .seq_lo
            .ok_or("no seq")?;
        let index = closed_attempt(store, 1, Verdict::Usable)?;
        let attempt = index.attempt_id().hex().to_owned();
        store.record(index, None, &[], at(6))?;
        Ok((seq, attempt))
    }

    /// §8 row M1 from user_version 6: the step to 7 adds `relisted`, and a re-listed minute lands
    /// in it.
    #[test]
    fn a_store_at_user_version_six_opens_migrates_to_seven_and_takes_a_relisted_row() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_six(&temp)?;
        let mut store = open(&temp)?;
        let (_, attempt) = a_kept_minute_and_an_index(&mut store)?;
        let story = story_hex(SOURCE, STORY);
        store.record_relisted(
            &attempt,
            &[relisted(&story, minute_at(A_LATER_PUBLICATION_MINUTE)?)],
        )?;
        assert_eq!(
            (user_version(&store.db)?, relisted_rows(&store)?.len()),
            (SCHEMA_VERSION, 1)
        );
        // The shape check replays `MIGRATIONS[6]` against itself, so only this pins the declared
        // shape (the same limit `MIGRATIONS[4]`'s test records).
        let text = |pk: i64| ("TEXT".to_owned(), true, None, pk);
        assert_eq!(
            super::columns_of(&store.db, "relisted")?,
            BTreeMap::from([
                ("attempt_id".to_owned(), text(1)),
                ("story_id".to_owned(), text(2)),
                ("listed_raw".to_owned(), text(0)),
                ("listed_minute".to_owned(), text(0)),
                ("stored_minute".to_owned(), text(0)),
            ])
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 6: every column of every row of every v6
    /// table, compared by `quote()`; no `relisted` row is backfilled.
    #[test]
    fn a_v6_store_keeps_every_v6_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_six(&temp)?;
        let v6 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v6, 6, &V6_TABLES)?;
        drop(v6);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 6, &V6_TABLES)?;
        assert_eq!(before.len(), V6_TABLES.len() + 1);
        assert_eq!((after, count(&store, "relisted")?), (before, 0));
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 6.
    #[test]
    fn a_v6_store_whose_columns_differ_is_refused_and_left_at_user_version_six() -> TestResult {
        let every_payloads_column = [
            "attempt_id",
            "headers",
            "listed_date",
            "phase",
            "raw_blob",
            "truncated",
            "url",
        ]
        .map(|column| format!("payloads.{column}"))
        .to_vec();
        let fixtures = [
            (
                "ALTER TABLE payloads DROP COLUMN headers;",
                vec!["payloads.headers".to_owned()],
            ),
            ("DROP TABLE payloads;", every_payloads_column),
        ];
        let mut named = Vec::new();
        for (edit, _) in &fixtures {
            let temp = TempDir::new()?;
            a_store_at_user_version_six(&temp)?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(edit)?;
            drop(db);
            let read_only = match super::refuse_an_unreadable_version(temp.path()) {
                Err(StoreError::ShapeDiffers { found: 6, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 6, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, read_only, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures
                .into_iter()
                .map(|(_, columns)| (columns.clone(), columns, 6))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// A v7 store: the v6 fixture, `MIGRATIONS[6]` and no later step, with one `relisted` row on
    /// the v1 attempt.
    fn a_store_at_user_version_seven(temp: &TempDir) -> TestResult {
        a_store_at_user_version_six(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[6])?;
        db.pragma_update(None, "user_version", 7)?;
        db.execute_batch(
            "INSERT INTO relisted VALUES ('a v1 attempt', 'a v7 story', 'raw',
                 '2026-11-14T19:05:00.000000Z', '2026-11-14T19:00:00.000000Z');",
        )?;
        Ok(())
    }

    /// Every table a user_version 7 store holds: the v6 seven plus `relisted`.
    const V7_TABLES: [&str; 8] = [
        "attempts",
        "blobs",
        "items",
        "seq_reservations",
        "published",
        "robots",
        "payloads",
        "relisted",
    ];

    /// §8 row M1 from user_version 7: the step to 8 adds `attempts.relisted_compared`, and a
    /// comparison count lands in it.
    #[test]
    fn a_store_at_user_version_seven_opens_migrates_to_eight_and_takes_a_compared_count(
    ) -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_seven(&temp)?;
        let mut store = open(&temp)?;
        let (_, attempt) = a_kept_minute_and_an_index(&mut store)?;
        let story = story_hex(SOURCE, STORY);
        store.record_relisted(
            &attempt,
            &[relisted(&story, minute_at(A_PUBLICATION_MINUTE)?)],
        )?;
        assert_eq!(
            (user_version(&store.db)?, compared_on(&store, &attempt)?),
            (SCHEMA_VERSION, Some(1))
        );
        // The shape check replays `MIGRATIONS[7]` against itself, so only this pins the declared
        // shape (the same limit `MIGRATIONS[4]`'s test records).
        assert_eq!(
            super::columns_of(&store.db, "attempts")?.get("relisted_compared"),
            Some(&("INTEGER".to_owned(), false, None, 0))
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 7: every column of every row of every v7
    /// table, compared by `quote()`; the v7 attempt gains a NULL `relisted_compared`.
    #[test]
    fn a_v7_store_keeps_every_v7_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_seven(&temp)?;
        let v7 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v7, 7, &V7_TABLES)?;
        drop(v7);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 7, &V7_TABLES)?;
        assert_eq!(before.len(), V7_TABLES.len() + 1);
        assert_eq!(
            (after, compared_on(&store, "a v1 attempt")?),
            (before, None)
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 7.
    #[test]
    fn a_v7_store_whose_columns_differ_is_refused_and_left_at_user_version_seven() -> TestResult {
        let every_relisted_column = [
            "attempt_id",
            "listed_minute",
            "listed_raw",
            "stored_minute",
            "story_id",
        ]
        .map(|column| format!("relisted.{column}"))
        .to_vec();
        let fixtures = [
            (
                "ALTER TABLE relisted DROP COLUMN listed_raw;",
                vec!["relisted.listed_raw".to_owned()],
            ),
            ("DROP TABLE relisted;", every_relisted_column),
        ];
        let mut named = Vec::new();
        for (edit, _) in &fixtures {
            let temp = TempDir::new()?;
            a_store_at_user_version_seven(&temp)?;
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            db.execute_batch(edit)?;
            drop(db);
            let read_only = match super::refuse_an_unreadable_version(temp.path()) {
                Err(StoreError::ShapeDiffers { found: 7, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let refused = match open(&temp) {
                Err(StoreError::ShapeDiffers { found: 7, columns }) => columns,
                other => vec![format!("{other:?}")],
            };
            let db = Connection::open(temp.path().join(COMMIT_LOG))?;
            named.push((refused, read_only, user_version(&db)?));
        }
        assert_eq!(
            named,
            fixtures
                .into_iter()
                .map(|(_, columns)| (columns.clone(), columns, 7))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    /// A v8 store: the v7 fixture and `MIGRATIONS[7]`, with a compared count on the v1 attempt.
    fn a_store_at_user_version_eight(temp: &TempDir) -> TestResult {
        a_store_at_user_version_seven(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[7])?;
        db.pragma_update(None, "user_version", 8)?;
        db.execute_batch(
            "UPDATE attempts SET relisted_compared = 2 WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    fn disallowed_on(store: &Committer, attempt: &str) -> Result<Option<u32>, rusqlite::Error> {
        store.db.query_row(
            "SELECT robots_disallowed FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )
    }

    /// §8 row M1 from user_version 8: the step to 9 adds `attempts.robots_disallowed`, and a
    /// closed attempt's count lands in it.
    #[test]
    fn a_store_at_user_version_eight_opens_migrates_to_nine_and_takes_a_robots_count() -> TestResult
    {
        const DISALLOWED: u32 = 2;
        let temp = TempDir::new()?;
        a_store_at_user_version_eight(&temp)?;
        let mut store = open(&temp)?;
        let slot = opened(
            &mut store,
            &request_from(SOURCE),
            &RunId::new(RUN),
            0,
            at(1),
        )?;
        let attempt = slot.attempt_id().hex().to_owned();
        let answer = RawResponse::new(
            slot.attempt_id().clone(),
            STATUS_OK,
            PAYLOAD.to_vec(),
            at(2),
            at(3),
        );
        let outcome = Outcome::decide(
            &Verdict::Usable,
            Counts {
                vendor_rows: VENDOR_ROWS,
                listing_unusable: 0,
                robots_disallowed: DISALLOWED,
            },
            &Baseline::from_trailing_ok(&TRAILING_OK),
        );
        let closed = slot.close(&mut store, outcome, &Ok(answer), at(4))?;
        store.record(closed, None, &[], at(5))?;
        assert_eq!(
            (
                user_version(&store.db)?,
                disallowed_on(&store, &attempt)?,
                super::columns_of(&store.db, "attempts")?.get("robots_disallowed")
            ),
            (
                SCHEMA_VERSION,
                Some(DISALLOWED),
                Some(&("INTEGER".to_owned(), false, None, 0))
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 8: every column of every row of every v8
    /// table, compared by `quote()`; the v8 attempt gains a NULL `robots_disallowed`.
    #[test]
    fn a_v8_store_keeps_every_v8_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_eight(&temp)?;
        let v8 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v8, 8, &V7_TABLES)?;
        drop(v8);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 8, &V7_TABLES)?;
        assert_eq!(before.len(), V7_TABLES.len() + 1);
        assert_eq!(
            (after, disallowed_on(&store, "a v1 attempt")?),
            (before, None)
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 8.
    #[test]
    fn a_v8_store_whose_columns_differ_is_refused_and_left_at_user_version_eight() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_eight(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE attempts DROP COLUMN relisted_compared;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 8, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 8, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["attempts.relisted_compared".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 8)
        );
        Ok(())
    }

    /// A v9 store: the v8 fixture and `MIGRATIONS[8]`, with a robots count on the v1 attempt.
    fn a_store_at_user_version_nine(temp: &TempDir) -> TestResult {
        a_store_at_user_version_eight(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[8])?;
        db.pragma_update(None, "user_version", 9)?;
        db.execute_batch(
            "UPDATE attempts SET robots_disallowed = 1 WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    fn continuity_on(store: &Committer, attempt: &str) -> Result<Option<String>, rusqlite::Error> {
        store.db.query_row(
            "SELECT continuity FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )
    }

    /// §8 row M1 from user_version 9: the step to 10 adds `attempts.continuity`, which takes every
    /// `open_web_feed::Continuity` name and refuses any other text. Mutation 2026-11-17, the CHECK
    /// dropped: red.
    #[test]
    fn a_store_at_user_version_nine_opens_migrates_to_ten_and_takes_a_continuity() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_nine(&temp)?;
        let mut store = open(&temp)?;
        let mut taken = Vec::new();
        for continuity in open_web_feed::Continuity::ALL {
            store.record_continuity("a v1 attempt", continuity.name(), [0; 4])?;
            taken.push(continuity_on(&store, "a v1 attempt")?);
        }
        let refused = store
            .record_continuity("a v1 attempt", "gap", [0; 4])
            .is_err();
        assert_eq!(
            (user_version(&store.db)?, taken, refused),
            (
                SCHEMA_VERSION,
                open_web_feed::Continuity::ALL
                    .map(|continuity| Some(continuity.name().to_owned()))
                    .to_vec(),
                true
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 9: every column of every row of every v9
    /// table, compared by `quote()`; the v9 attempt gains a NULL `continuity`.
    #[test]
    fn a_v9_store_keeps_every_v9_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_nine(&temp)?;
        let v9 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v9, 9, &V7_TABLES)?;
        drop(v9);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 9, &V7_TABLES)?;
        assert_eq!(before.len(), V7_TABLES.len() + 1);
        assert_eq!(
            (after, continuity_on(&store, "a v1 attempt")?),
            (before, None)
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 9.
    #[test]
    fn a_v9_store_whose_columns_differ_is_refused_and_left_at_user_version_nine() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_nine(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE attempts DROP COLUMN robots_disallowed;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 9, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 9, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["attempts.robots_disallowed".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 9)
        );
        Ok(())
    }

    /// A v10 store: the v9 fixture and `MIGRATIONS[9]`, with a continuity on the v1 attempt.
    fn a_store_at_user_version_ten(temp: &TempDir) -> TestResult {
        a_store_at_user_version_nine(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[9])?;
        db.pragma_update(None, "user_version", 10)?;
        db.execute_batch(
            "UPDATE attempts SET continuity = 'complete' WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    const BOUNDARY_COLUMNS: [&str; 4] = [
        "boundary_same_generation",
        "boundary_older_generation",
        "boundary_newer_generation",
        "boundary_generation_unknown",
    ];

    fn boundaries_on(store: &Committer, attempt: &str) -> Result<Vec<Option<i64>>, StoreError> {
        BOUNDARY_COLUMNS
            .iter()
            .map(|column| {
                Ok(store.db.query_row(
                    &format!("SELECT {column} FROM attempts WHERE attempt_id = ?1"),
                    params![attempt],
                    |row| row.get(0),
                )?)
            })
            .collect()
    }

    /// §8 row M1 from user_version 10: the step to 11 adds one boundary count per
    /// `open_web_feed::Generation`, each landing in its own column, an `INTEGER`, and none negative.
    #[test]
    fn a_store_at_user_version_ten_opens_migrates_to_eleven_and_takes_boundary_counts() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_ten(&temp)?;
        let mut store = open(&temp)?;
        store.record_continuity("a v1 attempt", "boundary_no_shared_key", [1, 2, 3, 4])?;
        let taken = boundaries_on(&store, "a v1 attempt")?;
        let refused: Vec<bool> = BOUNDARY_COLUMNS
            .iter()
            .map(|column| {
                store
                    .db
                    .execute(
                        &format!(
                            "UPDATE attempts SET {column} = -1 WHERE attempt_id = 'a v1 attempt'"
                        ),
                        [],
                    )
                    .is_err()
            })
            .collect();
        let columns = super::columns_of(&store.db, "attempts")?;
        let shapes: Vec<Option<&super::ColumnShape>> = BOUNDARY_COLUMNS
            .iter()
            .map(|column| columns.get(*column))
            .collect();
        let integer = ("INTEGER".to_owned(), false, None, 0);
        assert_eq!(
            (user_version(&store.db)?, taken, refused, shapes),
            (
                SCHEMA_VERSION,
                vec![Some(1), Some(2), Some(3), Some(4)],
                vec![true; 4],
                vec![Some(&integer); 4]
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 10: every column of every row of every v10
    /// table, compared by `quote()`; the v10 attempt gains four NULL boundary counts.
    #[test]
    fn a_v10_store_keeps_every_v10_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_ten(&temp)?;
        let v10 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v10, 10, &V7_TABLES)?;
        drop(v10);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 10, &V7_TABLES)?;
        assert_eq!(before.len(), V7_TABLES.len() + 1);
        assert_eq!(
            (after, boundaries_on(&store, "a v1 attempt")?),
            (before, vec![None; 4])
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 10.
    #[test]
    fn a_v10_store_whose_columns_differ_is_refused_and_left_at_user_version_ten() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_ten(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE attempts DROP COLUMN continuity;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 10, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 10, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["attempts.continuity".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 10)
        );
        Ok(())
    }

    /// A v11 store: the v10 fixture and `MIGRATIONS[10]`, with boundary counts on the v1 attempt.
    fn a_store_at_user_version_eleven(temp: &TempDir) -> TestResult {
        a_store_at_user_version_ten(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[10])?;
        db.pragma_update(None, "user_version", 11)?;
        db.execute_batch(
            "UPDATE attempts SET boundary_same_generation = 1, boundary_older_generation = 2,
                    boundary_newer_generation = 3, boundary_generation_unknown = 4
              WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    const WALK_COLUMNS: [&str; 4] = [
        "walk_through",
        "walk_gone",
        "walk_other_language",
        "walk_unread",
    ];

    fn walk_on(store: &Committer, attempt: &str) -> Result<Vec<Option<i64>>, StoreError> {
        WALK_COLUMNS
            .iter()
            .map(|column| {
                Ok(store.db.query_row(
                    &format!("SELECT {column} FROM attempts WHERE attempt_id = ?1"),
                    params![attempt],
                    |row| row.get(0),
                )?)
            })
            .collect()
    }

    /// §8 row M1 from user_version 11: the step to 12 rebuilds `attempts`, whose `continuity`
    /// then takes `id_unread`, and adds the four walk columns, each an `INTEGER` none negative.
    #[test]
    fn a_store_at_user_version_eleven_opens_migrates_to_twelve_and_takes_a_walk() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_eleven(&temp)?;
        let mut store = open(&temp)?;
        store.record_walk(
            "a v1 attempt",
            WalkRecord {
                continuity: "id_unread",
                through: Some(3_404_422),
                gone: 1,
                other_language: 2,
                unread: 3,
            },
        )?;
        let taken = (
            continuity_on(&store, "a v1 attempt")?,
            walk_on(&store, "a v1 attempt")?,
        );
        let refused: Vec<bool> = WALK_COLUMNS
            .iter()
            .map(|column| {
                store
                    .db
                    .execute(
                        &format!(
                            "UPDATE attempts SET {column} = -1 WHERE attempt_id = 'a v1 attempt'"
                        ),
                        [],
                    )
                    .is_err()
            })
            .collect();
        let columns = super::columns_of(&store.db, "attempts")?;
        let shapes: Vec<Option<&super::ColumnShape>> = WALK_COLUMNS
            .iter()
            .map(|column| columns.get(*column))
            .collect();
        let integer = ("INTEGER".to_owned(), false, None, 0);
        assert_eq!(
            (user_version(&store.db)?, taken, refused, shapes),
            (
                SCHEMA_VERSION,
                (
                    Some("id_unread".to_owned()),
                    vec![Some(3_404_422), Some(1), Some(2), Some(3)]
                ),
                vec![true; 4],
                vec![Some(&integer); 4]
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 11 across the rebuild of `attempts`: every
    /// column of every row of every v11 table, compared by `quote()`; the four walk columns NULL.
    #[test]
    fn a_v11_store_keeps_every_v11_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_eleven(&temp)?;
        let v11 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v11, 11, &V7_TABLES)?;
        drop(v11);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 11, &V7_TABLES)?;
        assert_eq!(before.len(), V7_TABLES.len() + 1);
        assert_eq!(
            (after, walk_on(&store, "a v1 attempt")?),
            (before, vec![None; 4])
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 11.
    #[test]
    fn a_v11_store_whose_columns_differ_is_refused_and_left_at_user_version_eleven() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_eleven(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE attempts DROP COLUMN boundary_generation_unknown;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 11, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 11, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["attempts.boundary_generation_unknown".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 11)
        );
        Ok(())
    }

    /// A v12 store: the v11 fixture and `MIGRATIONS[11]`, with a walk on the v1 attempt.
    fn a_store_at_user_version_twelve(temp: &TempDir) -> TestResult {
        a_store_at_user_version_eleven(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[11])?;
        db.pragma_update(None, "user_version", 12)?;
        db.execute_batch(
            "UPDATE attempts SET continuity = 'id_unread', walk_through = 5, walk_gone = 6,
                    walk_other_language = 7, walk_unread = 8
              WHERE attempt_id = 'a v1 attempt';",
        )?;
        Ok(())
    }

    const V12_TABLES: [&str; 8] = V7_TABLES;
    const DEFER_REASONS: [&str; 3] = ["run_deadline", "host_held", "follow_up_cap"];

    fn deferred_rows(store: &Committer) -> Result<Vec<Vec<Option<String>>>, StoreError> {
        let mut statement = store.db.prepare(
            "SELECT run_id, source, target_window, host, url, phase, story_id, listed_date,
                    reason, deferred_at
               FROM deferred ORDER BY rowid",
        )?;
        let rows = statement
            .query_map([], |row| {
                (0..10)
                    .map(|nth| row.get::<_, Option<String>>(nth))
                    .collect::<Result<Vec<Option<String>>, _>>()
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// §8 row M1 from user_version 12: the step to 13 adds `deferred` (S7-D4); a row written by
    /// `record_deferred` keeps every field, the reason CHECK takes each of the three S7-D4 reasons
    /// and refuses any other text, and the phase CHECK refuses a phase `RequestPhase` cannot name.
    #[test]
    fn a_store_at_user_version_twelve_opens_migrates_to_thirteen_and_takes_a_deferred_row(
    ) -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_twelve(&temp)?;
        let mut store = open(&temp)?;
        store.record_deferred(&news_provider::Deferred {
            source: "open_web_wires".to_owned(),
            target_window: "2026-11-16".to_owned(),
            host: Some("www.newswire.ca".to_owned()),
            url: "https://www.newswire.ca/news-releases/a-805423040.html".to_owned(),
            phase: RequestPhase::Document,
            story_id: Some("a story".to_owned()),
            listed_date: Some("2026-11-16T02:22:00-05:00".to_owned()),
            reason: news_provider::DeferReason::FollowUpCap,
            at: at(9),
            listed_by: None,
            go_at: None,
        })?;
        let written = deferred_rows(&store)?;
        let insert = |reason: &str, phase: &str| {
            store
                .db
                .execute(
                    "INSERT INTO deferred (run_id, source, target_window, url, phase, reason,
                                           deferred_at)
                     VALUES ('r', 's', 'w', 'u', ?1, ?2, 't')",
                    params![phase, reason],
                )
                .is_ok()
        };
        let admitted: Vec<bool> = DEFER_REASONS
            .iter()
            .map(|reason| insert(reason, "document"))
            .collect();
        let refused = (
            insert("expired", "document"),
            insert("follow_up_cap", "page"),
        );
        let columns = super::columns_of(&store.db, "deferred")?;
        let shape = |kind: &str, not_null: bool| (kind.to_owned(), not_null, None, 0);
        let expected_shape: BTreeMap<String, super::ColumnShape> = [
            ("deferred_id", ("INTEGER".to_owned(), false, None, 1)),
            ("run_id", shape("TEXT", true)),
            ("source", shape("TEXT", true)),
            ("target_window", shape("TEXT", true)),
            ("host", shape("TEXT", false)),
            ("url", shape("TEXT", true)),
            ("phase", shape("TEXT", true)),
            ("story_id", shape("TEXT", false)),
            ("listed_date", shape("TEXT", false)),
            ("reason", shape("TEXT", true)),
            ("deferred_at", shape("TEXT", true)),
            ("listed_by", shape("TEXT", false)),
        ]
        .into_iter()
        .map(|(name, column)| (name.to_owned(), column))
        .collect();
        let row = |text: &str| Some(text.to_owned());
        assert_eq!(
            (user_version(&store.db)?, written, admitted, refused),
            (
                SCHEMA_VERSION,
                vec![vec![
                    row(RUN),
                    row("open_web_wires"),
                    row("2026-11-16"),
                    row("www.newswire.ca"),
                    row("https://www.newswire.ca/news-releases/a-805423040.html"),
                    row("document"),
                    row("a story"),
                    row("2026-11-16T02:22:00-05:00"),
                    row("follow_up_cap"),
                    Some(stamp(at(9).inner())),
                ]],
                vec![true; 3],
                (false, false)
            )
        );
        assert_eq!(columns, expected_shape);
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 12: every column of every row of every v12
    /// table, compared by `quote()`; `deferred` is new and empty.
    #[test]
    fn a_v12_store_keeps_every_v12_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_twelve(&temp)?;
        let v12 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v12, 12, &V12_TABLES)?;
        drop(v12);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 12, &V12_TABLES)?;
        assert_eq!(before.len(), V12_TABLES.len() + 1);
        assert_eq!((after, deferred_rows(&store)?.len()), (before, 0));
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 12.
    #[test]
    fn a_v12_store_whose_columns_differ_is_refused_and_left_at_user_version_twelve() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_twelve(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE attempts DROP COLUMN walk_unread;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 12, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 12, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["attempts.walk_unread".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 12)
        );
        Ok(())
    }

    const V13_DEFERRED_ROWS: &str = "
        INSERT INTO deferred VALUES ('a v13 run', 'open_web_wires', '2026-11-17',
            'rss.globenewswire.com',
            'https://rss.globenewswire.com/news-release/2026/11/17/3404416/0/en/x.html',
            'document', 'a v13 story', NULL, 'run_deadline', '2026-11-17T12:31:20.000000Z');
        INSERT INTO deferred VALUES ('a v13 run', 'open_web_wires', '2026-11-17',
            'rss.globenewswire.com', 'https://rss.globenewswire.com/rssfeed/', 'index', NULL, NULL,
            'host_held', '2026-11-17T12:31:30.000000Z');";

    /// A v13 store: the v12 fixture and `MIGRATIONS[12]`, with a document and an index row.
    fn a_store_at_user_version_thirteen(temp: &TempDir) -> TestResult {
        a_store_at_user_version_twelve(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[12])?;
        db.pragma_update(None, "user_version", 13)?;
        db.execute_batch(V13_DEFERRED_ROWS)?;
        Ok(())
    }

    const V13_TABLES: [&str; 9] = [
        "attempts",
        "blobs",
        "items",
        "seq_reservations",
        "published",
        "robots",
        "payloads",
        "relisted",
        "deferred",
    ];
    const CLOSINGS: [&str; 3] = ["answered", "held", "expired"];

    fn closed_rows(store: &Committer) -> Result<Vec<Vec<Option<String>>>, StoreError> {
        let mut statement = store.db.prepare(
            "SELECT CAST(deferred_id AS TEXT), run_id, closed_as, attempt_id, closed_at
               FROM deferred_closed ORDER BY deferred_id",
        )?;
        let rows = statement
            .query_map([], |row| {
                (0..5)
                    .map(|nth| row.get::<_, Option<String>>(nth))
                    .collect::<Result<Vec<Option<String>>, _>>()
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// §8 row M1 from 13: `deferred` keyed by its rowid, `deferred_closed` added (S7-D5). The
    /// reader names the open document row only; a second close keeps nothing of its call; the
    /// CHECKs tie `attempt_id` to `answered` and refuse any other name; it names a real attempt.
    #[test]
    fn a_store_at_user_version_thirteen_opens_migrates_to_fourteen_and_closes_a_deferred_row(
    ) -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_thirteen(&temp)?;
        let mut store = open(&temp)?;
        let open_rows: Vec<(i64, String)> = store
            .open_deferred(&SourceId::new("open_web_wires"))?
            .into_iter()
            .map(|row| (row.deferred_id, row.url))
            .collect();
        let answered = news_provider::Closing::Answered {
            attempt_id: "a v1 attempt".to_owned(),
        };
        store.close_deferred(&[1], &answered, at(9))?;
        let twice = store
            .close_deferred(&[2, 1], &news_provider::Closing::Expired, at(10))
            .is_err();
        let after_twice = closed_rows(&store)?;
        let reopened = store.open_deferred(&SourceId::new("open_web_wires"))?.len();
        let insert = |id: i64, closed_as: &str, attempt: Option<&str>| {
            store
                .db
                .execute(
                    "INSERT INTO deferred_closed VALUES (?1, 'r', ?2, ?3, 't')",
                    params![id, closed_as, attempt],
                )
                .is_ok()
        };
        let refused = (
            insert(2, "superseded", None),
            insert(2, "answered", None),
            insert(2, "held", Some("a v1 attempt")),
            insert(9, "held", None),
            insert(2, "answered", Some("no such attempt")),
        );
        let admitted = insert(2, CLOSINGS[2], None);
        let columns = super::columns_of(&store.db, "deferred_closed")?;
        let shape = |kind: &str, not_null: bool| (kind.to_owned(), not_null, None, 0);
        let expected_shape: BTreeMap<String, super::ColumnShape> = [
            ("deferred_id", ("INTEGER".to_owned(), false, None, 1)),
            ("run_id", shape("TEXT", true)),
            ("closed_as", shape("TEXT", true)),
            ("attempt_id", shape("TEXT", false)),
            ("closed_at", shape("TEXT", true)),
        ]
        .into_iter()
        .map(|(name, column)| (name.to_owned(), column))
        .collect();
        let row = |text: &str| Some(text.to_owned());
        assert_eq!(
            (user_version(&store.db)?, open_rows, twice, after_twice),
            (
                SCHEMA_VERSION,
                vec![(
                    1,
                    "https://rss.globenewswire.com/news-release/2026/11/17/3404416/0/en/x.html"
                        .to_owned()
                )],
                true,
                vec![vec![
                    row("1"),
                    row(RUN),
                    row(CLOSINGS[0]),
                    row("a v1 attempt"),
                    Some(stamp(at(9).inner())),
                ]],
            )
        );
        assert_eq!(
            (reopened, refused, admitted, columns),
            (0, (false, false, false, false, false), true, expected_shape)
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 13 across the rebuild of `deferred`: every
    /// column of every row of every v13 table, compared by `quote()`; each `deferred_id` is the
    /// row's v13 rowid and `deferred_closed` is new and empty.
    #[test]
    fn a_v13_store_keeps_every_v13_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_thirteen(&temp)?;
        let v13 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v13, 13, &V13_TABLES)?;
        let rowids: Vec<i64> = v13
            .prepare("SELECT rowid FROM deferred ORDER BY rowid")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<i64>, _>>()?;
        drop(v13);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 13, &V13_TABLES)?;
        let ids: Vec<i64> = store
            .db
            .prepare("SELECT deferred_id FROM deferred ORDER BY deferred_id")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<i64>, _>>()?;
        assert_eq!(before.len(), V13_TABLES.len() + 2);
        assert_eq!(
            (after, ids, closed_rows(&store)?.len()),
            (before, rowids, 0)
        );
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 13.
    #[test]
    fn a_v13_store_whose_columns_differ_is_refused_and_left_at_user_version_thirteen() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_thirteen(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE deferred DROP COLUMN listed_date;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 13, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 13, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["deferred.listed_date".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 13)
        );
        Ok(())
    }

    /// A v14 store: the v13 fixture and `MIGRATIONS[13]`, its document row closed `expired`.
    fn a_store_at_user_version_fourteen(temp: &TempDir) -> TestResult {
        a_store_at_user_version_thirteen(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[13])?;
        db.pragma_update(None, "user_version", 14)?;
        db.execute_batch(
            "INSERT INTO deferred_closed VALUES (1, 'a v14 run', 'expired', NULL, 't');",
        )?;
        Ok(())
    }

    const V14_TABLES: [&str; 10] = [
        "attempts",
        "blobs",
        "items",
        "seq_reservations",
        "published",
        "robots",
        "payloads",
        "relisted",
        "deferred",
        "deferred_closed",
    ];

    /// §8 rows M1 and R22 from 14: an attempt and a `deferred` row name the index attempt that
    /// listed them, `open_deferred` reads the name back, and a name of no attempt is refused.
    #[test]
    fn a_store_at_user_version_fourteen_opens_migrates_to_fifteen_and_links_a_listing() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_fourteen(&temp)?;
        let mut store = open(&temp)?;
        let run = RunId::new(RUN);
        let index = opened(&mut store, &request(), &run, 1, at(1))?;
        let listing = index.attempt_id().hex().to_owned();
        let listed =
            news_provider::open_slot(&mut store, &request(), None, Some(&listing), &run, 2, at(2))?;
        let unlisted =
            news_provider::open_slot(&mut store, &request(), None, Some("none"), &run, 3, at(3))
                .is_err();
        let url = "https://www.newswire.ca/news-releases/a-805423040.html";
        let deferred = |listed_by: &str| news_provider::Deferred {
            source: "open_web_wires".to_owned(),
            target_window: "2026-11-16".to_owned(),
            host: Some("www.newswire.ca".to_owned()),
            url: url.to_owned(),
            phase: RequestPhase::Document,
            story_id: None,
            listed_date: None,
            reason: news_provider::DeferReason::FollowUpCap,
            at: at(9),
            listed_by: Some(listed_by.to_owned()),
            go_at: None,
        };
        store.record_deferred(&deferred(&listing))?;
        let deferred_unlisted = store.record_deferred(&deferred("none")).is_err();
        let linked: Vec<(String, Option<String>)> = store
            .db
            .prepare("SELECT attempt_id, listed_by FROM attempts WHERE run_id = ?1 ORDER BY rowid")?
            .query_map([RUN], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let carried: Vec<(String, Option<String>)> = store
            .open_deferred(&SourceId::new("open_web_wires"))?
            .into_iter()
            .map(|row| (row.url, row.listed_by))
            .collect();
        let shape = |table: &str| -> Result<Option<super::ColumnShape>, StoreError> {
            Ok(super::columns_of(&store.db, table)?.remove("listed_by"))
        };
        let text = Some(("TEXT".to_owned(), false, None, 0));
        assert_eq!(
            (
                user_version(&store.db)?,
                linked,
                (unlisted, deferred_unlisted),
                carried,
                shape("attempts")?,
                shape("deferred")?,
            ),
            (
                SCHEMA_VERSION,
                vec![
                    (listing.clone(), None),
                    (listed.attempt_id().hex().to_owned(), Some(listing.clone())),
                ],
                (true, true),
                vec![(url.to_owned(), Some(listing))],
                text.clone(),
                text,
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 14: every column of every row of every v14
    /// table, compared by `quote()`; `listed_by` is NULL on every carried row.
    #[test]
    fn a_v14_store_keeps_every_v14_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_fourteen(&temp)?;
        let v14 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v14, 14, &V14_TABLES)?;
        drop(v14);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 14, &V14_TABLES)?;
        let linked: i64 = store.db.query_row(
            "SELECT (SELECT COUNT(listed_by) FROM attempts)
                  + (SELECT COUNT(listed_by) FROM deferred)",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(before.len(), V13_TABLES.len() + 3);
        assert_eq!((after, linked), (before, 0));
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 14.
    #[test]
    fn a_v14_store_whose_columns_differ_is_refused_and_left_at_user_version_fourteen() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_fourteen(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE deferred_closed DROP COLUMN closed_at;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 14, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 14, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["deferred_closed.closed_at".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 14)
        );
        Ok(())
    }

    /// A v16 store: the v14 fixture, `MIGRATIONS[14]` and `[15]`, an `edgar_press` and a `robots`
    /// attempt beside the fixture's `open_web_wires` one, and one dictionary row. No activation:
    /// `Committer::open` reads the active dictionary's file, which this fixture has none of.
    fn a_store_at_user_version_sixteen(temp: &TempDir) -> TestResult {
        a_store_at_user_version_fourteen(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[14])?;
        db.execute_batch(MIGRATIONS[15])?;
        db.pragma_update(None, "user_version", 16)?;
        db.execute_batch(
            "INSERT INTO attempts (attempt_id, run_id, source, target_window, filter_params,
                 universe_version, opened_at)
             VALUES ('a v16 edgar attempt', 'a v16 run', 'edgar_press', '2026-11-20', 'f', 'u',
                     't'),
                    ('a v16 robots attempt', 'a v16 run', 'robots', 'example.test', 'f', 'u',
                     't');
             INSERT INTO dictionaries VALUES ('a v16 dictionary', 1, 2, 3, 'a v16 run', 't');",
        )?;
        Ok(())
    }

    const V16_TABLES: [&str; 12] = [
        "attempts",
        "blobs",
        "items",
        "seq_reservations",
        "published",
        "robots",
        "payloads",
        "relisted",
        "deferred",
        "deferred_closed",
        "dictionaries",
        "dictionary_activations",
    ];

    /// The down-migration §3.1 names for a v17 store. Without its `DROP TRIGGER`, SQLite 3.54.0
    /// drops the column and keeps the trigger, and the next upgrade fails on its name.
    const ROLLBACK_TO_SIXTEEN: &str = "DROP TRIGGER attempts_provenance_set_once;
         ALTER TABLE attempts DROP COLUMN provenance;
         PRAGMA user_version = 16;";

    fn sources_and_provenance(
        db: &Connection,
    ) -> Result<Vec<(String, Option<String>)>, StoreError> {
        let mut statement = db.prepare("SELECT source, provenance FROM attempts ORDER BY rowid")?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// §8 rows M1 and R10 from 16: the backfill labels `open_web_wires` and `robots` attempts
    /// live, leaves `edgar_press` NULL (not recorded), and a new attempt carries its request's.
    #[test]
    fn a_store_at_user_version_sixteen_migrates_to_seventeen_and_marks_open_web_and_robots_attempts_live_and_leaves_edgar_null(
    ) -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_sixteen(&temp)?;
        let mut store = open(&temp)?;
        let archive = Request {
            provenance: Provenance::VendorArchive,
            ..request()
        };
        let _opened = opened(&mut store, &archive, &RunId::new(RUN), 0, at(1))?;
        let live = Some("live_ingest".to_owned());
        assert_eq!(
            (
                user_version(&store.db)?,
                sources_and_provenance(&store.db)?,
                super::columns_of(&store.db, "attempts")?.remove("provenance"),
            ),
            (
                SCHEMA_VERSION,
                vec![
                    ("open_web_wires".to_owned(), live.clone()),
                    ("edgar_press".to_owned(), None),
                    ("robots".to_owned(), live),
                    (SOURCE.to_owned(), Some("vendor_archive".to_owned())),
                ],
                Some(("TEXT".to_owned(), false, None, 0)),
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 16: every column of every row of every v16
    /// table, compared by `quote()`.
    #[test]
    fn a_v16_store_keeps_every_v16_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_sixteen(&temp)?;
        let v16 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v16, 16, &V16_TABLES)?;
        drop(v16);
        assert!(super::refuse_an_unreadable_version(temp.path()).is_ok());
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 16, &V16_TABLES)?;
        let dictionary_rows = before
            .iter()
            .filter(|row| row.starts_with("dictionar"))
            .count();
        assert_eq!((after, dictionary_rows), (before, 1));
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 16.
    #[test]
    fn a_v16_store_whose_columns_differ_is_refused_and_left_at_user_version_sixteen() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_sixteen(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE dictionaries DROP COLUMN trained_at;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 16, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 16, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["dictionaries.trained_at".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 16)
        );
        Ok(())
    }

    /// The rollback in §3.1 runs on this SQLite, keeps every v16 row, leaves a store the v16
    /// shape check accepts, and the next upgrade migrates it to 17 again.
    #[test]
    fn the_rollback_to_sixteen_keeps_every_v16_row_and_the_store_upgrades_again() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_sixteen(&temp)?;
        let v16 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v16, 16, &V16_TABLES)?;
        drop(v16);
        drop(open(&temp)?);
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(ROLLBACK_TO_SIXTEEN)?;
        let shape = super::refuse_another_shape(&db, 16);
        let rolled_back = (user_version(&db)?, quoted_rows(&db, 16, &V16_TABLES)?);
        drop(db);
        let upgraded = open(&temp).and_then(|store| user_version(&store.db));
        assert_eq!(
            (
                shape.map_err(|failure| failure.to_string()),
                rolled_back,
                upgraded.map_err(|failure| failure.to_string()),
            ),
            (Ok(()), (16, before), Ok(SCHEMA_VERSION))
        );
        Ok(())
    }

    /// A v17 store: the v16 fixture, `MIGRATIONS[16]`, one open `deferred` row per v17 reason and
    /// a `deferred_closed` row naming the last of them.
    fn a_store_at_user_version_seventeen(temp: &TempDir) -> TestResult {
        a_store_at_user_version_sixteen(temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(MIGRATIONS[16])?;
        db.pragma_update(None, "user_version", 17)?;
        for reason in V17_REASONS {
            db.execute(
                "INSERT INTO deferred
                     (run_id, source, target_window, host, url, phase, story_id, listed_date,
                      reason, deferred_at, listed_by)
                 VALUES ('a v17 run', 'open_web_wires', '2026-11-20', 'example.test',
                         'https://example.test/' || ?1, 'document', 's', NULL, ?1, 't',
                         'a v16 edgar attempt')",
                [reason],
            )?;
        }
        db.execute_batch(
            "INSERT INTO deferred_closed (deferred_id, run_id, closed_as, attempt_id, closed_at)
             SELECT MAX(deferred_id), 'a v17 run', 'held', NULL, 't' FROM deferred;",
        )?;
        Ok(())
    }

    const V17_REASONS: [&str; 3] = ["run_deadline", "host_held", "follow_up_cap"];
    const V17_TABLES: [&str; 12] = V16_TABLES;
    /// The v13 fixture's two `deferred` rows, this fixture's three, and the one a test adds.
    const V17_ROWS_AND_ONE: usize = 6;
    /// The v14 fixture's closing row and this fixture's, and no dangling reference.
    const V17_CLOSINGS: (i64, i64) = (2, 0);
    /// The down-migration §3.1 names for a v18 store: the wider `CHECK` stays, which a v17
    /// writer never meets, and its `gate_refused` rows stay open rows a v17 carry asks.
    const ROLLBACK_TO_SEVENTEEN: &str = "PRAGMA user_version = 17;";

    fn gate_refused_row() -> news_provider::Deferred {
        news_provider::Deferred {
            source: "open_web_wires".to_owned(),
            target_window: "2026-11-26".to_owned(),
            host: Some("example.test".to_owned()),
            url: "https://example.test/refused".to_owned(),
            phase: RequestPhase::Document,
            story_id: None,
            listed_date: None,
            reason: news_provider::DeferReason::GateRefused,
            at: at(1),
            listed_by: None,
            go_at: None,
        }
    }

    /// `(closing rows that name a deferred row, rows the foreign-key check finds dangling)`.
    fn closings(db: &Connection) -> Result<(i64, i64), StoreError> {
        let named = db.query_row(
            "SELECT COUNT(*) FROM deferred_closed c JOIN deferred d USING (deferred_id)",
            [],
            |row| row.get(0),
        )?;
        let dangling =
            db.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                row.get(0)
            })?;
        Ok((named, dangling))
    }

    /// §8 row M1 from 17 (section 12.8 step 9b): the rebuilt `deferred` takes a `gate_refused`
    /// row through `record_deferred`, still refuses a reason no variant names, and is the table
    /// `deferred_closed` names: every closing row still joins its row, and one naming no row is
    /// refused.
    #[test]
    fn a_store_at_user_version_seventeen_migrates_to_eighteen_and_takes_a_gate_refused_row(
    ) -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_seventeen(&temp)?;
        let v17 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = closings(&v17)?;
        drop(v17);
        let mut store = open(&temp)?;
        let taken = store.record_deferred(&gate_refused_row()).is_ok();
        let reasons: Vec<String> = store
            .db
            .prepare("SELECT reason FROM deferred ORDER BY deferred_id")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let unnamed = store.db.execute(
            "INSERT INTO deferred (run_id, source, target_window, url, phase, reason, deferred_at)
             VALUES ('r', 's', 'w', 'u', 'document', 'gate_held', 't')",
            [],
        );
        let orphan = store.db.execute(
            "INSERT INTO deferred_closed (deferred_id, run_id, closed_as, closed_at)
             VALUES (9999, 'r', 'held', 't')",
            [],
        );
        assert_eq!(
            (
                user_version(&store.db)?,
                taken,
                reasons.last().map(String::as_str),
                reasons.len(),
                unnamed.is_err(),
                orphan.is_err(),
                closings(&store.db)?,
                before,
            ),
            (
                SCHEMA_VERSION,
                true,
                Some("gate_refused"),
                V17_ROWS_AND_ONE,
                true,
                true,
                before,
                V17_CLOSINGS,
            )
        );
        Ok(())
    }

    /// §8 row M1, the carried half from user_version 17: every column of every row of every v17
    /// table, compared by `quote()`, each `deferred_id` included.
    #[test]
    fn a_v17_store_keeps_every_v17_column_of_every_row() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_seventeen(&temp)?;
        let v17 = Connection::open(temp.path().join(COMMIT_LOG))?;
        let before = quoted_rows(&v17, 17, &V17_TABLES)?;
        drop(v17);
        let store = open(&temp)?;
        let after = quoted_rows(&store.db, 17, &V17_TABLES)?;
        let deferred_rows = before
            .iter()
            .filter(|row| row.starts_with("deferred|"))
            .count();
        assert_eq!((after, deferred_rows >= V17_REASONS.len()), (before, true));
        Ok(())
    }

    /// §8 row M1, the per-version shape check at user_version 17.
    #[test]
    fn a_v17_store_whose_columns_differ_is_refused_and_left_at_user_version_seventeen() -> TestResult
    {
        let temp = TempDir::new()?;
        a_store_at_user_version_seventeen(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch("ALTER TABLE dictionaries DROP COLUMN trained_at;")?;
        drop(db);
        let read_only = match super::refuse_an_unreadable_version(temp.path()) {
            Err(StoreError::ShapeDiffers { found: 17, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let refused = match open(&temp) {
            Err(StoreError::ShapeDiffers { found: 17, columns }) => columns,
            other => vec![format!("{other:?}")],
        };
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        let expected = vec!["dictionaries.trained_at".to_owned()];
        assert_eq!(
            (refused, read_only, user_version(&db)?),
            (expected.clone(), expected, 17)
        );
        Ok(())
    }

    /// The rollback in §3.1 keeps every row, a `gate_refused` one included, leaves a store the
    /// v17 shape check accepts, and the next upgrade migrates it to 18 again with that row kept.
    #[test]
    fn the_rollback_to_seventeen_keeps_a_gate_refused_row_and_the_store_upgrades_again(
    ) -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_seventeen(&temp)?;
        let mut store = open(&temp)?;
        store.record_deferred(&gate_refused_row())?;
        let before = quoted_rows(&store.db, 18, &V17_TABLES)?;
        drop(store);
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(ROLLBACK_TO_SEVENTEEN)?;
        let shape = super::refuse_another_shape(&db, 17);
        let rolled_back = (user_version(&db)?, quoted_rows(&db, 17, &V17_TABLES)?);
        drop(db);
        let upgraded = open(&temp)?;
        let again = (
            user_version(&upgraded.db)?,
            quoted_rows(&upgraded.db, 18, &V17_TABLES)?,
        );
        assert_eq!(
            (
                shape.map_err(|failure| failure.to_string()),
                rolled_back,
                again,
                before.iter().any(|row| row.contains("'gate_refused'")),
            ),
            (Ok(()), (17, before.clone()), (SCHEMA_VERSION, before), true)
        );
        Ok(())
    }

    /// §8 row R10: the label `Opened` read off the request reaches the column, each by its name.
    #[test]
    fn the_opened_row_carries_the_provenance_its_request_was_planned_with() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let labels = [
            Provenance::LiveIngest,
            Provenance::VendorArchive,
            Provenance::BulkDataset,
        ];
        for (ordinal, provenance) in (0..).zip(labels) {
            let planned = Request {
                provenance,
                ..request()
            };
            let _opened = opened(&mut store, &planned, &RunId::new(RUN), ordinal, at(1))?;
        }
        let stored: Vec<Option<String>> = sources_and_provenance(&store.db)?
            .into_iter()
            .map(|(_, provenance)| provenance)
            .collect();
        let named: Vec<Option<String>> = labels
            .iter()
            .map(|provenance| Some(provenance.name().to_owned()))
            .collect();
        assert_eq!(stored, named);
        Ok(())
    }

    /// §3.2's `provenance` CHECK: each `Provenance::name` is taken and any other text refused.
    #[test]
    fn a_provenance_no_variant_names_is_refused_by_the_schema() -> TestResult {
        let temp = TempDir::new()?;
        let store = open(&temp)?;
        let insert = |label: &str| {
            store
                .db
                .execute(
                    "INSERT INTO attempts (attempt_id, run_id, source, target_window,
                         filter_params, universe_version, opened_at, provenance)
                     VALUES (?1, 'r', 's', 'w', 'f', 'u', 't', ?1)",
                    params![label],
                )
                .is_ok()
        };
        let named: Vec<bool> = [
            Provenance::LiveIngest,
            Provenance::VendorArchive,
            Provenance::BulkDataset,
        ]
        .iter()
        .map(|provenance| insert(provenance.name()))
        .collect();
        assert_eq!((named, insert("scraped")), (vec![true; 3], false));
        Ok(())
    }

    /// §3.2's `provenance` row: a recorded label never changes, not even to NULL, a NULL one
    /// is never filled in, and rewriting the same value is no change.
    #[test]
    fn a_recorded_provenance_is_never_changed_and_an_unrecorded_one_is_never_filled_in(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let slot = opened(&mut store, &request(), &RunId::new(RUN), 0, at(1))?;
        let recorded = slot.attempt_id().hex().to_owned();
        store.db.execute_batch(
            "INSERT INTO attempts (attempt_id, run_id, source, target_window, filter_params,
                 universe_version, opened_at)
             VALUES ('unrecorded', 'r', 'edgar_press', 'w', 'f', 'u', 't');",
        )?;
        let set = |attempt: &str, label: Option<&str>| {
            store
                .db
                .execute(
                    "UPDATE attempts SET provenance = ?2 WHERE attempt_id = ?1",
                    params![attempt, label],
                )
                .is_ok()
        };
        let answers = [
            set(&recorded, Some("vendor_archive")),
            set(&recorded, None),
            set(&recorded, Some("live_ingest")),
            set("unrecorded", Some("vendor_archive")),
            set("unrecorded", None),
        ];
        let stored: Vec<Option<String>> = sources_and_provenance(&store.db)?
            .into_iter()
            .map(|(_, provenance)| provenance)
            .collect();
        assert_eq!(
            (answers, stored),
            (
                [false, false, true, false, true],
                vec![Some("live_ingest".to_owned()), None]
            )
        );
        Ok(())
    }

    /// §8 row R15, decision 10 (2026-11-16): a held story listed under another minute than its
    /// kept item's is one row on the index attempt, and the stored item stays byte-identical.
    #[test]
    fn a_held_story_listed_under_another_minute_is_recorded_on_the_index_attempt_only() -> TestResult
    {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let (seq, attempt) = a_kept_minute_and_an_index(&mut store)?;
        let before = row_text(&store, seq)?;
        let story = story_hex(SOURCE, STORY);
        store.record_relisted(
            &attempt,
            &[relisted(&story, minute_at(A_LATER_PUBLICATION_MINUTE)?)],
        )?;
        assert_eq!(
            (
                relisted_rows(&store)?,
                row_text(&store, seq)?,
                count(&store, "items")?,
                compared_on(&store, &attempt)?
            ),
            (
                vec![(
                    attempt,
                    story,
                    LISTED_RAW.to_owned(),
                    stamped(A_LATER_PUBLICATION_MINUTE),
                    stamped(A_PUBLICATION_MINUTE)
                )],
                before,
                1,
                Some(1)
            )
        );
        Ok(())
    }

    /// §8 row R15: the kept minute listed again is compared and not recorded; a story with no
    /// item, a listed day, and a minute with no listed text are not compared (decision x: the
    /// count is 1). Mutations 2026-11-16, `compared` counting only differences: red; counting
    /// every listing: red.
    #[test]
    fn a_listing_equal_to_the_kept_minute_or_with_nothing_to_compare_is_not_recorded() -> TestResult
    {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let (_, attempt) = a_kept_minute_and_an_index(&mut store)?;
        let story = story_hex(SOURCE, STORY);
        let day = Published::On {
            day: A_PUBLICATION_DAY.parse()?,
            tz: NEW_YORK,
        };
        let listed = [
            relisted(&story, minute_at(A_PUBLICATION_MINUTE)?),
            relisted(
                &story_hex(SOURCE, "never committed"),
                minute_at(A_LATER_PUBLICATION_MINUTE)?,
            ),
            relisted(&story, day),
            Relisted {
                listed_raw: None,
                ..relisted(&story, minute_at(A_LATER_PUBLICATION_MINUTE)?)
            },
        ];
        store.record_relisted(&attempt, &listed)?;
        assert_eq!(
            (count(&store, "relisted")?, compared_on(&store, &attempt)?),
            (0, Some(1))
        );
        Ok(())
    }

    fn compared_on(store: &Committer, attempt: &str) -> Result<Option<i64>, StoreError> {
        Ok(store.db.query_row(
            "SELECT relisted_compared FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )?)
    }

    /// Decision x: an index with no held story writes 0, not NULL, so "nothing compared" is a
    /// stored fact on every live index. Mutation 2026-11-16, the `UPDATE` skipped when 0: red.
    #[test]
    fn an_index_with_nothing_held_records_zero_compared() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let (_, attempt) = a_kept_minute_and_an_index(&mut store)?;
        let before = compared_on(&store, &attempt)?;
        store.record_relisted(&attempt, &[])?;
        assert_eq!((before, compared_on(&store, &attempt)?), (None, Some(0)));
        Ok(())
    }

    /// §8 rows R3 and R15: the listing is compared with the item first sighting kept, not with a
    /// later twin: the twin's minute is recorded against the kept one, the kept minute is not.
    #[test]
    fn a_listing_is_compared_with_the_item_first_sighting_kept() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        a_kept_minute_and_an_index(&mut store)?;
        let twin_attempt = closed_attempt(&mut store, 2, Verdict::Usable)?;
        let twin = minute_row(
            &store,
            &Spec {
                valid: A_LATER_PUBLICATION_MINUTE,
                observed: OBSERVED_LATER,
                ..minute_spec()
            },
        )?;
        store.record(twin_attempt, None, &[twin], at(7))?;
        let story = story_hex(SOURCE, STORY);
        let mut indexes = Vec::new();
        for (ordinal, listed) in [(3, A_LATER_PUBLICATION_MINUTE), (4, A_PUBLICATION_MINUTE)] {
            let index = closed_attempt(&mut store, ordinal, Verdict::Usable)?;
            let attempt = index.attempt_id().hex().to_owned();
            store.record(index, None, &[], at(8))?;
            store.record_relisted(&attempt, &[relisted(&story, minute_at(listed)?)])?;
            indexes.push(attempt);
        }
        let recorded: Vec<(String, String, String)> = relisted_rows(&store)?
            .into_iter()
            .map(|(attempt, _, _, listed, stored)| (attempt, listed, stored))
            .collect();
        assert_eq!(
            recorded,
            vec![(
                indexes.first().cloned().unwrap_or_default(),
                stamped(A_LATER_PUBLICATION_MINUTE),
                stamped(A_PUBLICATION_MINUTE)
            )]
        );
        Ok(())
    }

    /// §8 rows R3 and R15: a twin observed EARLIER but committed second is the kept item, and a
    /// listing earlier than its minute is recorded against it, not against the first commit.
    #[test]
    fn an_earlier_listing_is_compared_with_an_earlier_observation_committed_later() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let commit = |store: &mut Committer, ordinal, valid, observed| -> TestResult {
            let closed = closed_attempt(store, ordinal, Verdict::Usable)?;
            let item = minute_row(
                store,
                &Spec {
                    valid,
                    observed,
                    ..minute_spec()
                },
            )?;
            store.record(closed, None, &[item], at(5))?;
            Ok(())
        };
        commit(&mut store, 0, A_LATER_PUBLICATION_MINUTE, OBSERVED_AT)?;
        commit(&mut store, 1, A_PUBLICATION_MINUTE, OBSERVED_EARLIER)?;
        let index = closed_attempt(&mut store, 2, Verdict::Usable)?;
        let attempt = index.attempt_id().hex().to_owned();
        store.record(index, None, &[], at(6))?;
        store.record_relisted(
            &attempt,
            &[relisted(
                &story_hex(SOURCE, STORY),
                minute_at(AN_EARLIER_PUBLICATION_MINUTE)?,
            )],
        )?;
        let recorded: Vec<(String, String)> = relisted_rows(&store)?
            .into_iter()
            .map(|(_, _, _, listed, stored)| (listed, stored))
            .collect();
        assert_eq!(
            recorded,
            vec![(
                stamped(AN_EARLIER_PUBLICATION_MINUTE),
                stamped(A_PUBLICATION_MINUTE)
            )]
        );
        Ok(())
    }

    /// §8 row R15: a kept item with no `valid_minute` is not compared, even beside a later
    /// minute-dated twin the listing disagrees with, and is not counted. Mutation 2026-11-16, a
    /// kept row counted whatever its minute: red.
    #[test]
    fn a_listing_of_a_story_whose_kept_item_has_no_minute_is_not_recorded() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let first = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let kept = row(&store, &spec(STORY))?;
        store.record(first, None, &[kept], at(5))?;
        let twin_attempt = closed_attempt(&mut store, 1, Verdict::Usable)?;
        let twin = minute_row(
            &store,
            &Spec {
                valid: A_LATER_PUBLICATION_MINUTE,
                observed: OBSERVED_LATER,
                ..minute_spec()
            },
        )?;
        store.record(twin_attempt, None, &[twin], at(6))?;
        let index = closed_attempt(&mut store, 2, Verdict::Usable)?;
        let attempt = index.attempt_id().hex().to_owned();
        store.record(index, None, &[], at(7))?;
        store.record_relisted(
            &attempt,
            &[relisted(
                &story_hex(SOURCE, STORY),
                minute_at(A_PUBLICATION_MINUTE)?,
            )],
        )?;
        assert_eq!(
            (count(&store, "relisted")?, compared_on(&store, &attempt)?),
            (0, Some(0))
        );
        Ok(())
    }

    /// Decision x: the count and the `relisted` rows commit together, so a refused count keeps no
    /// row. Mutation 2026-11-16, the `UPDATE` run after the commit: red.
    #[test]
    fn a_refused_comparison_count_keeps_no_relisted_row() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let (_, attempt) = a_kept_minute_and_an_index(&mut store)?;
        store.db.execute_batch(
            "CREATE TEMP TRIGGER refuse_the_count BEFORE UPDATE OF relisted_compared ON attempts
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )?;
        let differing = [relisted(
            &story_hex(SOURCE, STORY),
            minute_at(A_LATER_PUBLICATION_MINUTE)?,
        )];
        let refused = store.record_relisted(&attempt, &differing).is_err();
        assert_eq!(
            (
                refused,
                count(&store, "relisted")?,
                compared_on(&store, &attempt)?
            ),
            (true, 0, None)
        );
        Ok(())
    }

    /// The `relisted` table's own constraints: equal minutes and an unknown attempt are refused
    /// beside a control row that is taken.
    #[test]
    fn a_relisted_row_breaking_a_constraint_of_its_table_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let (_, attempt) = a_kept_minute_and_an_index(&mut store)?;
        let insert = |attempt: &str, story: &str, listed: &str| {
            store.db.execute(
                "INSERT INTO relisted VALUES (?1, ?2, 'raw', ?3, 'stored')",
                params![attempt, story, listed],
            )
        };
        let taken = insert(&attempt, "control", "listed").is_ok();
        let equal = insert(&attempt, "equal", "stored").is_err();
        let unknown = insert("no such attempt", "unknown", "listed").is_err();
        assert_eq!((taken, equal, unknown), (true, true, true));
        Ok(())
    }

    /// P10's link row commits in the transaction that closes its attempt: a payload insert refused
    /// (a row already filed under the attempt by hand) leaves the attempt open and the blob
    /// unindexed. Mutation 2026-11-16, `link` moved after `COMMIT`: red.
    #[test]
    fn a_payload_row_and_its_attempt_events_commit_in_one_transaction() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::PermanentFailure)?;
        let raw = store.put_blob(PAYLOAD)?;
        store.db.execute(
            "INSERT INTO blobs VALUES ('by hand', 1, '1970-01-01T00:00:00.000000Z');
             ",
            [],
        )?;
        store.db.execute(
            "INSERT INTO payloads VALUES (?1, 'by hand', 'index', NULL, 'by hand', '[]', 0)",
            params![closed.attempt_id().hex()],
        )?;
        let refused = store.record(closed, Some(&a_payload(&raw)), &[], at(5));
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(
            (
                finalised(&store)?,
                count(&store, "blobs")?,
                count(&store, "payloads")?
            ),
            (0, 1, 1)
        );
        Ok(())
    }

    /// `payloads`' two CHECKs and two foreign keys each refuse a row by hand; the control row,
    /// which breaks none of them, is taken.
    #[test]
    fn a_payload_row_breaking_any_constraint_of_its_table_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::PermanentFailure)?;
        let attempt = closed.attempt_id().hex().to_owned();
        store.db.execute(
            "INSERT INTO blobs VALUES ('by hand', 1, '1970-01-01T00:00:00.000000Z')",
            [],
        )?;
        let insert = "INSERT INTO payloads VALUES (?1, 'by hand', ?2, NULL, ?3, '[]', ?4)";
        let rows = [
            ("no such attempt", "index", "by hand", 0),
            (attempt.as_str(), "other", "by hand", 0),
            (attempt.as_str(), "index", "no such blob", 0),
            (attempt.as_str(), "index", "by hand", 2),
            (attempt.as_str(), "index", "by hand", 1),
        ];
        let mut taken = Vec::new();
        for (attempt, phase, blob, truncated) in rows {
            taken.push(
                store
                    .db
                    .execute(insert, params![attempt, phase, blob, truncated])
                    .is_ok(),
            );
        }
        assert_eq!(taken, [false, false, false, false, true]);
        Ok(())
    }

    /// An abandoned attempt carries no payload either: the door refuses the link as it refuses
    /// items, and writes nothing.
    #[test]
    fn an_abandoned_attempt_may_not_carry_a_payload() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let slot = opened(&mut store, &request(), &RunId::new(RUN), 0, at(1))?;
        let in_flight = slot.attempt_id().clone();
        drop(slot);
        let closed = abandon(&mut store, in_flight, at(9), &RunId::new(SWEEPING_RUN))?;
        let raw = store.put_blob(PAYLOAD)?;
        let refused = store.record(closed, Some(&a_payload(&raw)), &[], at(10));
        assert!(
            matches!(refused, Err(StoreError::ItemsUnderAbandonedAttempt { .. })),
            "{refused:?}"
        );
        assert_eq!(count(&store, "payloads")?, 0);
        Ok(())
    }

    /// `record`'s replay rule covers the link row: the same claim is a no-op, another is refused.
    /// Mutation 2026-11-16, the payload comparison skipped: red.
    #[test]
    fn a_replay_naming_another_payload_is_refused_and_the_same_one_is_standing() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let raw = store.put_blob(PAYLOAD)?;
        let first = closed_attempt(&mut store, 0, Verdict::PermanentFailure)?;
        store.record(first, Some(&a_payload(&raw)), &[], at(5))?;
        let whole = Payload {
            truncated: false,
            ..a_payload(&raw)
        };
        let mut answered = Vec::new();
        for (replayed, ordinal) in [(Some(&whole), 6), (None, 7), (Some(&a_payload(&raw)), 8)] {
            let again = closed_attempt(&mut store, 0, Verdict::PermanentFailure)?;
            answered.push(match store.record(again, replayed, &[], at(ordinal)) {
                Ok(standing) => format!("standing {}", standing.changed),
                Err(StoreError::ReplayWithDifferentPayload { .. }) => "refused".to_owned(),
                Err(other) => other.to_string(),
            });
        }
        assert_eq!(answered, ["refused", "refused", "standing false"]);
        Ok(())
    }

    /// A present robots answer is its payload's body; a caller naming two blobs is refused before
    /// anything is written.
    #[test]
    fn a_robots_answer_naming_another_blob_than_its_payload_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_robots_attempt(&mut store)?;
        let (body, other) = (store.put_blob(PAYLOAD)?, store.put_blob(b"other")?);
        let refused = store.record_robots(
            closed,
            ROBOTS_HOST,
            &RobotsAnswer::Present(body.clone()),
            &robots_payload(&other),
            at(5),
        );
        assert!(
            matches!(
                &refused,
                Err(StoreError::RobotsAnswerIsNotItsPayload { answer, payload, .. })
                    if answer == body.hex() && payload == other.hex()
            ),
            "{refused:?}"
        );
        assert_eq!(
            (count(&store, "robots")?, count(&store, "payloads")?),
            (0, 0)
        );
        Ok(())
    }

    /// Section 3.2: a pre-6 row is read through `robots.blob`, a newer one through `payloads`, and a
    /// present row naming neither is a named error. Mutations 2026-11-16, `ROBOTS_BODY` read as
    /// `r.blob` alone / `p.raw_blob` alone: red (the newer / the older host).
    #[test]
    fn a_robots_body_is_read_from_robots_blob_before_user_version_six_and_from_payloads_after(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let older = store.put_blob(b"User-agent: *\n")?;
        let newer = store.put_blob(PAYLOAD)?;
        let closed = closed_robots_attempt(&mut store)?;
        store.record_robots(
            closed,
            ROBOTS_HOST,
            &RobotsAnswer::Present(newer.clone()),
            &robots_payload(&newer),
            at(5),
        )?;
        store.db.execute_batch(&format!(
            "INSERT INTO attempts (attempt_id, run_id, source, target_window, filter_params,
                 universe_version, opened_at, closed_at, outcome)
             VALUES ('a v5 robots attempt', 'r', 'robots', 'older.example', 'f', 'u',
                 '1970-01-01T00:00:01.000000Z', '1970-01-01T00:00:02.000000Z', 'ok'),
                    ('an unlinked attempt', 'r', 'robots', 'unlinked.example', 'f', 'u',
                 '1970-01-01T00:00:01.000000Z', '1970-01-01T00:00:02.000000Z', 'ok');
             INSERT INTO blobs VALUES ('{0}', 14, '1970-01-01T00:00:02.000000Z');
             INSERT INTO robots VALUES ('a v5 robots attempt', 'older.example', 'present', '{0}'),
                                       ('an unlinked attempt', 'unlinked.example', 'present', NULL);",
            older.hex()
        ))?;
        let newer_row_blob: Option<String> = store.db.query_row(
            "SELECT blob FROM robots WHERE host = ?1",
            params![ROBOTS_HOST],
            |row| row.get(0),
        )?;
        assert_eq!(newer_row_blob, None);
        drop(store);
        let ledger = RobotsLedger::open(temp.path())?;
        let unlinked = ledger.newest_robots("unlinked.example");
        assert_eq!(
            (
                ledger.newest_robots(ROBOTS_HOST)?,
                ledger.newest_robots("older.example")?
            ),
            (
                Some(RobotsAnswer::Present(newer)),
                Some(RobotsAnswer::Present(older))
            )
        );
        assert!(
            matches!(
                &unlinked,
                Err(StoreError::RobotsBodyUnlinked { attempt }) if attempt == "an unlinked attempt"
            ),
            "{unlinked:?}"
        );
        Ok(())
    }

    /// `collect`'s robots check reads a store before its lease migrates it, so a v5 log, which
    /// holds no `payloads`, is read through `robots.blob` alone. Mutation 2026-11-16, `linked`
    /// always true: red (`no such table: payloads`).
    #[test]
    fn a_v5_store_s_robots_row_is_read_without_the_payloads_table() -> TestResult {
        let temp = TempDir::new()?;
        a_store_at_user_version_five(&temp)?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.execute_batch(
            "UPDATE attempts SET source = 'robots', target_window = 'rss.globenewswire.com'
              WHERE attempt_id = 'a v1 attempt';",
        )?;
        drop(db);
        let read = RobotsLedger::open(temp.path())?.newest_robots(ROBOTS_HOST);
        assert!(
            matches!(&read, Err(StoreError::BlobAbsent { digest }) if digest == "a v1 blob"),
            "{read:?}"
        );
        Ok(())
    }

    /// §11.1's held table needs permanence apart from `failed`, and nothing for an attempt nobody
    /// answered. Mutation 2026-11-15, `apply` writing NULL for the verdict: red.
    #[test]
    fn every_verdict_reaches_the_verdict_column_by_its_own_name_and_an_abandoned_attempt_none(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let mut stored = Vec::new();
        for (ordinal, verdict) in EVERY_VERDICT.into_iter().enumerate() {
            let closed = closed_attempt(&mut store, u32::try_from(ordinal)?, verdict)?;
            let attempt = closed.attempt_id().hex().to_owned();
            store.record(closed, None, &[], at(5))?;
            stored.push(verdict_of(&store, &attempt)?);
        }
        let slot = opened(
            &mut store,
            &request(),
            &RunId::new(RUN),
            u32::try_from(EVERY_VERDICT.len())?,
            at(1),
        )?;
        let in_flight = slot.attempt_id().clone();
        drop(slot);
        let closed = abandon(&mut store, in_flight, at(9), &RunId::new(SWEEPING_RUN))?;
        let attempt = closed.attempt_id().hex().to_owned();
        store.record(closed, None, &[], at(10))?;
        stored.push(verdict_of(&store, &attempt)?);
        assert_eq!(
            stored,
            vec![
                Some("usable".to_owned()),
                Some("empty".to_owned()),
                Some("permanent_failure".to_owned()),
                Some("transient_failure".to_owned()),
                None
            ]
        );
        Ok(())
    }

    fn listing_unusable_of(store: &Committer, attempt: &str) -> Result<Option<u32>, StoreError> {
        Ok(store.db.query_row(
            "SELECT listing_unusable FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )?)
    }

    /// Section 11.1's held read needs the count on the row `verdict` is on, and none for an
    /// attempt nobody answered. Mutation 2026-11-15, `apply` binding NULL for it: red.
    #[test]
    fn every_listing_unusable_count_reaches_its_column_and_an_abandoned_attempt_none() -> TestResult
    {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let here = (SOURCE, WINDOW);
        let usable = (Verdict::Usable, Some(STATUS_OK));
        let counts = [0, 1, VENDOR_ROWS];
        for (listing_unusable, ordinal) in counts.into_iter().zip(0..) {
            let story = (format!("counted {ordinal}"), ordinal);
            a_document_counted(
                &mut store,
                here,
                (&story.0, story.1),
                usable,
                listing_unusable,
            )?;
        }
        let in_flight = document_slot(&mut store, here, "swept", 3)?;
        let swept = in_flight.attempt_id().clone();
        drop(in_flight);
        let closed = abandon(&mut store, swept, at(9), &RunId::new(SWEEPING_RUN))?;
        store.record(closed, None, &[], at(10))?;
        let mut stored = Vec::new();
        for story in ["counted 0", "counted 1", "counted 2", "swept"] {
            let attempt: String = store.db.query_row(
                "SELECT attempt_id FROM attempts WHERE story_id = ?1",
                params![story_hex(SOURCE, story)],
                |row| row.get(0),
            )?;
            stored.push(listing_unusable_of(&store, &attempt)?);
        }
        assert_eq!(stored, vec![Some(0), Some(1), Some(VENDOR_ROWS), None]);
        Ok(())
    }

    /// The CHECK and `Verdict::name` are two spellings of one vocabulary; `failed` is the
    /// control that the CHECK refuses anything. Mutation 2026-11-15, one name removed: red.
    #[test]
    fn every_verdict_name_is_one_the_verdict_check_admits() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let slot = opened(&mut store, &request(), &RunId::new(RUN), 0, at(1))?;
        let attempt = slot.attempt_id().hex().to_owned();
        drop(slot);
        let admitted = |name: &str| {
            store
                .db
                .execute(
                    "UPDATE attempts SET verdict = ?2 WHERE attempt_id = ?1",
                    params![attempt, name],
                )
                .is_ok()
        };
        let names: Vec<bool> = EVERY_VERDICT
            .into_iter()
            .map(|verdict| admitted(verdict.name()))
            .collect();
        assert_eq!(
            (names, admitted("failed")),
            (vec![true; EVERY_VERDICT.len()], false)
        );
        Ok(())
    }

    /// The robots row, the blob's index row and the attempt's `Answered` and `Finalised` events
    /// are one transaction: a robots insert refused (a row already filed under the attempt by
    /// hand) leaves the attempt open and the blob unindexed.
    #[test]
    fn a_robots_row_and_its_attempt_events_commit_in_one_transaction() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_robots_attempt(&mut store)?;
        let attempt = closed.attempt_id().hex().to_owned();
        store.db.execute(
            "INSERT INTO robots (attempt_id, host, answer) VALUES (?1, 'by hand', 'absent')",
            params![attempt],
        )?;
        let body = store.put_blob(PAYLOAD)?;
        let refused = store.record_robots(
            closed,
            ROBOTS_HOST,
            &RobotsAnswer::Present(body.clone()),
            &robots_payload(&body),
            at(5),
        );
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(
            (
                finalised(&store)?,
                count(&store, "blobs")?,
                count(&store, "payloads")?,
                count(&store, "robots")?
            ),
            (0, 0, 0, 1)
        );
        Ok(())
    }

    /// §3.2: a robots replay must be the same row; an identical one files nothing. Mutation
    /// 2026-11-15, the replay comparison in `record_robots` skipped: red.
    #[test]
    fn a_robots_replay_naming_another_host_or_answer_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let body = store.put_blob(PAYLOAD)?;
        let present = RobotsAnswer::Present(body.clone());
        let first = closed_robots_attempt(&mut store)?;
        store.record_robots(first, ROBOTS_HOST, &present, &robots_payload(&body), at(5))?;
        let other_host = "www.prnewswire.com";
        let mut refused = Vec::new();
        for (host, answer) in [
            (ROBOTS_HOST, RobotsAnswer::Absent),
            (other_host, present.clone()),
        ] {
            let again = closed_robots_attempt(&mut store)?;
            refused.push(
                match store.record_robots(again, host, &answer, &robots_payload(&body), at(6)) {
                    Err(StoreError::RobotsReplayDiffers {
                        recorded, replayed, ..
                    }) => (recorded, replayed),
                    other => (format!("{other:?}"), String::new()),
                },
            );
        }
        let again = closed_robots_attempt(&mut store)?;
        let same =
            store.record_robots(again, ROBOTS_HOST, &present, &robots_payload(&body), at(7))?;
        let recorded = format!("{ROBOTS_HOST} present {}", body.hex());
        assert_eq!(
            (refused, same.changed, robots_rows(&store)?.len()),
            (
                vec![
                    (recorded.clone(), format!("{ROBOTS_HOST} absent")),
                    (recorded, format!("{other_host} present {}", body.hex())),
                ],
                false,
                1
            )
        );
        Ok(())
    }

    #[test]
    fn a_store_at_an_unknown_higher_user_version_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        let db = Connection::open(temp.path().join(COMMIT_LOG))?;
        db.pragma_update(None, "user_version", UNKNOWN_HIGHER_VERSION)?;
        drop(db);
        let refused = open(&temp);
        assert!(
            matches!(
                refused,
                Err(StoreError::SchemaVersion {
                    found: UNKNOWN_HIGHER_VERSION,
                    expected: SCHEMA_VERSION
                })
            ),
            "{refused:?}"
        );
        Ok(())
    }

    #[test]
    fn one_attempts_items_blob_rows_and_finalised_event_commit_together_or_not_at_all() -> TestResult
    {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let doomed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let mut duplicated = rows(&store, 1)?;
        duplicated.extend_from_slice(&duplicated.clone());
        let refused = store.record(doomed, None, &duplicated, at(5));
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(
            (
                count(&store, "items")?,
                count(&store, "blobs")?,
                finalised(&store)?
            ),
            (0, 0, 0)
        );
        let answered = closed_attempt(&mut store, 1, Verdict::Usable)?;
        store.record(answered, None, &rows(&store, 1)?, at(6))?;
        assert_eq!(
            (
                count(&store, "items")?,
                count(&store, "blobs")?,
                finalised(&store)?
            ),
            (1, 1, 1)
        );
        Ok(())
    }

    #[test]
    fn an_injected_failure_on_the_nth_write_leaves_no_item_row_and_keeps_the_opened_event(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let doomed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let mut duplicated = rows(&store, 1)?;
        duplicated.extend_from_slice(&duplicated.clone());
        let refused = store.record(doomed, None, &duplicated, at(5));
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(
            (count(&store, "items")?, count(&store, "attempts")?),
            (0, 1)
        );
        Ok(())
    }

    #[test]
    fn a_replay_of_the_same_run_returns_the_standing_seq_rather_than_raising() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let first = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let committed = store.record(first, None, &rows(&store, 2)?, at(5))?;
        let again = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let replayed = store.record(again, None, &rows(&store, 2)?, at(6))?;
        assert_eq!(
            (replayed.seq_hi, replayed.changed, count(&store, "items")?),
            (committed.seq_hi, false, 2)
        );
        Ok(())
    }

    /// A replay is a no-op only when it is the same claim. Found by review 2026-11-13: a second
    /// `record` of one attempt carrying a DIFFERENT item set filed nothing and returned
    /// `changed: false`, so the caller was told its rows were already in the archive.
    #[test]
    fn a_replay_carrying_a_different_item_set_is_refused_rather_than_reported_as_standing(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let first = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(first, None, &rows(&store, 2)?, at(5))?;
        let again = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let refused = store.record(again, None, &rows(&store, 3)?, at(6));
        assert!(
            matches!(refused, Err(StoreError::ReplayWithDifferentItems { .. })),
            "{refused:?}"
        );
        Ok(())
    }

    /// Two of the four `outcome` labels had no test: swapping `ok` and `failed` in `outcome_name`
    /// left the whole suite green, measured 2026-11-13, and that column is what tells a quiet day
    /// from a broken collector.
    #[test]
    fn each_outcome_writes_its_own_label_and_not_another_outcomes() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let mut labels = Vec::new();
        for (ordinal, verdict) in [
            Verdict::Usable,
            Verdict::Empty,
            Verdict::PermanentFailure,
            Verdict::TransientFailure,
        ]
        .into_iter()
        .enumerate()
        {
            let closed = closed_attempt_from(&mut store, SOURCE, u32::try_from(ordinal)?, verdict)?;
            let attempt = closed.attempt_id().hex().to_owned();
            store.record(closed, None, &[], at(5))?;
            labels.push(store.db.query_row(
                "SELECT outcome FROM attempts WHERE attempt_id = ?1",
                params![attempt],
                |row| row.get::<_, String>(0),
            )?);
        }
        assert_eq!(labels, vec!["ok", "empty", "failed", "failed"]);
        Ok(())
    }

    /// `earliest_valid_at` is the EARLIEST publication value the store holds for a story, which
    /// only the arriving-row-is-earlier case tests. Every dispute fixture had the arriving row
    /// carrying the LATER value, so removing the comparison left the suite green - measured
    /// 2026-11-13.
    #[test]
    fn a_story_re_stamped_backwards_keeps_the_arriving_rows_earlier_value() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let first = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let later = row(
            &store,
            &Spec {
                valid: RE_STAMPED_AT,
                ..spec(STORY)
            },
        )?;
        store.record(first, None, &[later], at(5))?;
        let second = closed_attempt(&mut store, 1, Verdict::Usable)?;
        let earlier = row(
            &store,
            &Spec {
                observed: OBSERVED_LATER,
                ..spec(STORY)
            },
        )?;
        store.record(second, None, &[earlier], at(6))?;
        let marked = disputes(&store)?;
        // The arriving row is the earlier one, so its own value is the minimum and the column
        // must carry it rather than the twin's later value.
        assert_eq!(
            marked.last().and_then(|(_, earliest)| earliest.clone()),
            Some(stamp(at(VALID_AT / SECOND).inner()))
        );
        Ok(())
    }

    /// `ok_vendor_rows` returns oldest first, which is what makes the caller's trailing slice a
    /// TRAILING slice. Reversing the `ORDER BY` left the suite green - measured 2026-11-13 - and
    /// the baseline that reads it is the only thing a collapse floor could ever be derived from.
    #[test]
    fn ok_vendor_rows_comes_back_oldest_first_so_a_trailing_slice_is_trailing() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        for (ordinal, vendor_rows) in [FIRST_COUNT, SECOND_COUNT, THIRD_COUNT]
            .into_iter()
            .enumerate()
        {
            let closed = closed_attempt_counting(&mut store, u32::try_from(ordinal)?, vendor_rows)?;
            store.record(closed, None, &[], at(i64::try_from(ordinal)? + 5))?;
        }
        let counts = store.ok_vendor_rows(&SourceId::new(SOURCE))?;
        assert_eq!(counts, vec![FIRST_COUNT, SECOND_COUNT, THIRD_COUNT]);
        Ok(())
    }

    #[test]
    fn a_second_committer_fails_to_take_the_lease_rather_than_interleaving() -> TestResult {
        let temp = TempDir::new()?;
        let holder = open(&temp)?;
        let blocked = Committer::open(temp.path(), &RunId::new(SWEEPING_RUN));
        assert!(
            matches!(blocked, Err(StoreError::LeaseHeld(_))),
            "{blocked:?}"
        );
        drop(holder);
        Ok(())
    }

    #[test]
    fn an_attempt_with_zero_items_commits_and_writes_its_row() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Empty)?;
        let committed = store.record(closed, None, &[], at(5))?;
        assert_eq!(
            (
                committed.items_committed,
                committed.seq_lo,
                outcome_column(&store)?
            ),
            (0, None, "empty".to_owned())
        );
        Ok(())
    }

    #[test]
    fn an_empty_attempt_commits_its_rows_exactly_like_an_ok_one() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Empty)?;
        let committed = store.record(closed, None, &rows(&store, 2)?, at(5))?;
        assert_eq!(
            (
                committed.items_committed,
                count(&store, "items")?,
                outcome_column(&store)?
            ),
            (2, 2, "empty".to_owned())
        );
        Ok(())
    }

    #[test]
    fn committing_n_items_yields_n_item_rows_for_every_n_in_the_fixture_table() -> TestResult {
        for wanted in ITEM_COUNTS {
            let temp = TempDir::new()?;
            let mut store = open(&temp)?;
            let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
            let committed = store.record(closed, None, &rows(&store, wanted)?, at(5))?;
            assert_eq!(
                (count(&store, "items")?, committed.items_committed as usize),
                (i64::try_from(wanted)?, wanted)
            );
        }
        Ok(())
    }

    /// §8 row R20. "Covered" is a committed item under a story, never an attempt that returned ok
    /// and committed nothing: the second is a gap the next run must still close, so keying the
    /// covered set on the outcome would hide it. Mutation 2026-11-13: turning the inner
    /// `JOIN items` into a `LEFT JOIN` (so coverage counts an attempt that returned but committed
    /// nothing) turns this red - the empty ok attempt then yields a NULL story.
    #[test]
    fn covered_story_ids_names_a_committed_story_and_not_an_ok_attempt_that_committed_nothing(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let committed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(committed, None, &[row(&store, &spec(STORY))?], at(5))?;
        let empty = closed_attempt(&mut store, 1, Verdict::Usable)?;
        store.record(empty, None, &[], at(6))?;
        let covered =
            store.covered_story_ids(&SourceId::new(SOURCE), &TargetWindow::new(WINDOW))?;
        assert_eq!(
            covered,
            std::collections::BTreeSet::from([story_hex(SOURCE, STORY)])
        );
        Ok(())
    }

    const YESTERDAY: &str = "2026-11-09";

    fn document_request(source: &str, window: &str) -> Request {
        Request {
            target_window: TargetWindow::new(window),
            phase: RequestPhase::Document,
            ..request_from(source)
        }
    }

    /// A Document attempt opened under the story `source_item_id` names, the way the driver
    /// opens one; the caller closes it, abandons it or leaves it in flight.
    fn document_slot(
        store: &mut Committer,
        (source, window): (&str, &str),
        source_item_id: &str,
        ordinal: u32,
    ) -> Result<AttemptSlot, Box<dyn std::error::Error>> {
        let story = story_id(source, source_item_id).map_err(|failure| failure.to_string())?;
        Ok(news_provider::open_slot(
            store,
            &document_request(source, window),
            Some(&story),
            None,
            &RunId::new(RUN),
            ordinal,
            at(1),
        )?)
    }

    /// A Document attempt closed under `verdict` and recorded with no item.
    fn a_document_closed(
        store: &mut Committer,
        at_window: (&str, &str),
        source_item_id: &str,
        ordinal: u32,
        verdict: Verdict,
    ) -> TestResult {
        let story = (source_item_id, ordinal);
        a_document_answered(store, at_window, story, verdict, Some(STATUS_OK))
    }

    /// As [`a_document_closed`], answered with `status`, or with a transport error for `None`.
    fn a_document_answered(
        store: &mut Committer,
        at_window: (&str, &str),
        story: (&str, u32),
        verdict: Verdict,
        status: Option<u16>,
    ) -> TestResult {
        a_document_counted(store, at_window, story, (verdict, status), 0)
    }

    /// As [`a_document_answered`], decided with `listing_unusable` unusable rows of the index row.
    fn a_document_counted(
        store: &mut Committer,
        at_window: (&str, &str),
        (source_item_id, ordinal): (&str, u32),
        (verdict, status): (Verdict, Option<u16>),
        listing_unusable: u32,
    ) -> TestResult {
        let slot = document_slot(store, at_window, source_item_id, ordinal)?;
        let attempt = slot.attempt_id().clone();
        let answer = match status {
            Some(status) => Ok(RawResponse::new(
                attempt,
                status,
                PAYLOAD.to_vec(),
                at(2),
                at(3),
            )),
            None => Err(TransportError::new(attempt, at(2), at(3), String::new())),
        };
        let outcome = Outcome::decide(
            &verdict,
            Counts {
                vendor_rows: 0,
                listing_unusable,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&TRAILING_OK),
        );
        let closed = slot.close(store, outcome, &answer, at(4))?;
        store.record(closed, None, &[], at(5))?;
        Ok(())
    }

    fn story_of_row(store: &Committer, attempt: &str) -> Result<Option<String>, StoreError> {
        Ok(store.db.query_row(
            "SELECT story_id FROM attempts WHERE attempt_id = ?1",
            params![attempt],
            |row| row.get(0),
        )?)
    }

    /// Section 11.1, `attempts.story_id`: written at open from the story the driver named.
    /// Mutation 2026-11-15, `commit_opened` binding NULL for it: red.
    #[test]
    fn the_opened_row_carries_the_story_the_driver_named_and_an_index_row_none() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let document = document_slot(&mut store, (SOURCE, WINDOW), STORY, 0)?;
        let index = opened(&mut store, &request(), &RunId::new(RUN), 1, at(1))?;
        let named = (
            story_of_row(&store, document.attempt_id().hex())?,
            story_of_row(&store, index.attempt_id().hex())?,
        );
        drop((document, index));
        assert_eq!(named, (Some(story_hex(SOURCE, STORY)), None));
        Ok(())
    }

    /// One row per state of section 11.1's held table; only the first four are held. The item's
    /// attempt names no story, so the items arm alone holds it. Mutations 2026-11-15: the verdict
    /// arm dropped, red; `transient_failure` admitted, red.
    #[test]
    fn held_story_ids_names_each_state_the_held_table_holds_and_no_other() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let here = (SOURCE, WINDOW);
        let committed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(committed, None, &[row(&store, &spec(STORY))?], at(5))?;
        a_document_closed(&mut store, here, "usable, no item", 1, Verdict::Usable)?;
        a_document_closed(&mut store, here, "empty", 2, Verdict::Empty)?;
        a_document_closed(&mut store, here, "permanent", 3, Verdict::PermanentFailure)?;
        a_document_closed(&mut store, here, "transient", 4, Verdict::TransientFailure)?;
        let swept = document_slot(&mut store, here, "swept", 5)?;
        let swept_id = swept.attempt_id().clone();
        drop(swept);
        let closed = abandon(&mut store, swept_id, at(9), &RunId::new(SWEEPING_RUN))?;
        store.record(closed, None, &[], at(10))?;
        let in_flight = document_slot(&mut store, here, "in flight", 6)?;
        drop(in_flight);
        let held = store.held_story_ids(&SourceId::new(SOURCE), LIMIT_NOW)?;
        assert_eq!(
            held,
            [STORY, "usable, no item", "empty", "permanent"]
                .map(|story| story_hex(SOURCE, story))
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
        Ok(())
    }

    /// Section 11.1, owner decision of 2026-11-15: a permanent failure answered with a 3xx holds
    /// nothing, any other status or none at all holds. Mutations 2026-11-15: the 3xx exclusion
    /// dropped, red; its `COALESCE` dropped, red; either bound moved in by one, red.
    #[test]
    fn a_permanent_document_answered_with_a_redirect_holds_nothing_and_one_with_no_status_holds(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let here = (SOURCE, WINDOW);
        let answers = [
            ("300", Some(300)),
            ("301", Some(301)),
            ("399", Some(399)),
            ("400", Some(400)),
            ("404", Some(404)),
            ("no status", None),
        ];
        for ((story, status), ordinal) in answers.into_iter().zip(0..) {
            let failed = Verdict::PermanentFailure;
            a_document_answered(&mut store, here, (story, ordinal), failed, status)?;
        }
        a_document_closed(&mut store, here, "usable", 6, Verdict::Usable)?;
        let held = store.held_story_ids(&SourceId::new(SOURCE), LIMIT_NOW)?;
        assert_eq!(
            held,
            ["400", "404", "no status", "usable"]
                .map(|story| story_hex(SOURCE, story))
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
        Ok(())
    }

    /// The body limit in force for the held read's tests: only its relation to a cut's length
    /// matters, and a body of exactly the limit is read whole (`news_provider::wire::read_up_to`).
    const LIMIT_NOW: u64 = 1_024;
    const STATUS_NOT_FOUND: u16 = 404;

    /// A status, the body answered with it, and whether that body is stored cut.
    type Failed<'body> = (u16, &'body [u8], bool);

    /// A Document attempt under (SOURCE, WINDOW) closed `permanent_failure` with `status`, its
    /// `body` linked as its payload and marked cut when `truncated`.
    fn a_document_failed_with_body(
        store: &mut Committer,
        (source_item_id, ordinal): (&str, u32),
        (status, body, truncated): Failed,
    ) -> TestResult {
        let slot = document_slot(store, (SOURCE, WINDOW), source_item_id, ordinal)?;
        let attempt = slot.attempt_id().clone();
        let answer = Ok(RawResponse::new(
            attempt,
            status,
            body.to_vec(),
            at(2),
            at(3),
        ));
        let outcome = Outcome::decide(
            &Verdict::PermanentFailure,
            Counts {
                vendor_rows: 0,
                listing_unusable: 0,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&TRAILING_OK),
        );
        let closed = slot.close(store, outcome, &answer, at(4))?;
        let raw = store.put_blob(body)?;
        let payload = Payload {
            truncated,
            ..a_payload(&raw)
        };
        store.record(closed, Some(&payload), &[], at(5))?;
        Ok(())
    }

    /// Section 11.1, owner decision of 2026-11-20: a permanent failure stored cut holds its story
    /// while the limit in force is at most the cut's length, and nothing once a larger one is; a
    /// whole body holds at any length. Mutations 2026-11-20 in §8 row R23.
    #[test]
    fn a_cut_body_is_held_until_a_limit_above_its_length_is_in_force() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let limit = usize::try_from(LIMIT_NOW)?;
        let at_the_limit = vec![b'x'; limit];
        let at_half = vec![b'y'; limit / 2];
        let bodies: [(&str, Failed); 3] = [
            ("cut at the limit", (STATUS_OK, &at_the_limit, true)),
            ("cut at half", (STATUS_OK, &at_half, true)),
            ("whole, 404", (STATUS_NOT_FOUND, b"gone", false)),
        ];
        for ((story, failed), ordinal) in bodies.into_iter().zip(0..) {
            a_document_failed_with_body(&mut store, (story, ordinal), failed)?;
        }
        let source = SourceId::new(SOURCE);
        let named = |stories: &[&str]| -> std::collections::BTreeSet<String> {
            stories
                .iter()
                .map(|story| story_hex(SOURCE, story))
                .collect()
        };
        assert_eq!(
            (
                store.held_story_ids(&source, LIMIT_NOW)?,
                store.held_story_ids(&source, LIMIT_NOW / 2)?
            ),
            (
                named(&["cut at the limit", "whole, 404"]),
                named(&["cut at the limit", "cut at half", "whole, 404"])
            )
        );
        Ok(())
    }

    /// Section 11.1, owner decision of 2026-11-15: a usable document with an unusable row the
    /// index row decided holds nothing; a page-decided one (count 0) and a row closed before
    /// user_version 4 (count NULL) hold. Mutations 2026-11-15 are in §11.1 (the held read).
    #[test]
    fn a_usable_document_with_a_listing_unusable_row_holds_nothing_and_a_v3_or_page_one_holds(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let here = (SOURCE, WINDOW);
        let usable = (Verdict::Usable, Some(STATUS_OK));
        let counted = [
            ("usable, listing unusable", 1),
            ("usable, listing count NULL", 1),
            ("usable, page unusable", 0),
        ];
        for ((story, listing_unusable), ordinal) in counted.into_iter().zip(0..) {
            a_document_counted(&mut store, here, (story, ordinal), usable, listing_unusable)?;
        }
        store.db.execute(
            "UPDATE attempts SET listing_unusable = NULL WHERE story_id = ?1",
            params![story_hex(SOURCE, "usable, listing count NULL")],
        )?;
        let held = store.held_story_ids(&SourceId::new(SOURCE), LIMIT_NOW)?;
        assert_eq!(
            held,
            ["usable, listing count NULL", "usable, page unusable"]
                .map(|story| story_hex(SOURCE, story))
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
        Ok(())
    }

    /// An index attempt under (source, window), naming no story, that commits `spec`'s item: the
    /// items arm of the held read is then the only one that can hold it.
    fn an_item_committed_under(
        store: &mut Committer,
        (source, window): (&str, &str),
        ordinal: u32,
        spec: &Spec,
    ) -> TestResult {
        let request = Request {
            target_window: TargetWindow::new(window),
            ..request_from(source)
        };
        let slot = opened(store, &request, &RunId::new(RUN), ordinal, at(1))?;
        let answer = RawResponse::new(
            slot.attempt_id().clone(),
            STATUS_OK,
            PAYLOAD.to_vec(),
            at(2),
            at(3),
        );
        let outcome = Outcome::decide(
            &Verdict::Usable,
            Counts {
                vendor_rows: VENDOR_ROWS,
                listing_unusable: 0,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&TRAILING_OK),
        );
        let closed = slot.close(store, outcome, &Ok(answer), at(4))?;
        store.record(closed, None, &[row(store, spec)?], at(5))?;
        Ok(())
    }

    /// Held is keyed on (source, story) over every target window, never the run's window alone:
    /// each arm holds one story under yesterday only, and today is the latest window. Mutations
    /// 2026-11-15: either arm filtered to the latest window, red; either arm's source dropped, red.
    #[test]
    fn held_story_ids_spans_every_target_window_and_one_source_only() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let (yesterday, today) = ((SOURCE, YESTERDAY), (SOURCE, WINDOW));
        an_item_committed_under(&mut store, yesterday, 0, &spec(STORY))?;
        let failed = Verdict::PermanentFailure;
        a_document_closed(&mut store, yesterday, "yesterday", 1, failed)?;
        a_document_closed(&mut store, today, "today", 2, failed)?;
        let elsewhere = Spec {
            source: OTHER_SOURCE,
            ..spec("elsewhere, committed")
        };
        an_item_committed_under(&mut store, (OTHER_SOURCE, YESTERDAY), 3, &elsewhere)?;
        a_document_closed(
            &mut store,
            (OTHER_SOURCE, YESTERDAY),
            "elsewhere",
            4,
            failed,
        )?;
        let held = store.held_story_ids(&SourceId::new(SOURCE), LIMIT_NOW)?;
        assert_eq!(
            held,
            [STORY, "yesterday", "today"]
                .map(|story| story_hex(SOURCE, story))
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
        );
        Ok(())
    }

    /// Parameters the guard below lets through, each with why it is no row cap and no slice.
    const NOT_A_ROW_CAP_OR_SLICE: [&str; 2] = [
        // A byte length compared with a stored cut's `blobs.bytes` (section 11.1).
        "body_limit: u64",
        // The partition key, matched by equality: the day a request targets, not a run of rows.
        "target: &TargetWindow",
    ];

    /// Each top-level parameter of the `(...)` that opens `signature`, trimmed.
    fn parameters(signature: &str) -> Vec<String> {
        let (mut depth, mut current, mut found) = (0_i32, String::new(), Vec::new());
        for character in signature.chars().skip_while(|c| *c != '(') {
            match character {
                '(' | '<' | '[' => depth += 1,
                ')' | '>' | ']' => depth -= 1,
                _ => {}
            }
            if (character == ',' && depth == 1) || depth == 0 {
                found.push(current.trim().trim_start_matches('(').trim().to_owned());
                current.clear();
            } else {
                current.push(character);
            }
            if depth == 0 {
                break;
            }
        }
        found.retain(|parameter| !parameter.is_empty());
        found
    }

    /// The store never takes a row count or a slice; the caller slices and states how (731a027,
    /// `ok_vendor_rows`). Checks each `pub fn` parameter's name and type, lowercased, not fn
    /// names or return types. Mutations 2026-11-20 in §8 row R23.
    #[test]
    fn no_public_store_fn_takes_a_row_cap_or_a_slice_parameter() {
        let marker = format!("#[cfg({})]", "test");
        let production = include_str!("store.rs")
            .split(&marker)
            .next()
            .unwrap_or_default()
            .to_owned();
        let mut carrying: Vec<String> = Vec::new();
        for item in production.split("pub fn ").skip(1) {
            let signature = item.split('{').next().unwrap_or_default();
            for parameter in parameters(signature) {
                let lowered = parameter.to_lowercase();
                let named = lowered.contains("limit") || lowered.contains("window");
                if named && !NOT_A_ROW_CAP_OR_SLICE.contains(&parameter.as_str()) {
                    carrying.push(parameter);
                }
            }
        }
        assert_eq!(carrying, Vec::<String>::new());
    }

    #[test]
    fn a_reserved_seq_range_is_never_reused_after_its_transaction_rolls_back() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let doomed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let mut duplicated = rows(&store, 1)?;
        duplicated.extend_from_slice(&duplicated.clone());
        let refused = store.record(doomed, None, &duplicated, at(5));
        assert!(refused.is_err(), "{refused:?}");
        let next = closed_attempt(&mut store, 1, Verdict::Usable)?;
        let committed = store.record(next, None, &rows(&store, 1)?, at(6))?;
        assert_eq!(committed.seq_lo, Some(3));
        Ok(())
    }

    #[test]
    fn a_receipt_for_an_attempt_this_store_never_opened_is_refused_rather_than_committed(
    ) -> TestResult {
        let elsewhere = TempDir::new()?;
        let here = TempDir::new()?;
        let mut other_store = open(&elsewhere)?;
        let closed = closed_attempt(&mut other_store, 0, Verdict::Usable)?;
        let mut store = open(&here)?;
        let refused = store.record(closed, None, &[], at(5));
        assert!(
            matches!(refused, Err(StoreError::AttemptNotOpened { .. })),
            "{refused:?}"
        );
        Ok(())
    }

    #[test]
    fn an_item_row_naming_an_attempt_the_ledger_has_no_row_for_is_refused() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let stored = rows(&store, 1)?;
        store.record(closed, None, &stored, at(5))?;
        let behind_the_door = store.db.execute(
            "INSERT INTO items (seq, item_id, story_id, attempt_id, valid_at, observed_at,
                 valid_disputed, raw_blob, committed_at)
             VALUES (99, 'an item with no attempt', 'a story', 'no such attempt', ?2, ?2, 0,
                 ?1, ?2)",
            params![stored[0].raw_blob.hex(), "1970-01-01T00:00:05.000000Z"],
        );
        assert!(
            behind_the_door
                .as_ref()
                .err()
                .map(ToString::to_string)
                .unwrap_or_default()
                .contains("FOREIGN KEY"),
            "{behind_the_door:?}"
        );
        Ok(())
    }

    /// The seam of architecture.md section 12.8 step 3: `Debug` carries the variant's name and
    /// fields, `Display` the text a caller prints. Mutations 2026-11-25, each red here:
    /// `BlobError::BlobAltered`'s text changed; `From` mapping `BlobAltered` to `Io`.
    #[test]
    fn a_blob_failure_becomes_the_store_failure_of_the_same_name_fields_and_text() {
        use vault_core::BlobError;
        let hex = || "ab".repeat(32);
        let failures = [
            BlobError::BlobAbsent { digest: hex() },
            BlobError::BlobAltered {
                digest: hex(),
                found: "cd".repeat(32),
            },
            BlobError::BlobUndecodable {
                digest: hex(),
                why: "the header is cut short".to_owned(),
            },
            BlobError::BlobStray {
                path: "blobs/sha256/00/00/notes.txt".into(),
            },
            BlobError::DictionaryAbsent { dictionary: hex() },
            BlobError::DictionaryAltered {
                dictionary: hex(),
                found: "cd".repeat(32),
            },
            BlobError::Io(std::io::Error::other("the disk is full")),
        ];
        for failure in failures {
            let (shown, text) = (format!("{failure:?}"), failure.to_string());
            let kept = StoreError::from(failure);
            assert_eq!((format!("{kept:?}"), kept.to_string()), (shown, text));
        }
    }

    /// The seam of architecture.md section 12.8 step 4, as the blob seam above.
    #[test]
    fn a_lease_failure_becomes_the_store_failure_of_the_same_name_fields_and_text() {
        use vault_core::LeaseError;
        let failures = [
            LeaseError::LeaseHeld("a/store/LOCK".into()),
            LeaseError::Io(std::io::Error::other("the mount is gone")),
        ];
        for failure in failures {
            let (shown, text) = (format!("{failure:?}"), failure.to_string());
            let kept = StoreError::from(failure);
            assert_eq!((format!("{kept:?}"), kept.to_string()), (shown, text));
        }
    }

    #[test]
    fn an_item_row_naming_a_blob_that_is_not_on_disk_is_refused_rather_than_indexed() -> TestResult
    {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let stored = rows(&store, 1)?;
        fs::remove_file(store.blobs.path_of(&stored[0].raw_blob))?;
        let refused = store.record(closed, None, &stored, at(5));
        assert!(
            matches!(refused, Err(StoreError::BlobAbsent { .. })),
            "{refused:?}"
        );
        Ok(())
    }

    #[test]
    fn a_second_put_of_the_same_payload_keeps_the_standing_file_rather_than_rewriting_it(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let store = open(&temp)?;
        let first = store.put_blob(PAYLOAD)?;
        let before = fs::metadata(store.blobs.path_of(&first))?.ino();
        let second = store.put_blob(PAYLOAD)?;
        let after = fs::metadata(store.blobs.path_of(&second))?.ino();
        assert_eq!((first, before), (second, after));
        Ok(())
    }

    /// `vendor_rows` comes from the outcome and `items_new` from the store's own count, so the
    /// stored 1 against `decide`'s 7 is also what says which of the two is the writer.
    #[test]
    fn the_two_counts_land_in_their_own_columns_rather_than_swapped() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(closed, None, &rows(&store, 1)?, at(5))?;
        let stored: (u32, u32) =
            store
                .db
                .query_row("SELECT vendor_rows, items_new FROM attempts", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
        assert_eq!(stored, (VENDOR_ROWS, 1));
        Ok(())
    }

    #[test]
    fn the_same_story_in_three_commits_keeps_the_first_observation_and_writes_items_new_zero(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let acts = three_act_revert(&mut store)?;
        let mut counted = Vec::new();
        for act in &acts {
            counted.push(items_new_of(&store, &act.attempt_id)?);
        }
        assert_eq!(counted, vec![Some(1), Some(0), Some(0)]);
        assert_eq!(
            first_observed(&store.db, &story_hex(SOURCE, STORY))?,
            Some(stamped(OBSERVED_AT))
        );
        Ok(())
    }

    #[test]
    fn an_earlier_observation_arriving_later_replaces_the_kept_one_and_is_counted() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let first = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(first, None, &[row(&store, &spec(STORY))?], at(5))?;
        let backfilled = closed_attempt(&mut store, 1, Verdict::Usable)?;
        let earlier = row(
            &store,
            &Spec {
                title: CORRECTED_TITLE,
                observed: OBSERVED_EARLIER,
                ..spec(STORY)
            },
        )?;
        let committed = store.record(backfilled, None, &[earlier], at(6))?;
        assert_eq!(items_new_of(&store, &committed.attempt_id)?, Some(1));
        assert_eq!(
            first_observed(&store.db, &story_hex(SOURCE, STORY))?,
            Some(stamped(OBSERVED_EARLIER))
        );
        Ok(())
    }

    #[test]
    fn a_re_stamped_publication_time_yields_two_items_under_one_story_id() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        commit_a_re_stamp(&mut store)?;
        let stored: (i64, i64) = store.db.query_row(
            "SELECT COUNT(*), COUNT(DISTINCT story_id) FROM items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(stored, (2, 1));
        Ok(())
    }

    /// The disputed flag is set on the ARRIVING row, which is what leaves the earlier twin
    /// untouched. No materiality threshold: a different value is a disagreement, because this
    /// project has no measurement that would say how far apart "materially" is.
    #[test]
    fn a_disputed_publication_time_is_marked_on_the_arriving_row_with_the_earlier_twins_value(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        commit_a_re_stamp(&mut store)?;
        assert_eq!(
            disputes(&store)?,
            vec![(0, None), (1, Some(stamped(VALID_AT)))],
            "the earlier twin keeps no flag and the arriving row carries its time"
        );
        Ok(())
    }

    #[test]
    fn the_first_row_is_byte_identical_after_the_second_arrives() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let first = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(first, None, &[row(&store, &spec(STORY))?], at(5))?;
        let before = row_text(&store, 1)?;
        let re_stamped = closed_attempt(&mut store, 1, Verdict::Usable)?;
        let twin = row(
            &store,
            &Spec {
                valid: RE_STAMPED_AT,
                observed: OBSERVED_LATER,
                ..spec(STORY)
            },
        )?;
        store.record(re_stamped, None, &[twin], at(6))?;
        assert_eq!(row_text(&store, 1)?, before);
        Ok(())
    }

    #[test]
    fn an_a_then_b_then_a_revert_yields_three_items_two_blobs_and_three_attempts() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        three_act_revert(&mut store)?;
        let reverted: i64 = store.db.query_row(
            "SELECT COUNT(*) FROM items WHERE item_id = (SELECT item_id FROM items WHERE seq = 1)",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(
            (
                count(&store, "items")?,
                count(&store, "blobs")?,
                count(&store, "attempts")?,
                reverted
            ),
            (3, 2, 3, 2),
            "a uniqueness index on the content digest files nothing on the third act"
        );
        Ok(())
    }

    #[test]
    fn two_sources_carrying_one_url_share_a_doc_id_and_keep_their_own_story_ids() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let ours = closed_attempt_from(&mut store, SOURCE, 0, Verdict::Usable)?;
        store.record(ours, None, &[row(&store, &spec(STORY))?], at(5))?;
        let theirs = closed_attempt_from(&mut store, OTHER_SOURCE, 1, Verdict::Usable)?;
        let sibling = row(
            &store,
            &Spec {
                source: OTHER_SOURCE,
                observed: OBSERVED_LATER,
                ..spec(STORY)
            },
        )?;
        let committed = store.record(theirs, None, &[sibling], at(6))?;
        let stored: (i64, i64, i64) = store.db.query_row(
            "SELECT COUNT(*), COUNT(DISTINCT doc_id), COUNT(DISTINCT story_id) FROM items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!(
            (stored, items_new_of(&store, &committed.attempt_id)?),
            ((2, 1, 2), Some(1))
        );
        Ok(())
    }

    #[test]
    fn an_observation_preceding_its_publication_is_stored_undated_with_its_raw_blob() -> TestResult
    {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let inverted = row(
            &store,
            &Spec {
                observed: OBSERVED_BEFORE_PUBLICATION,
                ..spec(STORY)
            },
        )?;
        let blob = inverted.raw_blob.hex().to_owned();
        store.record(closed, None, &[inverted], at(5))?;
        let stored: (Option<String>, Option<String>, String, String) = store.db.query_row(
            "SELECT valid_at, valid_refused, observed_at, raw_blob FROM items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        assert_eq!(
            stored,
            (
                None,
                Some(stamped(VALID_AT)),
                stamped(OBSERVED_BEFORE_PUBLICATION),
                blob
            )
        );
        Ok(())
    }

    /// The fatal defect this pair of columns exists to remove: a day-precision publication value
    /// folded into a midnight instant was `visible_at` TRUE at 02:00, 06:00 and 14:59:59 on its
    /// own publication day, 13 h of admitted lookahead, measured 2026-11-12 against the
    /// predecessor's unmodified reader over 273 of 13,074 rows stamped exactly 00:00:00Z.
    #[test]
    fn a_day_precision_publication_value_is_stored_as_a_day_and_never_as_a_fabricated_midnight(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let mut dated = row(&store, &spec(STORY))?;
        dated.valid = Published::On {
            day: A_PUBLICATION_DAY.parse()?,
            tz: NEW_YORK,
        };
        store.record(closed, None, &[dated], at(5))?;
        let stored: (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = store.db.query_row(
            "SELECT valid_at, valid_day, valid_tz, valid_refused FROM items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        assert_eq!(
            stored,
            (
                None,
                Some(A_PUBLICATION_DAY.to_owned()),
                Some(NEW_YORK.to_owned()),
                None
            )
        );
        Ok(())
    }

    /// The partition label has to be a true statement about the rows under it (decision D3), and
    /// a day-dated row has no instant for the label to be read out of.
    #[test]
    fn a_day_dated_row_is_partitioned_under_the_day_it_names() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let mut dated = row(&store, &spec(STORY))?;
        dated.valid = Published::On {
            day: A_PUBLICATION_DAY.parse()?,
            tz: NEW_YORK,
        };
        store.record(closed, None, &[dated], at(5))?;
        let partitions: Vec<String> = store
            .unpublished_rows()?
            .into_iter()
            .map(|row| row.valid_date)
            .collect();
        assert_eq!(partitions, vec![A_PUBLICATION_DAY.to_owned()]);
        Ok(())
    }

    /// An item with no publication value has no identity to take over it, which is why its
    /// producer files it as an unusable row. The door refuses one rather than inventing a value
    /// for the column the schema requires.
    #[test]
    fn an_item_offering_no_publication_value_is_refused_rather_than_stored_with_an_invented_one(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let mut undated = row(&store, &spec(STORY))?;
        undated.valid = Published::Unknown;
        let refused = store.record(closed, None, &[undated], at(5));
        assert!(
            matches!(refused, Err(StoreError::ItemHasNoPublicationValue { .. })),
            "{refused:?}"
        );
        assert_eq!(count(&store, "items")?, 0);
        Ok(())
    }

    #[test]
    fn a_minute_precision_value_is_stored_as_a_minute_and_never_as_an_instant() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(closed, None, &[minute_row(&store, &minute_spec())?], at(5))?;
        let stored: (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = store.db.query_row(
            "SELECT valid_at, valid_minute, valid_day, valid_refused FROM items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        assert_eq!(
            stored,
            (None, Some(stamped(A_PUBLICATION_MINUTE)), None, None)
        );
        Ok(())
    }

    /// The exactly-one CHECK names the minute column: written past `record`, a row carrying both
    /// a minute and an instant is refused by the table itself.
    #[test]
    fn a_row_holding_a_minute_and_an_instant_is_refused_by_the_schema() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(closed, None, &[row(&store, &spec(STORY))?], at(5))?;
        let both = store.db.execute(
            INSERTED_BY_HAND,
            params![
                stamped(A_PUBLICATION_MINUTE),
                stamped(A_PUBLICATION_MINUTE),
                stamped(OBSERVED_AT),
                ValidSource::VendorPublished.name()
            ],
        );
        assert!(both.is_err(), "{both:?}");
        assert_eq!(count(&store, "items")?, 1);
        Ok(())
    }

    /// The CHECK `snapshot_contract::visible_at` relies on to answer `Ok(false)` only for a refused
    /// row (§8 row R13). Mutation 2026-11-22, `= 1` made `<= 1` in `MIGRATIONS[0]`: red.
    #[test]
    fn a_row_with_no_publication_value_and_no_refusal_is_refused_by_the_schema() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(closed, None, &[row(&store, &spec(STORY))?], at(5))?;
        let neither = store.db.execute(
            INSERTED_BY_HAND,
            params![
                Option::<String>::None,
                Option::<String>::None,
                stamped(OBSERVED_AT),
                ValidSource::VendorPublished.name()
            ],
        );
        assert!(neither.is_err(), "{neither:?}");
        assert_eq!(count(&store, "items")?, 1);
        Ok(())
    }

    #[test]
    fn a_valid_source_no_variant_names_is_refused_by_the_schema() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(closed, None, &[row(&store, &spec(STORY))?], at(5))?;
        let named = |source: &str| {
            store.db.execute(
                INSERTED_BY_HAND,
                params![
                    Option::<String>::None,
                    stamped(A_PUBLICATION_MINUTE),
                    stamped(OBSERVED_AT),
                    source
                ],
            )
        };
        assert!(named("guessed").is_err());
        assert_eq!(named(ValidSource::OurExtraction.name())?, 1);
        Ok(())
    }

    /// R15 within the minute column. Across precisions (minute against instant or day) nothing is
    /// compared, which §8 row R15 records as unguarded.
    #[test]
    fn a_re_stamped_minute_is_disputed_on_the_arriving_row_with_the_earlier_minute() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let first = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(first, None, &[minute_row(&store, &minute_spec())?], at(5))?;
        let second = closed_attempt(&mut store, 1, Verdict::Usable)?;
        let twin = minute_row(
            &store,
            &Spec {
                valid: A_LATER_PUBLICATION_MINUTE,
                observed: OBSERVED_LATER,
                ..spec(STORY)
            },
        )?;
        store.record(second, None, &[twin], at(6))?;
        assert_eq!(
            disputes(&store)?,
            vec![(0, None), (1, Some(stamped(A_PUBLICATION_MINUTE)))]
        );
        Ok(())
    }

    /// The ledger's publication clock: a minute is not fresh news until it has closed, and is
    /// then reported as the stored minute and not as an instant inside it.
    #[test]
    fn a_minute_is_not_the_newest_publication_until_its_minute_has_closed() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let read_inside = Spec {
            observed: A_PUBLICATION_MINUTE,
            ..minute_spec()
        };
        store.record(closed, None, &[minute_row(&store, &read_inside)?], at(5))?;
        assert_eq!(
            [
                INSIDE_THAT_MINUTE,
                ONE_MICROSECOND_BEFORE_THAT_MINUTE_CLOSES,
                THAT_MINUTE_CLOSES
            ]
            .map(|at| newest_visible_publication(&store.db, at).ok().flatten()),
            [None, None, Some(stamped(A_PUBLICATION_MINUTE))]
        );
        Ok(())
    }

    /// The observation half: mutation 2026-11-15 dropped `AND observed_at <= ?1` from the minute
    /// branch and nothing was red, because the test above observes at the minute's start.
    #[test]
    fn a_minute_fetched_after_it_closed_is_not_the_newest_publication_before_the_fetch(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let read_later = Spec {
            observed: OBSERVED_LATER,
            ..minute_spec()
        };
        store.record(closed, None, &[minute_row(&store, &read_later)?], at(400))?;
        assert_eq!(
            (
                newest_visible_publication(&store.db, THAT_MINUTE_CLOSES)?,
                newest_visible_publication(&store.db, &stamped(OBSERVED_LATER))?
            ),
            (None, Some(stamped(A_PUBLICATION_MINUTE)))
        );
        Ok(())
    }

    /// A1.12: the stored column and the digested value must be the same number, or two
    /// implementations of the canonical form disagree over a row neither can be wrong about.
    #[test]
    fn a_stored_instant_keeps_the_microsecond_the_item_id_digests() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let closed = closed_attempt(&mut store, 0, Verdict::Usable)?;
        let precise = row(
            &store,
            &Spec {
                valid: VALID_AT_PAST_THE_SECOND,
                ..spec(STORY)
            },
        )?;
        store.record(closed, None, &[precise], at(5))?;
        let stored: String = store
            .db
            .query_row("SELECT valid_at FROM items", [], |row| row.get(0))?;
        assert_eq!(stored, "1970-01-01T00:01:40.123456Z");
        Ok(())
    }

    #[test]
    fn a_receipt_closed_against_another_sink_is_refused_rather_than_filing_items_under_it(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let slot = opened(&mut store, &request(), &RunId::new(RUN), 0, at(1))?;
        let answer = RawResponse::new(
            slot.attempt_id().clone(),
            STATUS_OK,
            PAYLOAD.to_vec(),
            at(2),
            at(3),
        );
        let outcome = Outcome::decide(
            &Verdict::Usable,
            Counts {
                vendor_rows: VENDOR_ROWS,
                listing_unusable: 0,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&TRAILING_OK),
        );
        let closed = slot.close(&mut Elsewhere, outcome, &Ok(answer), at(4))?;
        let stored = rows(&store, 3)?;
        let refused = store.record(closed, None, &stored, at(5));
        assert!(
            matches!(refused, Err(StoreError::AttemptNotClosed { .. })),
            "{refused:?}"
        );
        assert_eq!(count(&store, "items")?, 0);
        Ok(())
    }

    #[test]
    fn the_baseline_counts_decide_reads_are_this_sources_own_ok_attempts_and_not_its_failures(
    ) -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let usable = closed_attempt(&mut store, 0, Verdict::Usable)?;
        store.record(usable, None, &[], at(5))?;
        let failed = closed_attempt(&mut store, 1, Verdict::PermanentFailure)?;
        store.record(failed, None, &[], at(6))?;
        let theirs = closed_attempt_from(&mut store, OTHER_SOURCE, 2, Verdict::Usable)?;
        store.record(theirs, None, &[], at(7))?;
        assert_eq!(
            store.ok_vendor_rows(&SourceId::new(SOURCE))?,
            vec![VENDOR_ROWS]
        );
        Ok(())
    }

    #[test]
    fn an_abandoned_attempt_records_its_interrupted_outcome_and_no_items() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let slot = opened(&mut store, &request(), &RunId::new(RUN), 0, at(1))?;
        let in_flight = slot.attempt_id().clone();
        drop(slot);
        let closed = abandon(&mut store, in_flight, at(9), &RunId::new(SWEEPING_RUN))?;
        let committed = store.record(closed, None, &[], at(10))?;
        assert_eq!(
            (committed.items_committed, outcome_column(&store)?),
            (0, "interrupted".to_owned())
        );
        Ok(())
    }

    /// `abandon` writes a `Finalised` event, so the door accepted item rows under an attempt the
    /// sweep gave up on - found by review 2026-11-13. Those rows would carry archive content
    /// under an attempt whose counts, baseline and outcome nobody measured.
    #[test]
    fn an_abandoned_attempt_may_not_carry_items_even_though_it_was_closed() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let slot = opened(&mut store, &request(), &RunId::new(RUN), 0, at(1))?;
        let in_flight = slot.attempt_id().clone();
        drop(slot);
        let closed = abandon(&mut store, in_flight, at(9), &RunId::new(SWEEPING_RUN))?;
        let offered = rows(&store, 2)?;
        let refused = store.record(closed, None, &offered, at(10));
        assert!(
            matches!(refused, Err(StoreError::ItemsUnderAbandonedAttempt { .. })),
            "{refused:?}"
        );
        Ok(())
    }

    fn attempts_written(store: &Committer) -> Result<i64, rusqlite::Error> {
        store
            .db
            .query_row("SELECT COUNT(*) FROM attempts", [], |row| row.get(0))
    }

    /// The store's own refusal, told by its text: a failed `INSERT` is the same variant.
    fn undescribed(opened: &Result<AttemptSlot, LedgerError>) -> bool {
        matches!(
            opened,
            Err(LedgerError::WriteFailed { event: "opened", detail }) if detail == UNDESCRIBED
        )
    }

    /// Section 13.7, PR 2: the news part of a row reaches the store with its request, through
    /// `open_slot`. A slot opened on the store directly is refused and writes nothing, before a
    /// described open and after one.
    #[test]
    fn an_opened_event_the_store_was_not_told_about_is_refused_and_writes_no_row() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let run = RunId::new(RUN);
        let before = AttemptSlot::open(&mut store, &request().wire(), &run, 0, at(1));
        let after_refusal = attempts_written(&store)?;
        let _described = opened(&mut store, &request(), &run, 1, at(1))?;
        let after = AttemptSlot::open(&mut store, &request().wire(), &run, 2, at(1));
        assert_eq!(
            (
                undescribed(&before),
                after_refusal,
                undescribed(&after),
                attempts_written(&store)?
            ),
            (true, 0, true, 1),
            "{before:?} {after:?}"
        );
        Ok(())
    }

    /// An open that fails before its write (a run id with no canonical form) leaves its
    /// description for no later `Opened`.
    #[test]
    fn a_description_whose_open_failed_before_its_write_describes_no_later_opened() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        let unnameable = RunId::new(format!("{RUN}\u{1f}"));
        let failed = opened(&mut store, &request(), &unnameable, 0, at(1));
        let later = AttemptSlot::open(&mut store, &request().wire(), &RunId::new(RUN), 1, at(1));
        assert_eq!(
            (
                matches!(failed, Err(LedgerError::Identity(_))),
                undescribed(&later),
                attempts_written(&store)?
            ),
            (true, true, 0),
            "{failed:?} {later:?}"
        );
        Ok(())
    }

    #[test]
    fn a_ledger_write_the_store_refuses_reaches_the_caller_as_a_named_error() -> TestResult {
        let temp = TempDir::new()?;
        let mut store = open(&temp)?;
        store
            .db
            .execute_batch("DROP TABLE items; DROP TABLE attempts;")?;
        let refused = opened(&mut store, &request(), &RunId::new(RUN), 0, at(1));
        assert!(
            matches!(
                refused,
                Err(LedgerError::WriteFailed {
                    event: "opened",
                    ..
                })
            ),
            "{refused:?}"
        );
        Ok(())
    }

    /// `PRAGMA temp_store` reads 2 for MEMORY, 0 for the build's default and 1 for FILE.
    const TEMP_STORE_MEMORY: i64 = 2;

    fn temp_store(db: &Connection) -> rusqlite::Result<i64> {
        db.query_row("PRAGMA temp_store", [], |row| row.get(0))
    }

    /// Section 8 row T1: a writer's connection, a reader's, the robots reader's and the one held
    /// in memory.
    #[test]
    fn every_connection_the_store_opens_keeps_its_temporary_data_in_memory() -> TestResult {
        let temp = TempDir::new()?;
        let writer = temp_store(&open(&temp)?.db)?;
        let log = temp.path().join(COMMIT_LOG);
        let reader = temp_store(&super::read_only(&log)?)?;
        let robots = RobotsLedger::open(temp.path())?
            .db
            .as_ref()
            .map(temp_store)
            .transpose()?;
        let in_memory = temp_store(&super::connect(
            super::Path::new(super::IN_MEMORY),
            rusqlite::OpenFlags::default(),
        )?)?;
        assert_eq!(
            (writer, reader, robots, in_memory),
            (
                TEMP_STORE_MEMORY,
                TEMP_STORE_MEMORY,
                Some(TEMP_STORE_MEMORY),
                TEMP_STORE_MEMORY
            )
        );
        Ok(())
    }
}
