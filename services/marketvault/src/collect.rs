//! `marketvault sessions collect`: one ledgered conversation with the price vendor
//! (architecture.md section 13.4). Order: the calendar check, the lease, the sweep, the run row,
//! robots.txt, then each missing session in the plan's order. No in-run retry. What each answer
//! does to its session and to the run is section 13.4's answer table and its `outside_history`
//! rule. No request is reserved after the run's deadline. A dry run plans and does nothing else.

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use massive::{Grouped, Status};
use pit::ObservationTime;
use serde_json::{json, Value};
use vendor_wire::credential::Secret;
use vendor_wire::robots::{allows_url, rules_for_a_run, verdict_of, Robots, RunStop};
use vendor_wire::{
    received, AttemptId, Baseline, BudgetError, Clock, Counts, Credentials, Exchange, Outcome,
    PaceRoot, Provenance, RawResponse, Request, RequestPhase, Reservation, RunId, SendFailure,
    SourceId, TargetWindow, TransportError, TransportProfile, Unreserved, Verdict, Wire,
};

use crate::calendar::Calendar;
use crate::error::{ErrorCode, MarketError};
use crate::plan::{self, Asked};
use crate::store::{
    self, Ask as Described, Body, Commit, Kind, Outside, Refusal, RunCounts, Writer,
};

/// The report's schema, a run's and a dry run's alike. What each member states: architecture.md
/// section 13.8, "Step 3a-2 as built".
pub const COLLECT_SCHEMA: &str = "marketvault.collect/1";
/// The ledger's source of every request of this context.
pub const SOURCE: &str = "massive_daily";
/// 8 MiB: 6 times the largest body measured, 1,390,686 B (section 13.2).
pub const BODY_LIMIT: u64 = 8 * 1_024 * 1_024;
/// The predecessor's floor for the same request: the smallest of its 523 sessions had 10,579
/// rows (its count of 2026-10-14, section 13.4).
pub const ROW_FLOOR: usize = 5_000;
/// Section 13.3's request: raw bars, since an adjusted series is adjusted as of its fetch.
pub const ADJUSTED: bool = false;
/// Section 13.3: OTC names have no source by the registered rule.
pub const INCLUDE_OTC: bool = false;
/// A run stops at this many answers in a row that each left its own session missing. Fixed in
/// the step's plan on 2026-12-28, before any answer of the vendor was read by this command.
pub const REFUSALS_IN_A_ROW: usize = 3;
/// `--limit` without a value.
pub const DEFAULT_LIMIT: usize = 50;
const RUN_PREFIX: &str = "sessions";
const RUN_ID_FORMAT: &str = "%Y%m%dT%H%M%S%.6fZ";
/// `runs.stopped_by` of a run an error ended: its `exit` is the error code's.
const STOPPED_BY_ERROR: &str = "error";

#[derive(Debug, Clone)]
pub struct Ask {
    pub store: PathBuf,
    pub calendar: Calendar,
    /// No request is reserved after it; `None` is no deadline.
    pub deadline: Option<Deadline>,
    /// How many sessions of the report's `plan`, and how many attempts of its `unusable`, it lists.
    pub limit: usize,
}

/// The instant after which a run reserves no request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deadline {
    At(DateTime<Utc>),
    /// This many seconds after the run's start: a unit's form.
    After(u32),
}

impl Deadline {
    fn of_a_run_started(self, started: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            Self::At(at) => at,
            Self::After(seconds) => started + TimeDelta::seconds(seconds.into()),
        }
    }
}

/// The vendor's profile under this context's body limit.
#[must_use]
pub fn transport() -> TransportProfile {
    massive::transport(BODY_LIMIT)
}

/// The vendor's transport and the key under the vendor's credential name. The key is held by
/// the `Wire` alone: `run` takes an `Exchange` and never sees it.
#[must_use]
pub fn wire_for(key: &Secret, pace_root: &PaceRoot) -> Wire {
    Wire::new(
        transport(),
        Credentials::default().with(
            massive::KEY_CREDENTIAL,
            massive::authorization(key.expose()),
        ),
        pace_root,
        &SourceId::new(SOURCE),
    )
}

