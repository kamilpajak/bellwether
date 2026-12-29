//! A stub `Exchange` that answers each url as a test sets it, a clock that moves one second per
//! read, and synthetic grouped-daily bodies built at run time: every row is named `ZZ…` and no
//! number is a price. No test here sends a request to the vendor.

#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use marketvault::calendar::{self, Calendar};
use marketvault::collect::{self, Ask, Deadline, Report, ADJUSTED, INCLUDE_OTC};
use marketvault::error::MarketError;
use marketvault::ledger::{self, Checked};
use marketvault::store::LOG;
use pit::ObservationTime;
use rusqlite::Connection;
use vault_core::sqlite::read_only;
use vendor_wire::{
    BudgetError, Clock, Exchange, Headers, RawResponse, Request, Reservation, SendFailure,
    SendPermit, TransportError, TransportKind, Unreserved,
};

pub type TestResult = Result<(), Box<dyn Error>>;
pub type OnSend = Box<dyn Fn(&str)>;

/// A run at this instant plans the first three sessions of the backfill: 2025-01-17 opens at
/// 08:00 UTC that day, after the sessions of the 21st, 22nd and 23rd.
pub const RUN: &str = "2025-01-24T10:10:00Z";
pub const PLANNED: [&str; 3] = ["2025-01-15", "2025-01-16", "2025-01-17"];
/// A day later the session of 2025-01-21 may be asked too.
pub const NEXT_RUN: &str = "2025-01-25T10:10:00Z";
/// A run at this instant plans seven sessions: 2025-01-24 opens at 08:00 UTC that day.
pub const LATER_RUN: &str = "2025-01-30T10:10:00Z";
pub const SEVEN: [&str; 7] = [
    "2025-01-15",
    "2025-01-16",
    "2025-01-17",
    "2025-01-21",
    "2025-01-22",
    "2025-01-23",
    "2025-01-24",
];
/// The body of a 403 for a session the key is not served, written by hand.
pub const NOT_SERVED: &[u8] =
    br#"{"status":"NOT_AUTHORIZED","request_id":"synthetic","message":"ZZ synthetic"}"#;
pub const ROBOTS: &[u8] = b"User-agent: *\nDisallow: /private\n";
pub const COMMITTED_CALENDAR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/sessions.json");
pub const OK: u16 = 200;
/// The row floor and one row under it, written out: a changed constant must not move the tests.
pub const FLOOR: usize = 5_000;

pub fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap_or_default()
}

pub fn session_url(text: &str) -> String {
    massive::grouped_daily_url(day(text), ADJUSTED, INCLUDE_OTC)
}

/// A body in the shape section 13.2 measured, `rows` synthetic rows long. Each row's name is
/// `ZZ`, `mark` and its index; each number is made from `number` and the index.
pub fn grouped_body(rows: usize, mark: &str, number: u64) -> Vec<u8> {
    grouped_body_stating(rows, rows, mark, number)
}

/// As [`grouped_body`], its three count members stating `stated` whatever `rows` is.
pub fn grouped_body_stating(rows: usize, stated: usize, mark: &str, number: u64) -> Vec<u8> {
    grouped_body_saying(rows, stated, (mark, number), r#""adjusted":false,"#, "OK")
}

/// As [`grouped_body_stating`], with `adjusted` written as its whole member, or as nothing, and
/// `status` as the body's `status` member. `marked` is the mark and the number.
pub fn grouped_body_saying(
    rows: usize,
    stated: usize,
    marked: (&str, u64),
    adjusted: &str,
    status: &str,
) -> Vec<u8> {
    let (mark, number) = marked;
    let results: Vec<String> = (0..rows)
        .map(|index| {
            format!(
                r#"{{"T":"ZZ{mark}{index}","o":{number},"h":{number}.5,"l":{number},"c":{number}.25,"v":{number},"vw":{number}.125,"n":{index},"t":{number}}}"#
            )
        })
        .collect();
    format!(
        r#"{{{adjusted}"count":{stated},"queryCount":{stated},"resultsCount":{stated},"request_id":"synthetic","results":[{}],"status":"{status}"}}"#,
        results.join(",")
    )
    .into_bytes()
}

/// A usable body: exactly the floor's rows.
pub fn usable() -> Reply {
    Reply::Status(OK, grouped_body(FLOOR, "", 1))
}

/// One row under the floor.
pub fn under_floor() -> Reply {
    Reply::Status(OK, grouped_body(FLOOR - 1, "", 1))
}

pub fn not_served() -> Reply {
    Reply::Status(403, NOT_SERVED.to_vec())
}

/// Each of `sessions` answered 403 `NOT_AUTHORIZED`, every other one of `served` usable.
pub fn refusing(served: &[&str], sessions: &[&str]) -> Stub {
    sessions.iter().fold(Stub::serving(served), |stub, text| {
        stub.replacing(&session_url(text), not_served())
    })
}

pub fn calendar() -> Result<Calendar, MarketError> {
    calendar::read(Path::new(COMMITTED_CALENDAR))
}

pub fn ask(store: &Path) -> Result<Ask, MarketError> {
    ask_by(store, None, collect::DEFAULT_LIMIT)
}

/// An `Ask` under a deadline, listing `limit` planned sessions and attempts.
pub fn ask_by(store: &Path, deadline: Option<Deadline>, limit: usize) -> Result<Ask, MarketError> {
    Ok(Ask {
        store: store.to_path_buf(),
        calendar: calendar()?,
        deadline,
        limit,
    })
}

/// Every file under `dir`, read whole, sorted.
pub fn files_under(dir: &Path) -> Result<Vec<Vec<u8>>, std::io::Error> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files_under(&path)?);
        } else {
            found.push(std::fs::read(&path)?);
        }
    }
    found.sort();
    Ok(found)
}

