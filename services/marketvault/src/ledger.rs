//! `marketvault ledger check --at`: of the sessions that may be asked at an instant, which the
//! store holds, which it closed `outside_history` and which are missing, in the order a run asks
//! them, read from the rows closed by that instant (architecture.md section 13.4). A reader: no
//! lease, no clock, no request, nothing written. Exit 1 is "the answer is no": a session that may
//! be asked is missing. No field holds a byte of a vendor body.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use crate::calendar::Calendar;
use crate::error::MarketError;
use crate::plan;
use crate::store::{self, Kind, INTERRUPTED, OUTSIDE_HISTORY};

pub const LEDGER_SCHEMA: &str = "marketvault.ledger/1";
/// `ledger check --format prometheus`: the gauges node-exporter reads (section 13.6's alerts).
pub const PROM_SCHEMA: &str = "marketvault.prom/1";
/// Each gauge after its `marketvault_` prefix, and the report member it is.
const GAUGES: [(&str, &str); 3] = [
    ("sessions_missing", "/sessions/missing"),
    (
        "sessions_missing_from_an_earlier_run",
        "/sessions/missing_from_an_earlier_run",
    ),
    ("blob_stored_bytes", "/blobs/stored_bytes"),
];
pub const ANSWER_IS_NO: u8 = 1;

/// Every session attempt opened by `?2`, oldest first, with its session's state and when the
/// attempt that decided that state closed.
const SESSION_ATTEMPTS: &str = "
SELECT a.target, a.requested_at, a.received_at, a.status, a.outcome, a.verdict, a.closed_at,
       a.truncated, a.rows, a.refusal, s.state, d.closed_at, a.run_id
  FROM attempts a
  LEFT JOIN sessions s ON s.session = a.target
  LEFT JOIN attempts d ON d.seq = s.decided_seq
 WHERE a.kind = ?1 AND a.opened_at <= ?2
 ORDER BY a.seq";
/// Every run started by `?1`, oldest first.
const RUNS: &str = "
SELECT run_id, started_at, finished_at, exit, stopped_by, calendar_sha256, planned, held,
       closed_outside, left_missing
  FROM runs WHERE started_at <= ?1 ORDER BY started_at";
/// The payloads of the answers closed by `?1`, robots.txt included.
const BLOBS: &str = "
SELECT count(*), coalesce(sum(bytes), 0), coalesce(sum(stored_bytes), 0) FROM blobs
 WHERE digest IN (SELECT raw_blob FROM attempts WHERE closed_at <= ?1)";

#[derive(Debug, Clone)]
pub struct Asked {
    /// Only a row closed by this instant counts.
    pub at: DateTime<Utc>,
    pub store: PathBuf,
    pub calendar: Calendar,
}

#[derive(Debug)]
pub struct Checked {
    pub value: Value,
    pub exit: u8,
}

/// What the attempts opened by the instant say of one session.
#[derive(Debug, Default)]
struct Asks {
    /// Its attempts closed by the instant.
    closed: u32,
    /// The latest close among them, in the stored form.
    last_closed: Option<String>,
    last: Option<Value>,
    /// One of its attempts was open at the instant.
    in_flight: bool,
    /// One of its closed attempts is of a run before the last one started by the instant.
    by_an_earlier_run: bool,
}

/// The sessions closed by `until` and those of them closed `outside_history`.
#[derive(Debug, Default)]
struct Closed {
    all: BTreeSet<NaiveDate>,
    outside: BTreeSet<NaiveDate>,
}

/// The sessions whose deciding attempt closed by `until`, and each session's attempts opened by
/// it. A refused session is closed from the close that decided it, not from its own 403.
/// `last_run` is the newest run started by `until`.
fn session_attempts(
    db: &Connection,
    until: &str,
    last_run: &Value,
) -> Result<(Closed, BTreeMap<String, Asks>), MarketError> {
    let mut closed = Closed::default();
    let mut asks: BTreeMap<String, Asks> = BTreeMap::new();
    let mut statement = db.prepare(SESSION_ATTEMPTS)?;
    let mut rows = statement.query(params![Kind::GroupedDaily.name(), until])?;
    while let Some(row) = rows.next()? {
        let session: String = row.get(0)?;
        let closed_at: Option<String> = row.get(6)?;
        let of_session = asks.entry(session.clone()).or_default();
        if !closed_at.as_deref().is_some_and(|closed| closed <= until) {
            of_session.in_flight = true;
            continue;
        }
        of_session.closed += 1;
        of_session.by_an_earlier_run |= *last_run != json!(row.get::<_, String>(12)?);
        of_session.last_closed = of_session.last_closed.take().max(closed_at.clone());
        of_session.last = Some(json!({
            "requested_at": row.get::<_, Option<String>>(1)?,
            "received_at": row.get::<_, Option<String>>(2)?,
            "status": row.get::<_, Option<i64>>(3)?,
            "outcome": row.get::<_, Option<String>>(4)?,
            "verdict": row.get::<_, Option<String>>(5)?,
            "closed_at": closed_at,
            "truncated": row.get::<_, Option<bool>>(7)?,
            "rows": row.get::<_, Option<i64>>(8)?,
            "refusal": row.get::<_, Option<String>>(9)?,
        }));
        let decided: Option<String> = row.get(11)?;
        if decided.as_deref().is_some_and(|at| at <= until) {
            let day = store::day_of(&session)?;
            closed.all.insert(day);
            if row.get::<_, Option<String>>(10)?.as_deref() == Some(OUTSIDE_HISTORY) {
                closed.outside.insert(day);
            }
        }
    }
    Ok((closed, asks))
}