fn request(ask: &Described, provenance: Provenance, keyed: bool) -> Request {
    Request {
        source: SourceId::new(SOURCE),
        target_window: TargetWindow::new(ask.window()),
        phase: RequestPhase::Index,
        provenance,
        url: ask.url.clone(),
        headers: if keyed {
            vec![massive::authorization_header()]
        } else {
            Vec::new()
        },
        params: Vec::new(),
    }
}

/// The robots.txt request: it names no key.
#[must_use]
pub fn robots_request() -> (Described, Request) {
    let described = Described {
        kind: Kind::Robots,
        target: massive::HOST.to_owned(),
        url: massive::robots_url(),
    };
    let request = request(&described, Provenance::LiveIngest, false);
    (described, request)
}

/// One session's request: `vendor_archive`, since every session is asked days after it closed.
#[must_use]
pub fn session_request(session: NaiveDate) -> (Described, Request) {
    let described = Described {
        kind: Kind::GroupedDaily,
        target: store::day_text(session),
        url: massive::grouped_daily_url(session, ADJUSTED, INCLUDE_OTC),
    };
    let request = request(&described, Provenance::VendorArchive, true);
    (described, request)
}

/// What a run answered: the report, and the exit for a run that was not stopped by an error.
#[derive(Debug)]
pub struct Report {
    pub value: Value,
    pub exit: u8,
}

/// Why a run stopped before its plan ended.
#[derive(Debug)]
enum Stop {
    /// `refused` when robots.txt said no, so a later run would be told the same.
    Robots { why: RunStop, refused: bool },
    Gate {
        attempt_id: String,
        why: BudgetError,
    },
    /// A reservation past the run's deadline, or a gate wait owed past it: the report's
    /// `past_deadline`.
    Deadline(Value),
    /// An answer the run does not go on after: the table's stop rows, and a 403
    /// `NOT_AUTHORIZED` the run could not prove.
    Answer { permanent: bool },
    /// The last of [`REFUSALS_IN_A_ROW`].
    ThirdRefusal,
}

impl Stop {
    /// An answer that is no 200 and no 404 says no when its verdict is `permanent`, as a 401 or a
    /// 403 is; a 429, a 5xx and a transport error are an outage.
    const fn robots(why: RunStop, permanent: bool) -> Self {
        let refused = match why {
            RunStop::Disallowed | RunStop::Unparseable | RunStop::CrawlDelayOverInterval => true,
            RunStop::NotAnswered => permanent,
        };
        Self::Robots { why, refused }
    }

    /// `runs.stopped_by`: an answer stops the run under its verdict's name, the third refusal in
    /// a row under its own.
    const fn name(&self) -> &'static str {
        match self {
            Self::Robots { .. } => "robots",
            Self::Gate { .. } => "gate_refused",
            Self::Deadline(_) => "deadline",
            Self::Answer { permanent: true } => "refused",
            Self::Answer { permanent: false } => "transient",
            Self::ThirdRefusal => "third_refusal",
        }
    }
}

type Answer = Result<RawResponse, TransportError>;

/// How a grouped-daily answer reads under this context's rules.
struct Read {
    verdict: Verdict,
    rows: Option<usize>,
    refusal: Option<Refusal>,
    /// Why a body is unparseable, from the vendor crate's closed list.
    reason: Option<&'static str>,
}

/// Why a body with rows holds no session: what it states of itself, then the floor. A body
/// with no `adjusted` member does not state the value asked.
fn refusal_of(stated: massive::Rows) -> Option<Refusal> {
    if !stated.status_ok {
        Some(Refusal::StatusNotOk)
    } else if stated.adjusted != Some(ADJUSTED) {
        Some(Refusal::AdjustedNotAsAsked)
    } else if stated.count < ROW_FLOOR {
        Some(Refusal::UnderFloor)
    } else {
        None
    }
}