/// A clock that moves on one second each time it is read.
pub struct Tick(Cell<DateTime<Utc>>);

impl Tick {
    pub fn at(text: &str) -> Result<Self, Box<dyn Error>> {
        Ok(Self(Cell::new(text.parse()?)))
    }
}

impl Clock for Tick {
    fn now(&self) -> DateTime<Utc> {
        let now = self.0.get();
        self.0.set(now + TimeDelta::seconds(1));
        now
    }
}

#[derive(Clone)]
pub enum Reply {
    Status(u16, Vec<u8>),
    Transport,
    /// A body over the limit, cut at it, under this status.
    OverLimit(u16, Vec<u8>),
    GateHeld,
    /// The gate owed a wait longer than the run had left before its deadline.
    DeadlineOwed,
    /// The gate was free and the deadline had passed before the stamp: no wait owed, none left.
    DeadlineFree,
    /// A pace file the gate cannot read: a budget error that is no gate refusal.
    Budget,
    NoCredential,
}

/// Each url answered as set, the last reply repeating; a url it does not hold fails in transport.
#[derive(Default)]
pub struct Stub {
    replies: RefCell<BTreeMap<String, Vec<Reply>>>,
    /// Each request sent, in order.
    pub sent: RefCell<Vec<Request>>,
    /// Called at each send with the attempt id, before the answer is made.
    pub on_send: Option<OnSend>,
    /// The deadline each reservation was handed, in order.
    pub reserved: RefCell<Vec<Option<DateTime<Utc>>>>,
    /// The url whose slot opens after any deadline handed over.
    pub late: Option<String>,
    /// Whether a server's hold, not the pace, moved that slot past the deadline.
    pub by_server: bool,
}

impl Stub {
    pub fn answering(self, url: &str, reply: Reply) -> Self {
        self.replies
            .borrow_mut()
            .entry(url.to_owned())
            .or_default()
            .push(reply);
        self
    }

    /// robots.txt allowing the grouped-daily path, and a usable body for each of `sessions`.
    pub fn serving(sessions: &[&str]) -> Self {
        let stub =
            Self::default().answering(&massive::robots_url(), Reply::Status(OK, ROBOTS.to_vec()));
        sessions.iter().fold(stub, |stub, text| {
            stub.answering(&session_url(text), usable())
        })
    }

    /// Replaces every reply of `url`.
    pub fn replacing(self, url: &str, reply: Reply) -> Self {
        self.replies.borrow_mut().remove(url);
        self.answering(url, reply)
    }

    /// The urls asked, in order.
    pub fn asked(&self) -> Vec<String> {
        self.sent
            .borrow()
            .iter()
            .map(|request| request.url.clone())
            .collect()
    }
}

