//! `filingvault filings collect`: one ledgered conversation with SEC (architecture.md section
//! 12.2). Order: the sweep, robots.txt, the quarter listings, the trailing and forward index days,
//! the older listed days of the fill window newest first while the open filings are under the
//! budget, then each open filing, newest index day first, up to the budget: its manifest unless
//! one is held, then its open documents. No in-run retry; three consecutive traffic answers, a
//! traffic 403 or a 200 traffic page, stop it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Days, NaiveDate, Utc};
use news_provider::robots::Robots;
use news_provider::{
    received, AttemptId, Baseline, BudgetError, Clock, Counts, Credentials, Exchange, Outcome,
    OutcomeKind, PaceRoot, Provenance, RawResponse, Reservation, RunId, SendFailure, SourceId,
    TransportError, TransportProfile, Unreserved, Verdict, Wire,
};
use pit::datedness::Published;
use pit::{MeasuredLag, ObservationTime};
use sec_edgar::{listed_writes, Caller, Quarter};
use serde_json::{json, Value};

use crate::discover::{
    allowed, day_states, days_to_ask, document_ask, document_read, filed, index_ask,
    index_data_day, index_read, listing_ask, listing_read, lost_after_200, manifest_ask,
    manifest_read, quarters_to_ask, request, rewritten_days, robots_ask, robots_rules,
    robots_verdict, traffic_page, DaysToAsk, ManifestRead, RobotsStop, Written, BODY_LIMIT,
    DAILY_INDEX, DOCUMENT_TRAFFIC_PAGE, QUARTER_SETTLE_DAYS,
};
use crate::error::{ErrorCode, FilingsError};
use crate::rules::Rules;
use crate::store::{self, Ask as Described, Body, Commit, DocumentToAsk, ToAsk, Writer};

pub const COLLECT_SCHEMA: &str = "filingvault.collect/1";
const RUN_PREFIX: &str = "filings";
const RUN_ID_FORMAT: &str = "%Y%m%dT%H%M%S%.6fZ";
/// A dry run's `store`: a mistyped `--store` plans as an empty store would (review EF4).
const STORE_ABSENT: &str = "absent";
const STORE_HELD: &str = "held";
/// `runs.stopped_by` of a run an error ended: its `exit` is the error code's.
const STOPPED_BY_ERROR: &str = "error";
/// Consecutive traffic 403 answers that stop a run: no further attempt is opened (owner decision
/// 2026-11-24, section 12.2). A 200 traffic page counts as one (owner decision 2026-11-29).
pub const TRAFFIC_403_STOP: u32 = 3;

#[derive(Debug, Clone)]
pub struct Ask {
    pub store: PathBuf,
    pub rules: Rules,
    /// The (`edgar_filings`, `vendor_archive`) lag of `--lag-policy`, which dates every filing.
    pub lag: MeasuredLag,
    /// No request is reserved after it; `None` is no deadline.
    pub deadline: Option<DateTime<Utc>>,
    pub dry_run: bool,
}

/// SEC's profile at the filings row of its interval table.
#[must_use]
pub fn transport() -> TransportProfile {
    sec_edgar::transport(Caller::Filings, BODY_LIMIT)
}

/// SEC's transport, the contact under SEC's credential name, and SEC's one per-IP bucket, which
/// the roster pays into too (section 12.2, `FV-Q4`).
#[must_use]
pub fn wire_for(contact: &str, pace_root: &PaceRoot) -> Wire {
    Wire::new(
        transport(),
        Credentials::default().with(sec_edgar::CONTACT_CREDENTIAL, contact.to_owned()),
        pace_root,
        &SourceId::new(sec_edgar::PER_IP_BUCKET),
    )
}

/// What a run answered: the report, and the exit for a run that was not stopped by an error.
#[derive(Debug)]
pub struct Report {
    pub value: Value,
    pub exit: u8,
}

