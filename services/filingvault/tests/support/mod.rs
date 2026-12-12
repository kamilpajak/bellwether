//! A stub `Exchange` that answers each url as a test sets it, a clock that moves one second per
//! read, and SEC's daily-index and manifest bodies cut from real ones. A manifest url no test
//! set is answered with the real 10-K/A page of `filing-contract`'s fixtures under that url's
//! accession and CIK, and any other filing-folder url no test set with [`DOCUMENT`]. No test
//! here sends a request to SEC.

#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::Path;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use filingvault::collect::{self, Ask, Report};
use filingvault::error::FilingsError;
use filingvault::rules::{Exhibits, Rules};
use filingvault::store::LOG;
use news_provider::{
    BudgetError, Clock, Exchange, Headers, RawResponse, Request, Reservation, SendFailure,
    SendPermit, TransportError, TransportKind, Unreserved,
};
use pit::{MeasuredLag, ObservationTime};
use rusqlite::Connection;
use vault_core::sqlite::read_only;

pub type TestResult = Result<(), Box<dyn Error>>;
pub type OnSend = Box<dyn Fn(&str)>;

pub const RUN: &str = "2026-11-12T06:10:00Z";
pub const NEXT_RUN: &str = "2026-11-13T06:10:00Z";
pub const ROBOTS_URL: &str = "https://www.sec.gov/robots.txt";
/// SEC's robots.txt shape on 2026-11-23: `*` disallows paths, none under the daily index.
pub const ROBOTS: &[u8] = b"User-agent: *\nDisallow: /cgi-bin\nDisallow: /Archives/bin\n";
/// The rows of the real `form.20261110.idx` cut on 2026-11-15, set in `company.` columns under
/// the real `company.20261207.idx` heading (the daily-index format probe, 2026-12-10), in
/// company-name order as SEC writes it.
pub const INDEX: &str = include_str!("../fixtures/company.20261110.idx");
/// The fixture's own day, as its rows' `Date Filed` spells it.
const FIXTURE_DAY: &str = "20261110";
/// The fixture's `Last Data Received`, as SEC spells it.
const FIXTURE_RECEIVED: &str = "Nov 10, 2026";
/// QTR4 2026 as the tests list it; the trailing three of a run on 2026-11-12 are the last three.
pub const LISTED: [&str; 5] = [
    "2026-11-05",
    "2026-11-06",
    "2026-11-09",
    "2026-11-10",
    "2026-11-11",
];
pub const ANNUAL: [&str; 2] = ["10-K", "10-K/A"];
/// The committed rules file's budget: no stub run lists as many filings.
pub const FILING_BUDGET: u32 = 1_800;
pub const OK: u16 = 200;
/// The committed lag policy's one entry: `tests/collect.rs` holds the file equal to it.
pub const LAG_SECONDS: i64 = 86_741;
pub const LAG_PROBE: &str = "edgar_index_write_annual-20261125";
/// A real manifest page, read by `include_str!` so a renamed fixture fails the build.
pub const MANIFEST: &str =
    include_str!("../../../../filing-contract/tests/fixtures/10-ka_fastly.html");
const MANIFEST_ACCESSION: &str = "0001517413-26-000357";
const MANIFEST_CIK: &str = "0001517413";
const MANIFEST_SUFFIX: &str = "-index-headers.html";
/// The primary document [`MANIFEST`] names, the one entry typed as its form.
pub const PRIMARY: &str = "fsly-20251231.htm";
/// A real 10-K page listing `EX-21` at `SEQUENCE` 3; its accession is a row of [`INDEX`].
pub const BITMINE_PAGE: &str =
    include_str!("../../../../filing-contract/tests/fixtures/10-k_bitmine.html");
