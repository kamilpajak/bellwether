//! `marketvault sessions collect`: one ledgered conversation with the price vendor
//! (architecture.md section 13.4). Order: the calendar check, the lease, the sweep, the run row,
//! robots.txt, then each missing session, oldest first. No in-run retry. A usable answer holds
//! its session; any other answer stops the run (section 13.8 step 3a-2).

use std::collections::BTreeSet;
use std::path::PathBuf;

use chrono::NaiveDate;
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
use crate::plan;
use crate::store::{self, Ask as Described, Body, Commit, Kind, Refusal, RunCounts, Writer};

/// The report's schema. `sessions.asked` counts the sessions a request was sent for, `changed`
/// says whether the run wrote a session row, and `robots.reading` names how the robots.txt body
/// read (`vendor_wire::robots::Reading`), null when no body was read as rules.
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
const RUN_PREFIX: &str = "sessions";
const RUN_ID_FORMAT: &str = "%Y%m%dT%H%M%S%.6fZ";
/// `runs.stopped_by` of a run an error ended: its `exit` is the error code's.
const STOPPED_BY_ERROR: &str = "error";

#[derive(Debug, Clone)]
pub struct Ask {
    pub store: PathBuf,
    pub calendar: Calendar,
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
    Robots(RunStop),
    Gate {
        attempt_id: String,
        why: BudgetError,
    },
    /// An answer that held no session.
    Answer {
        session: NaiveDate,
        status: Option<u16>,
        permanent: bool,
    },
}