/// Why a run stopped before its plan ended; `runs.stopped_by`.
#[derive(Debug)]
enum Stop {
    Deadline,
    /// An older day or an older day's filing was left unasked: the open filings, or the
    /// manifests this run asked, had reached the rules' `filing_budget`.
    Budget,
    Robots(RobotsStop),
    Traffic403,
    Gate {
        attempt_id: String,
        why: BudgetError,
    },
}

impl Stop {
    const fn name(&self) -> &'static str {
        match self {
            Self::Deadline => "deadline",
            Self::Budget => "budget",
            Self::Robots(_) => "robots",
            Self::Traffic403 => "traffic_403",
            Self::Gate { .. } => "gate_refused",
        }
    }
}

type Answer = Result<RawResponse, TransportError>;

/// One attempt's close, and what its reader took from the answer.
struct Turn<T> {
    row: Value,
    verdict: Verdict,
    got: T,
}

struct Driver<'a> {
    writer: Writer,
    exchange: &'a dyn Exchange,
    clock: &'a dyn Clock,
    deadline: Option<DateTime<Utc>>,
    run: RunId,
    ordinal: u32,
    failed: u32,
    /// Traffic 403 answers and 200 traffic pages since the last other answer; a transport error
    /// with no status is no answer and leaves it as it is.
    traffic_403s: u32,
    robots: Value,
    listings: Vec<Value>,
    days: Vec<Value>,
    manifests: Vec<Value>,
    documents: Vec<Value>,
    /// Open filings the run planned and asked, manifests whose `FILING-DATE` is not their index
    /// row's, and those whose stated `ACCEPTANCE-DATETIME` did not parse, so the filed day dates
    /// them (row FV2).
    filings_planned: usize,
    filings_asked: u32,
    filed_day_differs: u32,
    acceptance_unread: u32,
    /// Document answers that were SEC's traffic page served 200 (`DOCUMENT_TRAFFIC_PAGE`).
    document_traffic_pages: u32,
    /// Answers of every kind that were SEC's traffic page served 200 (`discover::traffic_page`).
    traffic_pages: u32,
}