pub const BITMINE: &str = "0001628280-26-072846";
pub const BITMINE_CIK: &str = "1829311";
pub const BITMINE_PRIMARY: &str = "bmnr-20260831.htm";
pub const BITMINE_EX21: &str = "bmnr-ex21listofsubsidiaries.htm";
/// A synthetic primary document: a filing-folder url no test set answers it.
pub const DOCUMENT: &[u8] = b"<html><body>a primary document</body></html>";
const FILING_FOLDERS: &str = "https://www.sec.gov/Archives/edgar/data/";

pub fn lag() -> MeasuredLag {
    MeasuredLag {
        probe_id: LAG_PROBE.to_owned(),
        probes: 23,
        leaks: 0,
        seconds: LAG_SECONDS,
    }
}

/// [`MANIFEST`] stating `accession` under the 10-digit `cik`.
pub fn manifest_of(accession: &str, cik: &str) -> Vec<u8> {
    MANIFEST
        .replace(MANIFEST_ACCESSION, accession)
        .replace(&format!("<CIK>{MANIFEST_CIK}"), &format!("<CIK>{cik:0>10}"))
        .into_bytes()
}

/// The manifest url of a filing under `cik`.
pub fn manifest_url(cik: &str, accession: &str) -> String {
    sec_edgar::manifest_url(cik, accession).unwrap_or_default()
}

/// The (CIK, accession) of each annual row of [`INDEX`], in file order: 10 rows, 10 accessions.
pub fn annual_filings() -> Vec<(String, String)> {
    sec_edgar::index_rows(filingvault::discover::DAILY_INDEX, INDEX)
        .unwrap_or_default()
        .iter()
        .filter(|row| ANNUAL.contains(&row.form.as_str()))
        .filter_map(sec_edgar::filing_of)
        .map(|filing| (filing.cik, filing.accession))
        .collect()
}

/// [`Stub::sec`] with each listed day's index naming 10 filings no other day names: the
/// accessions' year digits replaced by the day of the month.
pub fn distinct_filings() -> Stub {
    LISTED.iter().fold(Stub::sec(), |stub, text| {
        stub.replacing(&index_url(text), Reply::Status(OK, distinct_index(text)))
    })
}

/// [`index_of`] with its accessions' year digits replaced by `text`'s day of the month.
pub fn distinct_index(text: &str) -> Vec<u8> {
    String::from_utf8_lossy(&index_of(text))
        .replace("-26-", &format!("-{}-", &text[8..]))
        .into_bytes()
}

/// `stub` with every annual filing's manifest answering `reply`.
pub fn manifests_answering(stub: Stub, reply: &Reply) -> Stub {
    annual_filings()
        .iter()
        .fold(stub, |stub, (cik, accession)| {
            stub.replacing(&manifest_url(cik, accession), reply.clone())
        })
}

/// The url of [`PRIMARY`] in a filing's folder under `cik`.
pub fn document_url(cik: &str, accession: &str) -> String {
    sec_edgar::document_url(cik, accession, PRIMARY).unwrap_or_default()
}

/// `stub` with every annual filing's primary document answering `reply`.
pub fn documents_answering(stub: Stub, reply: &Reply) -> Stub {
    annual_filings()
        .iter()
        .fold(stub, |stub, (cik, accession)| {
            stub.replacing(&document_url(cik, accession), reply.clone())
        })
}

/// The url of `file` in Bitmine's folder.
pub fn bitmine_url(file: &str) -> String {
    sec_edgar::document_url(BITMINE_CIK, BITMINE, file).unwrap_or_default()
}

/// `stub` with Bitmine's manifest answering [`BITMINE_PAGE`] edited by `edit`.
pub fn with_bitmine(stub: Stub, edit: impl Fn(&str) -> String) -> Stub {
    stub.replacing(
        &manifest_url(BITMINE_CIK, BITMINE),
        Reply::Status(OK, edit(BITMINE_PAGE).into_bytes()),
    )
}

/// The document urls a stub was asked, in order.
pub fn asked_documents(stub: &Stub) -> Vec<String> {
    stub.asked()
        .into_iter()
        .filter(|url| is_document(url))
        .collect()
}