/// Section 13.4's answer table: the attempt's verdict and why the answer holds no session.
fn read_session(answer: &Answer) -> Read {
    let not_held = |verdict, refusal| Read {
        verdict,
        rows: None,
        refusal,
        reason: None,
    };
    match massive::status_of(answer) {
        Status::Body(body) => match massive::grouped_daily(body) {
            Grouped::Rows(stated) => Read {
                rows: Some(stated.count),
                ..match refusal_of(stated) {
                    None => not_held(Verdict::Usable, None),
                    refusal => not_held(Verdict::TransientFailure, refusal),
                }
            },
            Grouped::ResultsAbsent => {
                not_held(Verdict::TransientFailure, Some(Refusal::ResultsAbsent))
            }
            Grouped::Unparseable(why) => Read {
                reason: Some(why.name()),
                ..not_held(Verdict::TransientFailure, Some(Refusal::Unparseable))
            },
        },
        Status::OverLimit => not_held(Verdict::PermanentFailure, Some(Refusal::OverLimit)),
        Status::NotAuthorized => not_held(Verdict::PermanentFailure, Some(Refusal::NotAuthorized)),
        Status::Refused => not_held(Verdict::PermanentFailure, Some(Refusal::Refused)),
        Status::Transient => not_held(Verdict::TransientFailure, None),
    }
}

/// One attempt's close as the report states it, and what its reader took from the answer.
struct Turn<T> {
    attempt_id: AttemptId,
    row: Value,
    status: Option<u16>,
    got: T,
}

/// A session attempt whose answer held nothing.
struct Unusable {
    row: Value,
    session: NaiveDate,
    status: Option<u16>,
    permanent: bool,
}

/// What the run does after a session's answer that did not stop it.
enum After {
    Held,
    /// The session stays missing, or closed `outside_history` in its own attempt.
    GoOn,
    /// A 403 `NOT_AUTHORIZED` the run cannot prove yet: the newest session not asked is next.
    Unproved(AttemptId),
}

struct Driver<'a> {
    writer: Writer,
    exchange: &'a dyn Exchange,
    clock: &'a dyn Clock,
    deadline: Option<DateTime<Utc>>,
    run: RunId,
    ordinal: u32,
    limit: usize,
    robots: Value,
    asked: usize,
    held: usize,
    closed_outside: usize,
    /// The answers that held nothing, by verdict: the exit table reads both.
    permanent: usize,
    transient: usize,
    /// Answers since the last session held or closed that each left its own session missing.
    in_a_row: usize,
    /// [`store::oldest_asked_inside`] at the run's start, lowered by each session the run asks
    /// and read again after a close, which may be of the day it names.
    oldest_asked: Option<NaiveDate>,
    /// The newest session this run holds: what proves the key is served.
    newest_held_here: Option<NaiveDate>,
    /// The first `limit` session attempts whose answer held nothing.
    unusable: Vec<Value>,
    /// The last of them, whatever the limit.
    last_unusable: Option<Unusable>,
    /// The attempt whose answer stopped the run.
    stopped: Value,
}