impl Driver<'_> {
    fn now(&self) -> ObservationTime {
        ObservationTime::new(self.clock.now())
    }

    fn abandon(&mut self, attempt_id: &AttemptId) -> Result<(), FilingsError> {
        let at = self.now();
        let run = self.run.clone();
        drop(news_provider::abandon(
            &mut self.writer,
            attempt_id.clone(),
            at,
            &run,
        )?);
        Ok(())
    }

    /// One request: reserved, its row opened before the socket, sent, its body stored before
    /// `read` parses it, and closed with what `read` committed. `Err(Stop)` leaves no open row.
    fn turn<T>(
        &mut self,
        described: Described,
        provenance: Provenance,
        read: impl FnOnce(&Answer) -> (Verdict, Commit, T),
    ) -> Result<Result<Turn<T>, Stop>, FilingsError> {
        if self.traffic_403s >= TRAFFIC_403_STOP {
            return Ok(Err(Stop::Traffic403));
        }
        let request = request(&described, provenance);
        match self.exchange.reserve(&request, self.clock, self.deadline) {
            Ok(Reservation::Go) => {}
            Ok(Reservation::PastDeadline { .. }) => return Ok(Err(Stop::Deadline)),
            Err(Unreserved::CredentialMissing(name)) => return Err(FilingsError::Credential(name)),
            Err(Unreserved::Budget(why)) => return Err(why.into()),
        }
        let opened_at = self.now();
        let mut slot = self
            .writer
            .open_slot(described, &request, self.ordinal, opened_at)?;
        self.ordinal += 1;
        let attempt_id = slot.attempt_id().clone();
        let permit = slot.take_permit()?;
        let answer: Answer = match self.exchange.send(permit, &request, self.clock) {
            Ok(response) => Ok(response),
            Err(SendFailure::Transport(failed)) => Err(failed),
            Err(SendFailure::Budget(why)) if why.is_a_gate_refusal() => {
                let at = self.now();
                drop(slot.close_unsent(&mut self.writer, at)?);
                return Ok(Err(match why.owed_past_the_deadline() {
                    Some(_) => Stop::Deadline,
                    None => Stop::Gate {
                        attempt_id: attempt_id.hex().to_owned(),
                        why,
                    },
                }));
            }
            Err(SendFailure::Budget(why)) => {
                self.abandon(&attempt_id)?;
                return Err(why.into());
            }
            Err(SendFailure::CredentialMissing(name)) => {
                self.abandon(&attempt_id)?;
                return Err(FilingsError::Credential(name));
            }
        };
        let traffic_page = traffic_page(&answer);
        match &answer {
            Ok(_) if traffic_page || sec_edgar::is_traffic_403(&answer) => self.traffic_403s += 1,
            Ok(_) => self.traffic_403s = 0,
            // A 403 head whose body was lost: `AccessDenied` cannot be read from it (§12.2).
            Err(failed) if failed.status() == Some(sec_edgar::FORBIDDEN) => {}
            Err(failed) if lost_after_200(failed) => {}
            Err(failed) if failed.status().is_some() => self.traffic_403s = 0,
            Err(_) => {}
        }
        let body = match received(&answer) {
            None => None,
            Some(got) => match self.writer.put(got.body) {
                Ok(stored) => Some(Body {
                    stored,
                    bytes: u64::try_from(got.body.len()).unwrap_or(u64::MAX),
                    truncated: got.truncated,
                    headers: got.headers.to_json(),
                }),
                Err(why) => {
                    let kept_nothing = Outcome::decide(
                        &Verdict::TransientFailure,
                        Counts {
                            vendor_rows: 0,
                            listing_unusable: 0,
                            robots_disallowed: 0,
                        },
                        &Baseline::from_trailing_ok(&[]),
                    );
                    let at = self.now();
                    drop(slot.close(&mut self.writer, kept_nothing, &answer, at)?);
                    return Err(why);
                }
            },
        };
        self.traffic_pages += u32::from(traffic_page);
        let (verdict, mut commit, got) = read(&answer);
        let truncated = body.as_ref().is_some_and(|body| body.truncated);
        let rows = commit.listed.len();
        commit.body = body;
        let outcome = Outcome::decide(
            &verdict,
            Counts {
                vendor_rows: u32::try_from(rows).unwrap_or(u32::MAX),
                listing_unusable: 0,
                robots_disallowed: 0,
            },
            &Baseline::from_trailing_ok(&[]),
        );
        let kind = outcome.kind();
        self.writer.stage(commit);
        let at = self.now();
        drop(slot.close(&mut self.writer, outcome, &answer, at)?);
        if kind == OutcomeKind::Failed {
            self.failed += 1;
        }
        let status = match &answer {
            Ok(response) => Some(response.status()),
            Err(failed) => failed.status(),
        };
        Ok(Ok(Turn {
            row: json!({
                "attempt_id": attempt_id.hex(),
                "status": status,
                "outcome": kind.name(),
                "verdict": verdict.name(),
                "listed_rows": rows,
                "truncated": truncated,
                "traffic_page": traffic_page,
            }),
            verdict,
            got,
        }))
    }

    fn collect(
        &mut self,
        rules: &Rules,
        lag: &MeasuredLag,
        run_date: NaiveDate,
    ) -> Result<Option<Stop>, FilingsError> {
        let interval = transport().budget.per_host.unwrap_or_default();
        let robots = match self.turn(robots_ask(), Provenance::LiveIngest, |answer| {
            (
                robots_verdict(answer),
                Commit::default(),
                robots_rules(answer, interval),
            )
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Some(stop)),
        };
        self.robots = robots.row;
        let robots: Option<Robots> = match robots.got {
            Ok(rules) => rules,
            Err(stop) => return Ok(Some(Stop::Robots(stop))),
        };
        let window = Window::of(&self.writer, rules, run_date)?;
        let mut days = window.held_days.clone();
        for quarter in quarters_to_ask(window.fill_start, window.current, &window.complete)? {
            let described = listing_ask(quarter);
            if !allowed(robots.as_ref(), &described.url) {
                return Ok(Some(Stop::Robots(RobotsStop::Disallowed)));
            }
            let turn = match self.turn(described, Provenance::LiveIngest, |answer| {
                let (verdict, days) = listing_read(answer, quarter);
                (verdict, Commit::default(), days)
            })? {
                Ok(turn) => turn,
                Err(stop) => return Ok(Some(stop)),
            };
            let mut row = turn.row;
            row["quarter"] = json!(quarter.label());
            row["days"] = json!(turn.got.len());
            self.listings.push(row);
            if matches!(turn.verdict, Verdict::Usable | Verdict::Empty) {
                merge(days.entry(quarter).or_default(), turn.got);
            }
        }
        let planned = plan(self.writer.db(), &days, rules, &window, run_date)?;
        for day in [planned.trailing, planned.forward].concat() {
            if let Err(stop) = self.ask_day(day, rules, robots.as_ref())? {
                return Ok(Some(stop));
            }
        }
        let mut held = false;
        for day in planned.older {
            if store::open_filings(self.writer.db())? >= u64::from(rules.filing_budget) {
                held = true;
                break;
            }
            if let Err(stop) = self.ask_day(day, rules, robots.as_ref())? {
                return Ok(Some(stop));
            }
        }
        let version = manifest_version()?;
        let to_ask = store::filings_to_ask(self.writer.db())?;
        self.filings_planned = to_ask.len();
        for filing in &to_ask {
            if filing.index_day < planned.exempt_from && self.filings_asked >= rules.filing_budget {
                held = true;
                continue;
            }
            let mut counted = false;
            if !filing.held {
                if let Err(stop) =
                    self.ask_manifest(filing, rules, robots.as_ref(), lag, &version)?
                {
                    return Ok(Some(stop));
                }
                self.count_asked(&mut counted);
            }
            for document in store::open_documents(self.writer.db(), &filing.accession)? {
                if let Err(stop) = self.ask_document(&document, robots.as_ref())? {
                    return Ok(Some(stop));
                }
                self.count_asked(&mut counted);
            }
        }
        Ok(held.then_some(Stop::Budget))
    }

    /// A filing counts once in `filings.asked`, at its first finished turn: a stop before any
    /// turn of it leaves it uncounted.
    fn count_asked(&mut self, counted: &mut bool) {
        if !*counted {
            self.filings_asked = self.filings_asked.saturating_add(1);
            *counted = true;
        }
    }

    /// One `documents` row: its path checked against robots.txt, then its turn. A `usable` or
    /// `permanent_failure` close sets its `seq` and, with the filing's last open row, `closed_seq`.
    fn ask_document(
        &mut self,
        document: &DocumentToAsk,
        robots: Option<&Robots>,
    ) -> Result<Result<(), Stop>, FilingsError> {
        let described = document_ask(document)?;
        if !allowed(robots, &described.url) {
            return Ok(Err(Stop::Robots(RobotsStop::Disallowed)));
        }
        let held = document.clone();
        let turn = match self.turn(described, Provenance::VendorArchive, |answer| {
            let (verdict, refusal) = document_read(answer);
            let commit = Commit {
                held: Some(held),
                ..Commit::default()
            };
            (verdict, commit, refusal)
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Err(stop)),
        };
        self.document_traffic_pages += u32::from(turn.got == Some(DOCUMENT_TRAFFIC_PAGE));
        let mut row = turn.row;
        row["accession"] = json!(document.accession);
        row["file"] = json!(document.file);
        row["refusal"] = json!(turn.got);
        self.documents.push(row);
        Ok(Ok(()))
    }

    /// One filing's manifest: its path checked against robots.txt, then its turn. A usable page
    /// commits its rows with the attempt's close; a filing `pit` cannot date ends the run after
    /// its attempt closed.
    fn ask_manifest(
        &mut self,
        filing: &ToAsk,
        rules: &Rules,
        robots: Option<&Robots>,
        lag: &MeasuredLag,
        version: &str,
    ) -> Result<Result<(), Stop>, FilingsError> {
        let described = manifest_ask(filing, &rules.version)?;
        if !allowed(robots, &described.url) {
            return Ok(Err(Stop::Robots(RobotsStop::Disallowed)));
        }
        let listed = filing.clone();
        let turn = match self.turn(described, Provenance::VendorArchive, |answer| {
            let (verdict, read) = manifest_read(answer, &listed.accession, &rules.exhibits);
            match read {
                ManifestRead::Read {
                    manifest,
                    primary,
                    exhibits,
                    days,
                } => {
                    let differs = days.filed != listed.filed_day;
                    let stated = manifest.acceptance.is_some();
                    match filed(*manifest, primary, exhibits, days, &listed, lag, version) {
                        Ok(rows) => {
                            let unread = stated && matches!(rows.valid, Published::On { .. });
                            (
                                verdict,
                                Commit {
                                    filed: Some(rows),
                                    ..Commit::default()
                                },
                                Ok((None, differs, unread)),
                            )
                        }
                        Err(why) => (Verdict::TransientFailure, Commit::default(), Err(why)),
                    }
                }
                ManifestRead::Refused(name) => {
                    (verdict, Commit::default(), Ok((Some(name), false, false)))
                }
                ManifestRead::NotRead => (verdict, Commit::default(), Ok((None, false, false))),
            }
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Err(stop)),
        };
        let (refusal, differs, unread) = turn.got?;
        self.filed_day_differs += u32::from(differs);
        self.acceptance_unread += u32::from(unread);
        let mut row = turn.row;
        row["accession"] = json!(filing.accession);
        row["refusal"] = json!(refusal);
        self.manifests.push(row);
        Ok(Ok(()))
    }

    /// One index day: its path checked against robots.txt, then its turn.
    fn ask_day(
        &mut self,
        day: NaiveDate,
        rules: &Rules,
        robots: Option<&Robots>,
    ) -> Result<Result<(), Stop>, FilingsError> {
        let described = index_ask(day, &rules.forms);
        if !allowed(robots, &described.url) {
            return Ok(Err(Stop::Robots(RobotsStop::Disallowed)));
        }
        let forms = rules.forms.clone();
        let turn = match self.turn(described, Provenance::VendorArchive, move |answer| {
            let (verdict, listed) = index_read(answer, &forms);
            let commit = Commit {
                body: None,
                index_day: Some(day),
                listed,
                data_day: index_data_day(answer),
                filed: None,
                held: None,
            };
            (verdict, commit, ())
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Err(stop)),
        };
        let mut row = turn.row;
        row["index_day"] = json!(store::day_text(day));
        self.days.push(row);
        Ok(Ok(()))
    }
}