impl Exchange for Stub {
    fn reserve(
        &self,
        request: &Request,
        _clock: &dyn Clock,
        deadline: Option<DateTime<Utc>>,
    ) -> Result<Reservation, Unreserved> {
        self.reserved.borrow_mut().push(deadline);
        Ok(match deadline {
            Some(by) if self.late.as_deref() == Some(request.url.as_str()) => {
                Reservation::PastDeadline {
                    go_at: by + TimeDelta::seconds(1),
                    by_server: self.by_server,
                }
            }
            _ => Reservation::Go,
        })
    }

    fn send(
        &self,
        permit: SendPermit,
        request: &Request,
        clock: &dyn Clock,
    ) -> Result<RawResponse, SendFailure> {
        self.sent.borrow_mut().push(request.clone());
        let attempt = permit.attempt_id().clone();
        if let Some(check) = &self.on_send {
            check(attempt.hex());
        }
        let at = ObservationTime::new(clock.now());
        let back = ObservationTime::new(clock.now());
        let failed = || TransportError::new(attempt.clone(), at, back, "stub".to_owned());
        let reply = self
            .replies
            .borrow_mut()
            .get_mut(&request.url)
            .and_then(|queue| {
                if queue.len() > 1 {
                    Some(queue.remove(0))
                } else {
                    queue.first().cloned()
                }
            });
        match reply {
            Some(Reply::Status(status, body)) => {
                Ok(
                    RawResponse::new(attempt, status, body, at, back).with_headers(Headers::new(
                        vec![("x-synthetic".to_owned(), "kept".to_owned())],
                    )),
                )
            }
            Some(Reply::OverLimit(status, cut)) => Err(SendFailure::Transport(
                failed()
                    .with_status(status)
                    .with_cut_body(cut)
                    .of_kind(TransportKind::BodyOverLimit),
            )),
            Some(Reply::GateHeld) => Err(SendFailure::Budget(BudgetError::GateHeld {
                path: "pace/api.massive.com.per-host.sent".into(),
                waited: std::time::Duration::from_secs(416),
            })),
            Some(Reply::DeadlineOwed) => Err(SendFailure::Budget(BudgetError::PastDeadline {
                owed: std::time::Duration::from_secs(13),
                left: std::time::Duration::from_secs(1),
            })),
            Some(Reply::DeadlineFree) => Err(SendFailure::Budget(BudgetError::PastDeadline {
                owed: std::time::Duration::ZERO,
                left: std::time::Duration::ZERO,
            })),
            Some(Reply::Budget) => Err(SendFailure::Budget(BudgetError::NoPace)),
            Some(Reply::NoCredential) => Err(SendFailure::CredentialMissing(
                massive::KEY_CREDENTIAL.to_owned(),
            )),
            Some(Reply::Transport) | None => Err(SendFailure::Transport(failed())),
        }
    }
}

pub fn run(
    store: &Path,
    stub: &Stub,
    at: &str,
) -> Result<Result<Report, MarketError>, Box<dyn Error>> {
    run_asking(&ask(store)?, stub, at)
}

/// A run under an `Ask` a test changed.
pub fn run_asking(
    ask: &Ask,
    stub: &Stub,
    at: &str,
) -> Result<Result<Report, MarketError>, Box<dyn Error>> {
    Ok(collect::run(ask, stub, &Tick::at(at)?))
}

/// `ledger check --at` over the committed calendar.
pub fn checked(store: &Path, at: &str) -> Result<Result<Checked, MarketError>, Box<dyn Error>> {
    Ok(ledger::check(&ledger::Asked {
        at: at.parse()?,
        store: store.to_path_buf(),
        calendar: calendar()?,
    }))
}

pub fn log(store: &Path) -> Result<Connection, Box<dyn Error>> {
    Ok(read_only(&store.join(LOG))?)
}

/// Every row `sql` returns, each column read as text and joined with `|`.
pub fn rows(store: &Path, sql: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let db = log(store)?;
    let mut statement = db.prepare(sql)?;
    let width = statement.column_count();
    let found = statement
        .query_map([], |row| {
            (0..width)
                .map(|at| {
                    row.get::<_, rusqlite::types::Value>(at)
                        .map(|value| match value {
                            rusqlite::types::Value::Null => "null".to_owned(),
                            rusqlite::types::Value::Integer(n) => n.to_string(),
                            rusqlite::types::Value::Real(n) => n.to_string(),
                            rusqlite::types::Value::Text(text) => text,
                            rusqlite::types::Value::Blob(_) => "blob".to_owned(),
                        })
                })
                .collect::<Result<Vec<String>, _>>()
                .map(|columns| columns.join("|"))
        })?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(found)
}