fn is_document(url: &str) -> bool {
    url.starts_with(FILING_FOLDERS) && !url.ends_with(MANIFEST_SUFFIX)
}

/// The (CIK, accession) a manifest url names.
fn manifest_named(url: &str) -> Option<(String, String)> {
    let mut parts = url.rsplit('/');
    let page = parts.next()?;
    let accession = page.strip_suffix(MANIFEST_SUFFIX)?;
    let _folder = parts.next()?;
    let cik = parts.next()?;
    Some((cik.to_owned(), accession.to_owned()))
}

pub fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap_or_default()
}

pub fn index_url(text: &str) -> String {
    filingvault::discover::DAILY_INDEX.url(day(text))
}

pub fn listing_url(text: &str) -> String {
    sec_edgar::listing_url(day(text))
}

/// A quarter listing naming `days`, in the shape SEC's `index.json` has: each index last
/// written at 22:00 New York on its own day, as 29 of 29 of 2026 Q4 were (section 12.2).
pub fn listing(days: &[&str]) -> Vec<u8> {
    let written: Vec<(&str, String)> = days
        .iter()
        .map(|text| {
            let [year, month, on] = [&text[..4], &text[5..7], &text[8..]];
            (*text, format!("{month}/{on}/{year} 10:00:00 PM"))
        })
        .collect();
    listing_written(&written)
}