/// The fill window and what the store already holds of its quarters.
struct Window {
    fill_start: NaiveDate,
    /// The first collect run's UTC date, or this run's: a listed day on or after it is forward.
    forward_from: NaiveDate,
    current: Quarter,
    /// The days any held listing of each quarter names, each with its newest listed write.
    held_days: BTreeMap<Quarter, Writes>,
    /// Quarters with a usable listing received after their last day and
    /// [`QUARTER_SETTLE_DAYS`]: never asked again.
    complete: BTreeSet<Quarter>,
}

impl Window {
    /// The fill reaches `fill_days` before the first collect run's UTC date, or this one's.
    fn of(writer: &Writer, rules: &Rules, run_date: NaiveDate) -> Result<Self, FilingsError> {
        Self::read(writer.db(), writer.blobs(), rules, run_date)
    }

    fn read(
        db: &rusqlite::Connection,
        blobs: &vault_core::blobs::BlobStore,
        rules: &Rules,
        run_date: NaiveDate,
    ) -> Result<Self, FilingsError> {
        let forward_from = match store::collect_starts(db, None)?.first() {
            Some(started) => instant(started)?.date_naive(),
            None => run_date,
        };
        let fill_start = fill_start(forward_from, rules.fill_days)?;
        let current = Quarter::of(run_date.pred_opt().unwrap_or(run_date));
        let mut held_days: BTreeMap<Quarter, Writes> = BTreeMap::new();
        let mut complete = BTreeSet::new();
        let labels: BTreeMap<String, Quarter> = quarters_to_ask(fill_start, current, &complete)?
            .into_iter()
            .map(|quarter| (quarter.label(), quarter))
            .collect();
        for held in store::held_listings(db, store::Known::Closed)? {
            let Some(quarter) = labels.get(&held.quarter) else {
                continue;
            };
            let days = listed_writes(&store::read_blob(blobs, &held.blob)?, DAILY_INDEX).map_err(
                |why| FilingsError::Unparseable {
                    what: format!("the stored listing of {}", held.quarter),
                    why: why.to_string(),
                },
            )?;
            let settled = quarter.last_day() + Days::new(QUARTER_SETTLE_DAYS);
            if held.usable && instant(&held.received)?.date_naive() > settled {
                complete.insert(*quarter);
            }
            merge(held_days.entry(*quarter).or_default(), days);
        }
        Ok(Self {
            fill_start,
            forward_from,
            current,
            held_days,
            complete,
        })
    }
}