impl Driver<'_> {
    fn now(&self) -> ObservationTime {
        ObservationTime::new(self.clock.now())
    }

    fn abandon(&mut self, attempt_id: &AttemptId) -> Result<(), MarketError> {
        let at = self.now();
        let run = self.run.clone();
        drop(vendor_wire::abandon(
            &mut self.writer,
            attempt_id.clone(),
            at,
            &run,
        )?);
        Ok(())
    }

    /// One request: reserved under the deadline, its row opened before the socket, sent, its
    /// body stored before `read` parses it, and closed with what `read` committed. `Err(Stop)`
    /// leaves no open row: a reservation past the deadline opens none.
    fn turn<T>(
        &mut self,
        described: Described,
        request: &Request,
        read: impl FnOnce(&Answer) -> (Verdict, Commit, T),
    ) -> Result<Result<Turn<T>, Stop>, MarketError> {
        match self.exchange.reserve(request, self.clock, self.deadline) {
            Ok(Reservation::Go) => {}
            Ok(Reservation::PastDeadline { go_at, by_server }) => {
                return Ok(Err(Stop::Deadline(json!({
                    "go_at": store::stamp(go_at),
                    "by_server": by_server,
                    "owed_ms": null,
                    "left_ms": null,
                }))));
            }
            Err(Unreserved::CredentialMissing(name)) => return Err(MarketError::Credential(name)),
            Err(Unreserved::Budget(why)) => return Err(why.into()),
        }
        let opened_at = self.now();
        let mut slot = self
            .writer
            .open_slot(described, request, self.ordinal, opened_at)?;
        self.ordinal += 1;
        let attempt_id = slot.attempt_id().clone();
        let permit = slot.take_permit()?;
        let answer: Answer = match self.exchange.send(permit, request, self.clock) {
            Ok(response) => Ok(response),
            Err(SendFailure::Transport(failed)) => Err(failed),
            Err(SendFailure::Budget(why)) if why.is_a_gate_refusal() => {
                let at = self.now();
                drop(slot.close_unsent(&mut self.writer, at)?);
                return Ok(Err(match why {
                    BudgetError::PastDeadline { owed, left } => Stop::Deadline(json!({
                        "go_at": null,
                        "by_server": null,
                        "owed_ms": u64::try_from(owed.as_millis()).unwrap_or(u64::MAX),
                        "left_ms": u64::try_from(left.as_millis()).unwrap_or(u64::MAX),
                    })),
                    why => Stop::Gate {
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
                return Err(MarketError::Credential(name));
            }
        };
        let no_rows = Counts {
            vendor_rows: 0,
            listing_unusable: 0,
            robots_disallowed: 0,
        };
        let baseline = Baseline::from_trailing_ok(&[]);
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
                    let kept_nothing =
                        Outcome::decide(&Verdict::TransientFailure, no_rows, &baseline);
                    let at = self.now();
                    drop(slot.close(&mut self.writer, kept_nothing, &answer, at)?);
                    return Err(why);
                }
            },
        };
        let (verdict, mut commit, got) = read(&answer);
        let truncated = body.as_ref().is_some_and(|body| body.truncated);
        commit.body = body;
        let counts = Counts {
            vendor_rows: commit
                .rows
                .map_or(0, |rows| u32::try_from(rows).unwrap_or(u32::MAX)),
            ..no_rows
        };
        let outcome = Outcome::decide(&verdict, counts, &baseline);
        let kind = outcome.kind();
        self.writer.stage(commit);
        let at = self.now();
        if let Err(why) = slot.close(&mut self.writer, outcome, &answer, at) {
            // The close failed and its row is open: closed `interrupted` here, nothing staged kept.
            drop(self.abandon(&attempt_id));
            return Err(why.into());
        }
        let status = match &answer {
            Ok(response) => Some(response.status()),
            Err(failed) => failed.status(),
        };
        let row = json!({
            "attempt_id": attempt_id.hex(),
            "status": status,
            "outcome": kind.name(),
            "verdict": verdict.name(),
            "truncated": truncated,
        });
        Ok(Ok(Turn {
            attempt_id,
            row,
            status,
            got,
        }))
    }

    /// robots.txt first, then each planned session in the plan's order; a plan of no session asks
    /// nothing. A 403 `NOT_AUTHORIZED` the run cannot prove is followed by the newest day not asked
    /// yet: held, it closes the refused one; anything else, or no session left, stops the run.
    fn collect(&mut self, planned: &[NaiveDate]) -> Result<Option<Stop>, MarketError> {
        if planned.is_empty() {
            return Ok(None);
        }
        let interval = transport().budget.per_host.unwrap_or_default();
        let (described, request) = robots_request();
        let robots = match self.turn(described, &request, |answer| {
            let verdict = verdict_of(answer);
            let rules = rules_for_a_run(answer, interval)
                .map_err(|why| Stop::robots(why, verdict == Verdict::PermanentFailure));
            (verdict, Commit::default(), rules)
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Some(stop)),
        };
        self.robots = robots.row;
        let reading = robots.got.as_ref().ok().and_then(Option::as_ref);
        self.robots["reading"] = json!(reading.map(|rules| rules.reading().name()));
        let rules: Option<Robots> = match robots.got {
            Ok(rules) => rules,
            Err(stop) => return Ok(Some(stop)),
        };
        let mut left: VecDeque<NaiveDate> = planned.iter().copied().collect();
        while let Some(session) = left.pop_front() {
            let answered = match self.ask_session(session, rules.as_ref(), Vec::new())? {
                Err(stop) => return Ok(Some(stop)),
                Ok(After::Held | After::GoOn) => continue,
                Ok(After::Unproved(answered)) => answered,
            };
            // Rejected: the probe among later days only. No older day is left here: one asked
            // before would precede `session`, and those never asked are asked oldest first.
            let Some(newest) = left.iter().copied().max() else {
                return Ok(Some(self.stop_here()));
            };
            left.retain(|day| *day != newest);
            let pending = vec![Outside { session, answered }];
            match self.ask_session(newest, rules.as_ref(), pending)? {
                Err(stop) => return Ok(Some(stop)),
                Ok(After::Held) => self.closed_one()?,
                Ok(After::GoOn | After::Unproved(_)) => return Ok(Some(self.stop_here())),
            }
        }
        Ok(None)
    }

    /// The run stops at the last answer that held nothing: the third in a row, or under that
    /// answer's verdict.
    fn stop_here(&mut self) -> Stop {
        let last = self.last_unusable.as_ref();
        self.stopped = last.map_or(Value::Null, |last| last.row.clone());
        if self.in_a_row >= REFUSALS_IN_A_ROW {
            return Stop::ThirdRefusal;
        }
        Stop::Answer {
            permanent: last.is_some_and(|last| last.permanent),
        }
    }

    /// A session closed `outside_history` starts the count again and leaves the days asked.
    fn closed_one(&mut self) -> Result<(), MarketError> {
        self.closed_outside += 1;
        self.in_a_row = 0;
        self.oldest_asked = store::oldest_asked_inside(self.writer.db())?;
        Ok(())
    }

    /// One session: its url checked against robots.txt, then its turn. A usable answer holds it
    /// and closes `pending` in its attempt's close; a 403 `NOT_AUTHORIZED` closes its own session
    /// there unless `preceded`, when the run holds a later one.
    fn ask_session(
        &mut self,
        session: NaiveDate,
        rules: Option<&Robots>,
        pending: Vec<Outside>,
    ) -> Result<Result<After, Stop>, MarketError> {
        let (described, request) = session_request(session);
        if !allows_url(rules, &request.url) {
            return Ok(Err(Stop::robots(RunStop::Disallowed, false)));
        }
        // Rule 5: an older day asked is not closed `outside_history`, or this day was answered 200.
        let preceded = self.oldest_asked.is_some_and(|asked| asked < session)
            || store::answered(self.writer.db(), session)?;
        let proved = !preceded && self.newest_held_here.is_some_and(|held| held > session);
        let turn = match self.turn(described, &request, |answer| {
            let read = read_session(answer);
            let usable = read.verdict == Verdict::Usable;
            let outside = match (answer, read.refusal) {
                _ if usable => pending,
                (Ok(response), Some(Refusal::NotAuthorized)) if proved => vec![Outside {
                    session,
                    answered: response.attempt_id().clone(),
                }],
                _ => Vec::new(),
            };
            let commit = Commit {
                body: None,
                rows: read.rows,
                refusal: read.refusal,
                held: usable.then_some(session),
                outside,
            };
            (read.verdict, commit, read)
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Err(stop)),
        };
        self.asked += 1;
        let read = turn.got;
        self.oldest_asked = Some(self.oldest_asked.map_or(session, |day| day.min(session)));
        if read.verdict == Verdict::Usable {
            self.held += 1;
            self.in_a_row = 0;
            self.newest_held_here = self.newest_held_here.max(Some(session));
            return Ok(Ok(After::Held));
        }
        let permanent = read.verdict == Verdict::PermanentFailure;
        self.permanent += usize::from(permanent);
        self.transient += usize::from(!permanent);
        let mut row = turn.row;
        row["session"] = json!(store::day_text(session));
        row["rows"] = json!(read.rows);
        row["refusal"] = json!(read.refusal.map(Refusal::name));
        row["reason"] = json!(read.reason);
        if self.unusable.len() < self.limit {
            self.unusable.push(row.clone());
        }
        self.last_unusable = Some(Unusable {
            row,
            session,
            status: turn.status,
            permanent,
        });
        Ok(match read.refusal {
            Some(Refusal::NotAuthorized) if proved => {
                self.closed_one()?;
                Ok(After::GoOn)
            }
            Some(Refusal::NotAuthorized) if !preceded => Ok(After::Unproved(turn.attempt_id)),
            Some(Refusal::Refused) | None => Err(self.stop_here()),
            Some(_) => {
                self.in_a_row += 1;
                if self.in_a_row < REFUSALS_IN_A_ROW {
                    Ok(After::GoOn)
                } else {
                    Err(self.stop_here())
                }
            }
        })
    }
}