/// The runs started by `until`: how many, how many had no close by it, how many a sweep had
/// closed `interrupted` by it, and the newest, its close shown only when made by `until`.
fn runs(db: &Connection, until: &str) -> Result<(Value, Value), MarketError> {
    let (mut started, mut in_flight, mut interrupted) = (0_u32, 0_u32, 0_u32);
    let mut last = Value::Null;
    let mut statement = db.prepare(RUNS)?;
    let mut rows = statement.query([until])?;
    while let Some(row) = rows.next()? {
        let finished: Option<String> = row.get(2)?;
        let closed = finished.as_deref().is_some_and(|at| at <= until);
        let stopped_by = row.get::<_, Option<String>>(4)?.filter(|_| closed);
        started += 1;
        in_flight += u32::from(!closed);
        interrupted += u32::from(stopped_by.as_deref() == Some(INTERRUPTED));
        last = json!({
            "run_id": row.get::<_, String>(0)?,
            "started_at": row.get::<_, String>(1)?,
            "in_flight": !closed,
            "finished_at": finished.filter(|_| closed),
            "exit": row.get::<_, Option<i64>>(3)?.filter(|_| closed),
            "stopped_by": stopped_by,
            "calendar_sha256": row.get::<_, String>(5)?,
            "planned": row.get::<_, Option<i64>>(6)?.filter(|_| closed),
            "held": row.get::<_, Option<i64>>(7)?.filter(|_| closed),
            "closed_outside": row.get::<_, Option<i64>>(8)?.filter(|_| closed),
            "left_missing": row.get::<_, Option<i64>>(9)?.filter(|_| closed),
        });
    }
    let counts = json!({"started": started, "in_flight": in_flight, "interrupted": interrupted});
    Ok((counts, last))
}

/// The plan `sessions collect` asks by, in its order, read at `asked.at` over the sessions closed
/// by it and the attempts closed by it.
pub fn check(asked: &Asked) -> Result<Checked, MarketError> {
    let never = plan::Asked::new();
    let may_be_asked = plan::missing(&asked.calendar, &BTreeSet::new(), &never, asked.at)?;
    let db = store::open_read(&asked.store)?;
    let until = store::stamp(asked.at);
    let (runs, last_run) = runs(&db, &until)?;
    let (closed, mut asks) = session_attempts(&db, &until, &last_run["run_id"])?;
    let outside: Vec<String> = may_be_asked
        .iter()
        .filter(|session| closed.outside.contains(session))
        .map(|session| store::day_text(*session))
        .collect();
    let mut last_asked = plan::Asked::new();
    for (session, of_session) in &asks {
        if let Some(closed_at) = &of_session.last_closed {
            last_asked.insert(store::day_of(session)?, closed_at.clone());
        }
    }
    let planned = plan::missing(&asked.calendar, &closed.all, &last_asked, asked.at)?;
    let mut from_an_earlier_run = 0_u32;
    let missing: Vec<Value> = planned
        .into_iter()
        .map(|session| {
            let session = store::day_text(session);
            let of_session = asks.remove(&session).unwrap_or_default();
            from_an_earlier_run += u32::from(of_session.by_an_earlier_run);
            json!({
                "session": session,
                "attempts": of_session.closed,
                "last_attempt": of_session.last,
                "in_flight": of_session.in_flight,
            })
        })
        .collect();
    let (blobs, bytes, stored_bytes): (i64, i64, i64) = db.query_row(BLOBS, [&until], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?;
    let exit = if missing.is_empty() { 0 } else { ANSWER_IS_NO };
    let value = json!({
        "schema": LEDGER_SCHEMA,
        "at": until,
        "calendar": asked.calendar.named(),
        "sessions": {
            "may_be_asked": may_be_asked.len(),
            "held": may_be_asked.len().saturating_sub(missing.len() + outside.len()),
            "outside_history": outside.len(),
            "missing": missing.len(),
            "missing_from_an_earlier_run": from_an_earlier_run,
        },
        "outside_history_span": {"oldest": outside.first(), "newest": outside.last()},
        "missing": missing,
        "runs": runs,
        "last_run": last_run,
        "blobs": {"count": blobs, "bytes": bytes, "stored_bytes": stored_bytes},
    });
    Ok(Checked { value, exit })
}

/// The report as node-exporter textfile gauges: the instant it answers as of, then [`GAUGES`]. A
/// member the report lacks is an error, never a 0 (section 8 row R6), and nothing is written.
pub fn prometheus(report: &Value, out: &mut dyn std::io::Write) -> std::io::Result<()> {
    let absent = |name: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the report holds no {name}"),
        )
    };
    let at = report["at"]
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .ok_or_else(|| absent("at"))?
        .timestamp();
    let mut text = format!(
        "# TYPE marketvault_ledger_at_timestamp_seconds gauge\n\
         marketvault_ledger_at_timestamp_seconds{{schema=\"{PROM_SCHEMA}\"}} {at}\n"
    );
    for (name, member) in GAUGES {
        let value = report
            .pointer(member)
            .and_then(Value::as_u64)
            .ok_or_else(|| absent(member))?;
        text.push_str(&format!(
            "# TYPE marketvault_{name} gauge\nmarketvault_{name} {value}\n"
        ));
    }
    out.write_all(text.as_bytes())
}