/// Each listed day with the newest write any listing of it states.
pub(crate) type Writes = BTreeMap<NaiveDate, DateTime<Utc>>;

pub(crate) fn merge(held: &mut Writes, listed: Vec<Written>) {
    for (day, written) in listed {
        let newest = held.entry(day).or_insert(written);
        *newest = (*newest).max(written);
    }
}

/// The index days a run asks from the listed days of every quarter and the attempts held.
fn plan(
    db: &rusqlite::Connection,
    listed: &BTreeMap<Quarter, Writes>,
    rules: &Rules,
    window: &Window,
    run_date: NaiveDate,
) -> Result<DaysToAsk, FilingsError> {
    let writes: Writes = listed.values().flatten().map(|(d, w)| (*d, *w)).collect();
    let days: BTreeSet<NaiveDate> = writes.keys().copied().collect();
    let attempts = store::index_attempts(db, store::Known::Closed)?;
    let states = day_states(&attempts, &rules.forms, BODY_LIMIT);
    let rewritten = rewritten_days(&writes, &attempts)?;
    Ok(days_to_ask(
        &days,
        &states,
        &rewritten,
        window.fill_start,
        window.forward_from,
        run_date,
    ))
}

/// `fill_days` before `first`, or the error naming a window the calendar does not hold.
pub(crate) fn fill_start(first: NaiveDate, fill_days: u32) -> Result<NaiveDate, FilingsError> {
    first
        .checked_sub_days(Days::new(u64::from(fill_days)))
        .ok_or_else(|| FilingsError::FillWindow(format!("{fill_days} days before {first}")))
}