/// What a run did, as its report states it. A dry run did nothing: every count 0.
#[derive(Default)]
struct Done {
    /// `None` for a dry run, which writes no run row.
    run_id: Option<String>,
    swept: (usize, usize),
    robots: Value,
    asked: usize,
    held: usize,
    closed_outside: usize,
    unusable: Vec<Value>,
    stopped_by: Option<&'static str>,
    stopped: Value,
    past_deadline: Value,
    code: Option<ErrorCode>,
}

/// The sessions of the plan no close of the run took off it.
fn left_missing(planned: &[NaiveDate], done: &Done) -> usize {
    planned
        .len()
        .saturating_sub(done.held + done.closed_outside)
}

/// The report of a run and of a dry run: the same members.
fn report(ask: &Ask, started: DateTime<Utc>, planned: &[NaiveDate], done: &Done) -> Value {
    let deadline = ask
        .deadline
        .map(|deadline| deadline.of_a_run_started(started));
    let listed: Vec<String> = planned
        .iter()
        .take(ask.limit)
        .map(|session| store::day_text(*session))
        .collect();
    json!({
        "schema": COLLECT_SCHEMA,
        "run_id": done.run_id,
        "at": store::stamp(started),
        "dry_run": done.run_id.is_none(),
        "deadline": deadline.map(store::stamp),
        "calendar": ask.calendar.named(),
        "limit": ask.limit,
        "plan": listed,
        "swept": {"attempts": done.swept.0, "runs": done.swept.1},
        "robots": done.robots,
        "sessions": {
            "planned": planned.len(),
            "asked": done.asked,
            "held": done.held,
            "closed_outside": done.closed_outside,
            "left_missing": left_missing(planned, done),
        },
        "unusable": done.unusable,
        "stopped_by": done.stopped_by,
        "stopped": done.stopped,
        "past_deadline": done.past_deadline,
        "changed": done.held > 0,
        "exit": {
            "code": done.code.map_or(0, ErrorCode::exit),
            "error_code": done.code.map(ErrorCode::name),
            "retryable": done.code.is_some_and(ErrorCode::retryable),
        },
    })
}