impl Stop {
    /// `runs.stopped_by`: an answer stops the run under its verdict's name.
    const fn name(&self) -> &'static str {
        match self {
            Self::Robots(_) => "robots",
            Self::Gate { .. } => "gate_refused",
            Self::Answer {
                permanent: true, ..
            } => "refused",
            Self::Answer {
                permanent: false, ..
            } => "transient",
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

/// Section 13.4's answer table, as far as step 3a-2 reads it.
fn read_session(answer: &Answer) -> Read {
    let not_held = |verdict, refusal| Read {
        verdict,
        rows: None,
        refusal,
        reason: None,
    };
    match massive::status_of(answer) {
        Status::Body(body) => match massive::grouped_daily(body) {
            Grouped::Rows(rows) if rows >= ROW_FLOOR => Read {
                rows: Some(rows),
                ..not_held(Verdict::Usable, None)
            },
            Grouped::Rows(rows) => Read {
                rows: Some(rows),
                ..not_held(Verdict::TransientFailure, Some(Refusal::UnderFloor))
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
        Status::Refused => not_held(Verdict::PermanentFailure, Some(Refusal::Refused)),
        Status::Transient => not_held(Verdict::TransientFailure, None),
    }
}

/// One attempt's close as the report states it, and what its reader took from the answer.
struct Turn<T> {
    row: Value,
    status: Option<u16>,
    got: T,
}

struct Driver<'a> {
    writer: Writer,
    exchange: &'a dyn Exchange,
    clock: &'a dyn Clock,
    run: RunId,
    ordinal: u32,
    robots: Value,
    asked: usize,
    held: usize,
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

    /// One request: reserved, its row opened before the socket, sent, its body stored before
    /// `read` parses it, and closed with what `read` committed. `Err(Stop)` leaves no open row.
    fn turn<T>(
        &mut self,
        described: Described,
        request: &Request,
        read: impl FnOnce(&Answer) -> (Verdict, Commit, T),
    ) -> Result<Result<Turn<T>, Stop>, MarketError> {
        match self.exchange.reserve(request, self.clock, None) {
            // No deadline is handed over, so no reservation is past one.
            Ok(Reservation::Go | Reservation::PastDeadline { .. }) => {}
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
                return Ok(Err(Stop::Gate {
                    attempt_id: attempt_id.hex().to_owned(),
                    why,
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
        drop(slot.close(&mut self.writer, outcome, &answer, at)?);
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
                "truncated": truncated,
            }),
            status,
            got,
        }))
    }

    /// robots.txt first, then each planned session. A plan of no session asks nothing.
    fn collect(&mut self, planned: &[NaiveDate]) -> Result<Option<Stop>, MarketError> {
        if planned.is_empty() {
            return Ok(None);
        }
        let interval = transport().budget.per_host.unwrap_or_default();
        let (described, request) = robots_request();
        let robots = match self.turn(described, &request, |answer| {
            (
                verdict_of(answer),
                Commit::default(),
                rules_for_a_run(answer, interval),
            )
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Some(stop)),
        };
        self.robots = robots.row;
        let reading = robots.got.as_ref().ok().and_then(Option::as_ref);
        self.robots["reading"] = json!(reading.map(|rules| rules.reading().name()));
        let rules: Option<Robots> = match robots.got {
            Ok(rules) => rules,
            Err(stop) => return Ok(Some(Stop::Robots(stop))),
        };
        for session in planned {
            if let Err(stop) = self.ask_session(*session, rules.as_ref())? {
                return Ok(Some(stop));
            }
        }
        Ok(None)
    }

    /// One session: its url checked against robots.txt, then its turn. A usable answer holds it
    /// in the transaction that closes the attempt; any other answer stops the run.
    fn ask_session(
        &mut self,
        session: NaiveDate,
        rules: Option<&Robots>,
    ) -> Result<Result<(), Stop>, MarketError> {
        let (described, request) = session_request(session);
        if !allows_url(rules, &request.url) {
            return Ok(Err(Stop::Robots(RunStop::Disallowed)));
        }
        let turn = match self.turn(described, &request, |answer| {
            let read = read_session(answer);
            let commit = Commit {
                body: None,
                rows: read.rows,
                refusal: read.refusal,
                held: (read.verdict == Verdict::Usable).then_some(session),
            };
            (read.verdict, commit, read)
        })? {
            Ok(turn) => turn,
            Err(stop) => return Ok(Err(stop)),
        };
        self.asked += 1;
        let read = turn.got;
        if read.verdict == Verdict::Usable {
            self.held += 1;
            return Ok(Ok(()));
        }
        let mut row = turn.row;
        row["session"] = json!(store::day_text(session));
        row["rows"] = json!(read.rows);
        row["refusal"] = json!(read.refusal.map(Refusal::name));
        row["reason"] = json!(read.reason);
        self.stopped = row;
        Ok(Err(Stop::Answer {
            session,
            status: turn.status,
            permanent: read.verdict == Verdict::PermanentFailure,
        }))
    }
}

/// Section 13.4's exit table for a run that stops at its first answer holding nothing: a run
/// with no stop held every session it planned.
fn exit_code(stop: Option<&Stop>, held: usize) -> Option<ErrorCode> {
    match stop {
        None => None,
        Some(Stop::Robots(_)) => Some(ErrorCode::RobotsStopped),
        Some(Stop::Gate { .. }) => Some(ErrorCode::GateRefused),
        Some(Stop::Answer { .. }) if held > 0 => Some(ErrorCode::PartialCollect),
        Some(Stop::Answer {
            permanent: true, ..
        }) => Some(ErrorCode::VendorRefusedAll),
        Some(Stop::Answer {
            permanent: false, ..
        }) => Some(ErrorCode::VendorUnreachable),
    }
}

/// One run. A robots stop, a gate refusal and a run that held nothing and failed transiently are
/// errors carrying the report; every other run answers its report, with exit 0 or 8. The plan is
/// read once before the store is opened, so a run past the calendar's last day writes nothing.
pub fn run(ask: &Ask, exchange: &dyn Exchange, clock: &dyn Clock) -> Result<Report, MarketError> {
    let started = clock.now();
    plan::missing(&ask.calendar, &BTreeSet::new(), started)?;
    let run_id = format!("{RUN_PREFIX}-{}", started.format(RUN_ID_FORMAT));
    let run = RunId::new(run_id.clone());
    let mut writer = Writer::open(&ask.store, &run)?;
    let (swept_attempts, swept_runs) = writer.sweep(started)?;
    let planned = plan::missing(&ask.calendar, &writer.closed_sessions()?, started)?;
    writer.start_run(started, ask.calendar.sha256())?;
    let mut driver = Driver {
        writer,
        exchange,
        clock,
        run,
        ordinal: 0,
        robots: Value::Null,
        asked: 0,
        held: 0,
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
    let counts = RunCounts {
        planned: planned.len(),
        held: driver.held,
        left_missing: planned.len().saturating_sub(driver.held),
    };
    let code = exit_code(stop.as_ref(), driver.held);
    let exit = code.map_or(0, ErrorCode::exit);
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
        "calendar": {
            "sha256": ask.calendar.sha256(),
            "first": store::day_text(ask.calendar.first()),
            "last": store::day_text(ask.calendar.last()),
        },
        "swept": {"attempts": swept_attempts, "runs": swept_runs},
        "robots": driver.robots,
        "sessions": {
            "planned": counts.planned,
            "asked": driver.asked,
            "held": counts.held,
            "left_missing": counts.left_missing,
        },
        "stopped_by": stop.as_ref().map(Stop::name),
        "stopped": driver.stopped,
        "changed": counts.held > 0,
        "exit": {
            "code": exit,
            "error_code": code.map(ErrorCode::name),
            "retryable": code.is_some_and(ErrorCode::retryable),
        },
    });
    match stop {
        Some(Stop::Robots(reason)) => Err(MarketError::RobotsStopped {
            reason: reason.reason(),
            report: value,
        }),
        Some(Stop::Gate { attempt_id, why }) => Err(MarketError::GateRefused {
            attempt_id,
            why,
            report: value,
        }),
        Some(Stop::Answer {
            session, status, ..
        }) if code == Some(ErrorCode::VendorUnreachable) => Err(MarketError::VendorUnreachable {
            session: store::day_text(session),
            status,
            report: value,
        }),
        Some(Stop::Answer { .. }) | None => Ok(Report { value, exit }),
    }
}