/// The lag every filing of the run is dated by, as the report states it.
fn lag_of(lag: &MeasuredLag) -> Value {
    json!({"probe_id": lag.probe_id, "seconds": lag.seconds})
}

/// `LagChanged` when the store's previous run was written under another lag (owner decision
/// 2026-11-29); a store's first run records its lag.
fn refuse_another_lag(db: &rusqlite::Connection, lag: &MeasuredLag) -> Result<(), FilingsError> {
    match store::previous_run_lag(db)? {
        Some((previous_run, probe_id, seconds))
            if probe_id != lag.probe_id || seconds != lag.seconds =>
        {
            Err(FilingsError::LagChanged {
                previous_run,
                read: lag_of(lag),
                written: json!({"probe_id": probe_id, "seconds": seconds}),
            })
        }
        _ => Ok(()),
    }
}

/// `filing_contract::manifest_version`, or `input_unparseable` naming it.
fn manifest_version() -> Result<String, FilingsError> {
    filing_contract::manifest_version()
        .map(|version| version.hex().to_owned())
        .map_err(|why| FilingsError::Unparseable {
            what: "manifest_version".to_owned(),
            why: why.to_string(),
        })
}

/// The manifests and the held manifests' documents (`<accession>/<file>`) a run would ask from the
/// store as it holds them: every filing of an exempt day, and older days' filings while under the
/// budget, in the run's order; a filing counts once.
fn filing_plan(
    db: &rusqlite::Connection,
    exempt_from: NaiveDate,
    budget: u32,
) -> Result<(Vec<String>, Vec<String>), FilingsError> {
    let mut asked: u32 = 0;
    let (mut manifests, mut documents) = (Vec::new(), Vec::new());
    for filing in store::filings_to_ask(db)? {
        if filing.index_day < exempt_from && asked >= budget {
            continue;
        }
        asked = asked.saturating_add(1);
        if !filing.held {
            manifests.push(filing.accession.clone());
        }
        for document in store::open_documents(db, &filing.accession)? {
            documents.push(format!("{}/{}", document.accession, document.file));
        }
    }
    Ok((manifests, documents))
}