/// Section 13.4's exit table, read from what the run left: a robots stop and a gate refusal
/// first, then whether a session is missing, then what the run held and how its answers failed.
/// A run the deadline stopped before any answer failed is partial.
fn exit_code(stop: Option<&Stop>, missing: usize, driver: &Driver<'_>) -> Option<ErrorCode> {
    match stop {
        Some(Stop::Robots { refused: true, .. }) => Some(ErrorCode::RobotsRefused),
        Some(Stop::Robots { .. }) => Some(ErrorCode::RobotsStopped),
        Some(Stop::Gate { .. }) => Some(ErrorCode::GateRefused),
        _ if missing == 0 => None,
        _ if driver.held > 0 => Some(ErrorCode::PartialCollect),
        _ if driver.permanent > 0 => Some(ErrorCode::VendorRefusedAll),
        _ if driver.transient > 0 => Some(ErrorCode::VendorUnreachable),
        _ => Some(ErrorCode::PartialCollect),
    }
}

/// `--dry-run`: the plan from the calendar and the store read only; nothing is made, leased,
/// swept, reserved or sent. Not a run's plan in three cases: the deadline is not read; a log at
/// `user_version` 0 is refused; an attempt left open, which a run's sweep closes, is no ask yet.
pub fn dry_run(ask: &Ask, clock: &dyn Clock) -> Result<Report, MarketError> {
    let started = clock.now();
    let (closed, asked) = match store::open_read(&ask.store) {
        Ok(db) => (store::closed_sessions(&db)?, store::last_asked(&db)?),
        Err(MarketError::Absent(_)) => (BTreeSet::new(), Asked::new()),
        Err(other) => return Err(other),
    };
    let planned = plan::missing(&ask.calendar, &closed, &asked, started)?;
    Ok(Report {
        value: report(ask, started, &planned, &Done::default()),
        exit: 0,
    })
}