/// A quarter listing naming each day with its `last-modified`, New York time as SEC writes it.
pub fn listing_written<T: AsRef<str>>(days: &[(&str, T)]) -> Vec<u8> {
    let items: Vec<String> = days
        .iter()
        .map(|(text, written)| {
            format!(
                r#"{{"last-modified": "{}", "name": "company.{}.idx", "type": "file"}}"#,
                written.as_ref(),
                text.replace('-', "")
            )
        })
        .collect();
    format!(r#"{{"directory": {{"item": [{}]}}}}"#, items.join(", ")).into_bytes()
}

/// `body`, an index in [`INDEX`]'s columns, without its rows whose form is one of `forms`.
pub fn without_forms(body: &str, forms: &[&str]) -> String {
    let table = filingvault::discover::DAILY_INDEX.table(body);
    body.lines()
        .filter(|line| {
            table
                .as_ref()
                .and_then(|table| table.row(line))
                .is_none_or(|row| !forms.contains(&row.form.as_str()))
        })
        .map(|line| format!("{line}\n"))
        .collect()
}

/// A listing of `items`, each `(name, written)` as SEC's `index.json` carries one.
pub fn listing_items(items: &[(&str, &str)]) -> Vec<u8> {
    let items: Vec<String> = items
        .iter()
        .map(|(name, written)| {
            format!(r#"{{"last-modified": "{written}", "name": "{name}", "type": "file"}}"#)
        })
        .collect();
    format!(r#"{{"directory": {{"item": [{}]}}}}"#, items.join(", ")).into_bytes()
}

/// The real index's rows, filed on `text`'s day, under a `Last Data Received` naming it.
pub fn index_of(text: &str) -> Vec<u8> {
    let received = day(text).format("%b %d, %Y").to_string();
    INDEX
        .replace(FIXTURE_DAY, &text.replace('-', ""))
        .replace(FIXTURE_RECEIVED, &received)
        .into_bytes()
}

/// robots.txt, the listing of `days`'s quarter naming them, and each day's index.
pub fn listing_of(days: &[&str]) -> Stub {
    let stub = Stub::default()
        .answering(ROBOTS_URL, Reply::Status(OK, ROBOTS.to_vec()))
        .answering(&listing_url(days[0]), Reply::Status(OK, listing(days)));
    days.iter().fold(stub, |stub, text| {
        stub.answering(&index_url(text), Reply::Status(OK, index_of(text)))
    })
}

/// The committed rules file's `10-K` list and text extensions (section 12.3).
pub const TEN_K_EXHIBITS: [&str; 2] = ["EX-21", "EX-13"];
pub const TEXT_EXTENSIONS: [&str; 3] = ["htm", "html", "txt"];

/// One exhibit list for the family of [`ANNUAL`], `10-K`, under the committed text extensions.
pub fn exhibits(listed: &[&str]) -> Exhibits {
    Exhibits {
        by_family: [(
            "10-K".to_owned(),
            listed.iter().map(|kind| (*kind).to_owned()).collect(),
        )]
        .into_iter()
        .collect(),
        text_extensions: TEXT_EXTENSIONS.map(str::to_owned).to_vec(),
    }
}

pub fn rules(fill_days: u32) -> Rules {
    Rules {
        forms: ANNUAL.map(str::to_owned).to_vec(),
        exhibits: exhibits(&TEN_K_EXHIBITS),
        fill_days,
        filing_budget: FILING_BUDGET,
        version: canon::FileDigest::of(b"the test rules").hex().to_owned(),
    }
}

/// The committed holiday list, as `ledger check --holidays` reads it.
pub fn holidays() -> Result<filingvault::holidays::Holidays, FilingsError> {
    filingvault::holidays::read(Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/rules/holidays.json"
    )))
}

pub fn ask(store: &Path) -> Ask {
    Ask {
        store: store.to_path_buf(),
        rules: rules(10),
        lag: lag(),
        deadline: None,
        dry_run: false,
    }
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
    /// A head with `Last-Modified`, as SEC sends on an index.
    Dated(u16, Vec<u8>, &'static str),
    Transport,
    /// A body over the limit, cut at it.
    OverLimit(Vec<u8>),
    /// A head of this status, then the connection lost with these bytes of the body read.
    HeadThenLost(u16, Vec<u8>),
    GateHeld,
    /// A pace file the gate cannot read: a budget error that is no gate refusal.
    Budget,
    /// The gate owed a wait past the run's deadline.
    GateOwed,
    NoCredential,
}

/// Each url answered as set, the last reply repeating; a url it does not hold fails in transport.
#[derive(Default)]
pub struct Stub {
    replies: RefCell<BTreeMap<String, Vec<Reply>>>,
    pub asked: RefCell<Vec<String>>,
    /// `Request.phase` of each send, in order.
    pub phases: RefCell<Vec<&'static str>>,
    /// The answer of a filing-folder url no test set; `None` is [`DOCUMENT`].
    document_reply: Option<Reply>,
    past_deadline: BTreeSet<String>,
    /// Called at each send with the attempt id, before the answer is made.
    pub on_send: Option<OnSend>,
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

    /// Every document url no test set fails in transport, so each filing whose manifest is
    /// usable stays open, as before the document level existed.
    pub fn documents_failing(mut self) -> Self {
        self.document_reply = Some(Reply::Transport);
        self
    }

    pub fn past_deadline(mut self, url: &str) -> Self {
        self.past_deadline.insert(url.to_owned());
        self
    }

    /// robots.txt as SEC serves it, QTR4's listing of [`LISTED`], and each listed day's index.
    pub fn sec() -> Self {
        let mut stub = Self::default()
            .answering(ROBOTS_URL, Reply::Status(OK, ROBOTS.to_vec()))
            .answering(&listing_url(LISTED[0]), Reply::Status(OK, listing(&LISTED)));
        for text in LISTED {
            stub = stub.answering(&index_url(text), Reply::Status(OK, index_of(text)));
        }
        stub
    }

    /// Replaces every reply of `url`.
    pub fn replacing(self, url: &str, reply: Reply) -> Self {
        self.replies.borrow_mut().remove(url);
        self.answering(url, reply)
    }

    pub fn asked(&self) -> Vec<String> {
        self.asked.borrow().clone()
    }
}

impl Exchange for Stub {
    fn reserve(
        &self,
        request: &Request,
        clock: &dyn Clock,
        _deadline: Option<DateTime<Utc>>,
    ) -> Result<Reservation, Unreserved> {
        if self.past_deadline.contains(&request.url) {
            return Ok(Reservation::PastDeadline {
                go_at: clock.now(),
                by_server: false,
            });
        }
        Ok(Reservation::Go)
    }

    fn send(
        &self,
        permit: SendPermit,
        request: &Request,
        clock: &dyn Clock,
    ) -> Result<RawResponse, SendFailure> {
        self.asked.borrow_mut().push(request.url.clone());
        self.phases.borrow_mut().push(request.phase.name());
        let attempt = permit.attempt_id().clone();
        if let Some(check) = &self.on_send {
            check(attempt.hex());
        }
        let at = ObservationTime::new(clock.now());
        let back = ObservationTime::new(clock.now());
        let failed = || TransportError::new(attempt.clone(), at, back, "stub".to_owned());
        let reply = {
            let mut replies = self.replies.borrow_mut();
            replies
                .get_mut(&request.url)
                .and_then(|queue| {
                    if queue.len() > 1 {
                        Some(queue.remove(0))
                    } else {
                        queue.first().cloned()
                    }
                })
                .or_else(|| {
                    manifest_named(&request.url)
                        .map(|(cik, accession)| Reply::Status(OK, manifest_of(&accession, &cik)))
                })
                .or_else(|| {
                    is_document(&request.url).then(|| {
                        self.document_reply
                            .clone()
                            .unwrap_or_else(|| Reply::Status(OK, DOCUMENT.to_vec()))
                    })
                })
        };
        match reply {
            Some(Reply::Status(status, body)) => {
                Ok(RawResponse::new(attempt, status, body, at, back))
            }
            Some(Reply::Dated(status, body, modified)) => {
                Ok(
                    RawResponse::new(attempt, status, body, at, back).with_headers(Headers::new(
                        vec![("last-modified".to_owned(), modified.to_owned())],
                    )),
                )
            }
            Some(Reply::OverLimit(cut)) => Err(SendFailure::Transport(
                failed()
                    .with_status(OK)
                    .with_cut_body(cut)
                    .of_kind(TransportKind::BodyOverLimit),
            )),
            Some(Reply::HeadThenLost(status, cut)) => Err(SendFailure::Transport(
                failed().with_status(status).with_cut_body(cut),
            )),
            Some(Reply::GateHeld) => Err(SendFailure::Budget(BudgetError::GateHeld {
                path: "pace/www.sec.gov.per-host.sent".into(),
                waited: std::time::Duration::from_secs(16),
            })),
            Some(Reply::Budget) => Err(SendFailure::Budget(BudgetError::NoPace)),
            Some(Reply::GateOwed) => Err(SendFailure::Budget(BudgetError::PastDeadline {
                owed: std::time::Duration::from_secs(1),
                left: std::time::Duration::ZERO,
            })),
            Some(Reply::NoCredential) => {
                Err(SendFailure::CredentialMissing("sec_contact".to_owned()))
            }
            Some(Reply::Transport) | None => Err(SendFailure::Transport(failed())),
        }
    }
}

pub fn run(
    store: &Path,
    stub: &Stub,
    at: &str,
) -> Result<Result<Report, FilingsError>, Box<dyn Error>> {
    Ok(collect::run(&ask(store), stub, &Tick::at(at)?))
}

pub fn run_ask(
    asked: &Ask,
    stub: &Stub,
    at: &str,
) -> Result<Result<Report, FilingsError>, Box<dyn Error>> {
    Ok(collect::run(asked, stub, &Tick::at(at)?))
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

/// The index days asked, in order.
pub fn asked_days(stub: &Stub) -> Vec<String> {
    stub.asked()
        .iter()
        .filter_map(|url| {
            let name = url.rsplit('/').next()?;
            let digits = name.strip_prefix("company.")?.strip_suffix(".idx")?;
            NaiveDate::parse_from_str(digits, "%Y%m%d")
                .ok()
                .map(|day| day.format("%Y-%m-%d").to_string())
        })
        .collect()
}