/// A stored instant, or `input_unparseable` naming it.
pub fn instant(text: &str) -> Result<DateTime<Utc>, FilingsError> {
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|why| FilingsError::Unparseable {
            what: format!("the stored instant {text:?}"),
            why: why.to_string(),
        })
}

/// One run. A robots stop, the traffic 403 stop and a gate refusal are errors carrying the
/// report; every other run answers its report with exit 0, or 8 for a failed request or the
/// deadline.
pub fn run(ask: &Ask, exchange: &dyn Exchange, clock: &dyn Clock) -> Result<Report, FilingsError> {
    let started = clock.now();
    let run_id = format!("{RUN_PREFIX}-{}", started.format(RUN_ID_FORMAT));
    if ask.dry_run {
        return planned(ask, &run_id, started);
    }
    let run = RunId::new(run_id.clone());
    let mut writer = Writer::open(&ask.store, &run)?;
    refuse_another_lag(writer.db(), &ask.lag)?;
    let (swept_attempts, swept_runs) = writer.sweep(started)?;
    writer.start_run(started, ask.rules.filing_budget, &ask.lag)?;
    let mut driver = Driver {
        writer,
        exchange,
        clock,
        deadline: ask.deadline,
        run,
        ordinal: 0,
        failed: 0,
        traffic_403s: 0,
        robots: Value::Null,
        listings: Vec::new(),
        days: Vec::new(),
        manifests: Vec::new(),
        documents: Vec::new(),
        filings_planned: 0,
        filings_asked: 0,
        filed_day_differs: 0,
        acceptance_unread: 0,
        document_traffic_pages: 0,
        traffic_pages: 0,
    };
    let stop = match driver.collect(&ask.rules, &ask.lag, started.date_naive()) {
        Ok(_) if driver.traffic_403s >= TRAFFIC_403_STOP => Some(Stop::Traffic403),
        Ok(stop) => stop,
        Err(why) => {
            let exit = why.code().exit();
            return driver
                .writer
                .finish_run(clock.now(), exit, Some(STOPPED_BY_ERROR), None)
                .and(Err(why));
        }
    };
    let code = match (&stop, driver.failed) {
        (Some(Stop::Robots(_)), _) => Some(ErrorCode::RobotsStopped),
        (Some(Stop::Traffic403), _) => Some(ErrorCode::TrafficStopped),
        (Some(Stop::Gate { .. }), _) => Some(ErrorCode::GateRefused),
        (Some(Stop::Deadline | Stop::Budget), _) | (None, 1..) => Some(ErrorCode::PartialCollect),
        (None, 0) => None,
    };
    let exit = code.map_or(0, ErrorCode::exit);
    let counts = driver.writer.run_counts()?;
    driver.writer.finish_run(
        clock.now(),
        exit,
        stop.as_ref().map(Stop::name),
        Some(counts),
    )?;
    let value = json!({
        "schema": COLLECT_SCHEMA,
        "run_id": run_id,
        "at": store::stamp(started),
        "dry_run": false,
        "deadline": ask.deadline.map(store::stamp),
        "swept": {"attempts": swept_attempts, "runs": swept_runs},
        "robots": driver.robots,
        "listings": driver.listings,
        "days": driver.days,
        "manifests": driver.manifests,
        "documents": driver.documents,
        "budget": {"budget": ask.rules.filing_budget, "planned": counts.planned},
        "filings": {
            "to_ask": driver.filings_planned,
            "asked": driver.filings_asked,
            "closed": counts.closed,
            "left_open": counts.left_open,
            "filed_day_differs": driver.filed_day_differs,
            "acceptance_unread": driver.acceptance_unread,
            "traffic_pages": driver.document_traffic_pages,
        },
        "traffic_pages": driver.traffic_pages,
        "lag": lag_of(&ask.lag),
        "stopped_by": stop.as_ref().map(Stop::name),
        "changed": true,
        "exit": {
            "code": exit,
            "error_code": code.map(ErrorCode::name),
            "retryable": code.is_some_and(ErrorCode::retryable),
        },
    });
    match stop {
        Some(Stop::Robots(reason)) => Err(FilingsError::RobotsStopped {
            reason: reason.reason(),
            report: value,
        }),
        Some(Stop::Traffic403) => Err(FilingsError::TrafficStopped {
            count: driver.traffic_403s,
            report: value,
        }),
        Some(Stop::Gate { attempt_id, why }) => Err(FilingsError::GateRefused {
            attempt_id,
            why,
            report: value,
        }),
        Some(Stop::Deadline | Stop::Budget) | None => Ok(Report { value, exit }),
    }
}