/// One run. A robots stop, a gate refusal and a run that held nothing and failed transiently are
/// errors carrying the report; every other run answers its report, with exit 0 or 8. The plan is
/// read once before the store is opened, so a run past the calendar's last day writes nothing.
pub fn run(ask: &Ask, exchange: &dyn Exchange, clock: &dyn Clock) -> Result<Report, MarketError> {
    let started = clock.now();
    plan::missing(&ask.calendar, &BTreeSet::new(), &Asked::new(), started)?;
    let run_id = format!("{RUN_PREFIX}-{}", started.format(RUN_ID_FORMAT));
    let run = RunId::new(run_id.clone());
    let mut writer = Writer::open(&ask.store, &run)?;
    let swept = writer.sweep(started)?;
    let closed = store::closed_sessions(writer.db())?;
    let asked = store::last_asked(writer.db())?;
    let planned = plan::missing(&ask.calendar, &closed, &asked, started)?;
    let oldest_asked = store::oldest_asked_inside(writer.db())?;
    writer.start_run(started, ask.calendar.sha256())?;
    let mut driver = Driver {
        writer,
        exchange,
        clock,
        deadline: ask
            .deadline
            .map(|deadline| deadline.of_a_run_started(started)),
        run,
        ordinal: 0,
        limit: ask.limit,
        robots: Value::Null,
        asked: 0,
        held: 0,
        closed_outside: 0,
        permanent: 0,
        transient: 0,
        in_a_row: 0,
        oldest_asked,
        newest_held_here: None,
        unusable: Vec::new(),
        last_unusable: None,
        stopped: Value::Null,
    };
    let stop = match driver.collect(&planned) {
        Ok(stop) => stop,
        Err(why) => {
            let exit = why.code().exit();
            // A run row this close cannot write is closed `interrupted` by the next sweep.
            drop(
                driver
                    .writer
                    .finish_run(clock.now(), exit, Some(STOPPED_BY_ERROR), None),
            );
            return Err(why);
        }
    };
    let mut done = Done {
        run_id: Some(run_id),
        swept,
        robots: driver.robots.take(),
        asked: driver.asked,
        held: driver.held,
        closed_outside: driver.closed_outside,
        unusable: std::mem::take(&mut driver.unusable),
        stopped_by: stop.as_ref().map(Stop::name),
        stopped: driver.stopped.take(),
        past_deadline: match &stop {
            Some(Stop::Deadline(late)) => late.clone(),
            _ => Value::Null,
        },
        code: None,
    };
    let counts = RunCounts {
        planned: planned.len(),
        held: done.held,
        closed_outside: done.closed_outside,
        left_missing: left_missing(&planned, &done),
    };
    done.code = exit_code(stop.as_ref(), counts.left_missing, &driver);
    let exit = done.code.map_or(0, ErrorCode::exit);
    driver
        .writer
        .finish_run(clock.now(), exit, done.stopped_by, Some(counts))?;
    let value = report(ask, started, &planned, &done);
    match stop {
        Some(Stop::Robots { why, refused }) => {
            let reason = why.reason();
            Err(if refused {
                MarketError::RobotsRefused {
                    reason,
                    report: value,
                }
            } else {
                MarketError::RobotsStopped {
                    reason,
                    report: value,
                }
            })
        }
        Some(Stop::Gate { attempt_id, why }) => Err(MarketError::GateRefused {
            attempt_id,
            why,
            report: value,
        }),
        _ if done.code == Some(ErrorCode::VendorUnreachable) => {
            let last = driver.last_unusable.as_ref();
            Err(MarketError::VendorUnreachable {
                failed: driver.transient,
                session: last.map_or_else(String::new, |last| store::day_text(last.session)),
                status: last.and_then(|last| last.status),
                report: value,
            })
        }
        _ => Ok(Report { value, exit }),
    }
}