/// `--dry-run`: the quarters, days, manifests and held manifests' documents a run would ask from what the store holds, read
/// only; no store is created, no lease taken and nothing sent. `store` says whether `--store` held
/// one. Older days are planned only while the open filings are under the budget; how many a run
/// then asks before it reaches the budget is known only from the days' answers. The manifests are
/// those of filings the store already lists: a day the run asks lists more.
fn planned(ask: &Ask, run_id: &str, started: DateTime<Utc>) -> Result<Report, FilingsError> {
    let run_date = started.date_naive();
    let current = Quarter::of(run_date.pred_opt().unwrap_or(run_date));
    let (store, quarters, days, filings, open) = match store::open_read(&ask.store) {
        Err(FilingsError::Absent(_)) => {
            let fill_start = fill_start(run_date, ask.rules.fill_days)?;
            (
                STORE_ABSENT,
                quarters_to_ask(fill_start, current, &BTreeSet::new())?,
                Vec::new(),
                (Vec::new(), Vec::new()),
                0,
            )
        }
        Err(other) => return Err(other),
        Ok(db) => {
            refuse_another_lag(&db, &ask.lag)?;
            let blobs = vault_core::blobs::BlobStore::new(
                ask.store.join(store::BLOBS),
                store::WRITE_POLICY,
            );
            let window = Window::read(&db, &blobs, &ask.rules, run_date)?;
            let planned = plan(&db, &window.held_days, &ask.rules, &window, run_date)?;
            let open = store::open_filings(&db)?;
            let older = if open < u64::from(ask.rules.filing_budget) {
                planned.older
            } else {
                Vec::new()
            };
            let filings = filing_plan(&db, planned.exempt_from, ask.rules.filing_budget)?;
            (
                STORE_HELD,
                quarters_to_ask(window.fill_start, window.current, &window.complete)?,
                [planned.trailing, planned.forward, older].concat(),
                filings,
                open,
            )
        }
    };
    let (manifests, documents) = filings;
    let value = json!({
        "schema": COLLECT_SCHEMA,
        "run_id": run_id,
        "at": store::stamp(started),
        "dry_run": true,
        "deadline": ask.deadline.map(store::stamp),
        "store": store,
        "planned": {
            "listings": quarters.iter().map(|quarter| quarter.label()).collect::<Vec<String>>(),
            "days": days.into_iter().map(store::day_text).collect::<Vec<String>>(),
            "manifests": manifests,
            "documents": documents,
        },
        "budget": {"budget": ask.rules.filing_budget, "planned": open},
        "lag": lag_of(&ask.lag),
        "changed": false,
        "exit": {"code": 0, "error_code": null, "retryable": false},
    });
    Ok(Report { value, exit: 0 })
}
