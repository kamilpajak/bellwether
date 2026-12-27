//! `collect`'s queue and its stored payload over a real `Wire` on the loopback: the seven tests
//! that need this crate's private queue and `vendor-wire`'s socket both. The `Wire` over a
//! recording sleeper, the test clocks, the sink and the server are `vendor-wire`'s `testing`
//! modules, which exist under `loopback-only` alone (architecture.md section 13.7).

use std::path::Path;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use canon::FileDigest;
use vendor_wire::clock::testing::{StepClock, WaitRecorder, WaitedClock};
use vendor_wire::ledger::testing::{at, Recorder};
use vendor_wire::wire::testing::{answered_by, serve_answers, with_sleeper, TEST_TIMEOUT};

use crate::budget::RequestBudget;
use crate::clock::{Clock, LockAnswer, Sleeper};
use crate::collect::{HostQueue, Payload, Queued, Step, Turns};
use crate::ledger::{AttemptSlot, SendPermit};
use crate::provider::Provenance;
use crate::request::{
    CredentialRef, HeaderName, HeaderValue, Request, RequestPhase, RunId, SourceId, TargetWindow,
};
use crate::wire::{Credentials, SendFailure, Timeouts, TransportProfile, Wire};

type Checked = Result<(), Box<dyn std::error::Error>>;

const CONTACT: &str = "sec_contact";
const CONTACT_ADDRESS: &str = "bellwether contact@example.test";
const ACCEPT: &str = "Accept";
const PLAIN_TEXT: &str = "text/plain";
/// Port 1 on the loopback refuses at once, so no test here waits on a network.
const REFUSED: &str = "http://127.0.0.1:1/never";
const SOURCE: &str = "edgar_press";
const WINDOW: &str = "2026-11-10";
const RUN: &str = "run-2026-11-10T13:00:00Z";
const FIRST_ATTEMPT: u32 = 0;
const OPENED_AT: &str = "2026-11-10T13:00:00Z";
const RESERVED_AT: &str = "2026-11-10T13:00:00Z";
const REQUESTED_AT: &str = "2026-11-10T13:00:01Z";
const RECEIVED_AT: &str = "2026-11-10T13:00:02Z";
const TEST_BODY_LIMIT: u64 = 1_024;
/// The pace under test, kept distinct from the vendor's so a test reads as its own arithmetic.
const TEST_INTERVAL: Duration = Duration::from_millis(100);
const PACE_DIR: &str = "pace";
/// Any roster bytes: these tests are about the socket.
const ROSTER: &[u8] = b"{\"320193\":\"AAPL\"}";
const OK_HEAD: &str = "200 OK";
const RETRY_AFTER_SECONDS: &str = "429 Too Many Requests\r\nRetry-After: 120";
const OVER_THE_LIMIT_WITH_RETRY_AFTER: &str = "503 Service Unavailable\r\nRetry-After: 120";
const BARE_503: &str = "503 Service Unavailable";
const RETRY_AFTER_JSON: &str = "[[\"retry-after\",\"120\"]]";
/// Section 11.1's open-web floor, so the arithmetic below reads as the vendor's.
const FLOOR: Duration = Duration::from_secs(10);
const LOOPBACK_IP: &str = "127.0.0.1";
const LOOPBACK_NAME: &str = "localhost";
const LOOPBACK_HOST_PACE_FILE: &str = "127.0.0.1.per-host";
const TWENTY_FIVE_S_LATER: &str = "2026-11-10T13:00:25Z";
const TWO_SECONDS: Duration = Duration::from_secs(2);
/// `FLOOR` doubled once after the grant, less `TWO_SECONDS`.
const EIGHTEEN_SECONDS: Duration = Duration::from_secs(18);
/// `FLOOR` doubled once after the grant, as a pace file holds it.
const DOUBLED_FLOOR_STAMPED: &str = "2026-11-10T13:00:20.000000Z";

fn contact() -> HeaderValue {
    HeaderValue::FromCredential(CredentialRef::new(CONTACT))
}

fn profile() -> TransportProfile {
    TransportProfile {
        user_agent: contact(),
        timeouts: Timeouts {
            global: TEST_TIMEOUT,
            per_call: TEST_TIMEOUT,
            resolve: TEST_TIMEOUT,
            connect: TEST_TIMEOUT,
            send_request: TEST_TIMEOUT,
            await_100: TEST_TIMEOUT,
            send_body: TEST_TIMEOUT,
            recv_response: TEST_TIMEOUT,
            recv_body: TEST_TIMEOUT,
        },
        body_limit: TEST_BODY_LIMIT,
        budget: RequestBudget {
            min_interval: Some(TEST_INTERVAL),
            per_host: None,
        },
    }
}

/// Open-web's shape since owner decision 1 of 2026-11-17: a host pace and no per-IP one.
fn hosts_only_profile() -> TransportProfile {
    let mut hosts_only = profile();
    hosts_only.budget = RequestBudget {
        min_interval: None,
        per_host: Some(FLOOR),
    };
    hosts_only
}

fn request() -> Request {
    Request {
        source: SourceId::new(SOURCE),
        target_window: TargetWindow::new(WINDOW),
        phase: RequestPhase::Index,
        provenance: Provenance::LiveIngest,
        url: REFUSED.to_owned(),
        universe_version: FileDigest::of(ROSTER),
        listed_date: None,
        names_ticker: false,
        hosts_version: None,
        extract_version: None,
        headers: vec![(
            HeaderName::new(ACCEPT),
            HeaderValue::Literal(PLAIN_TEXT.to_owned()),
        )],
        params: Vec::new(),
    }
}

/// Every `Wire` a test builds pays its pace into `store` and records its waits instead of
/// taking them, so the suite's own wall clock is not part of any assertion.
fn wire(credentials: Credentials, store: &Path, waits: &WaitRecorder) -> Wire {
    with_sleeper(
        profile(),
        credentials,
        store,
        &SourceId::new(SOURCE),
        Box::new(waits.clone()),
    )
}

fn held() -> Credentials {
    Credentials::default().with(CONTACT, CONTACT_ADDRESS)
}

fn permit(sink: &mut Recorder, ordinal: u32) -> Option<SendPermit> {
    let run = RunId::new(RUN);
    AttemptSlot::open(sink, &request().wire(), &run, ordinal, at(OPENED_AT))
        .ok()?
        .take_permit()
        .ok()
}

/// P9: a 429's `Retry-After` reaches the `payloads` row's headers, `Payload::stored`'s output.
#[test]
fn a_429_s_retry_after_is_kept_in_the_payload_headers() -> Checked {
    let (url, served) = serve_answers(vec![RETRY_AFTER_SECONDS.to_owned()])?;
    let store = tempfile::tempdir()?;
    let mut sink = Recorder::default();
    let Some(permit) = permit(&mut sink, FIRST_ATTEMPT) else {
        return Err("no permit".into());
    };
    let asked = Request { url, ..request() };
    let clock = StepClock::over(&[RESERVED_AT, REQUESTED_AT, RECEIVED_AT]);
    let answer = match wire(held(), store.path(), &WaitRecorder::default()).send(
        permit,
        &asked.wire(),
        &clock,
    ) {
        Ok(answer) => Ok(answer),
        Err(SendFailure::Transport(failed)) => Err(failed),
        Err(other) => return Err(format!("{other:?}").into()),
    };
    let stored = Payload::stored(&asked, &answer, |_| Ok::<_, String>(String::new()))?;
    assert_eq!(
        (
            answered_by(served)?,
            stored.map(|payload| payload.headers.to_json())
        ),
        (1, Some(RETRY_AFTER_JSON.to_owned()))
    );
    Ok(())
}

/// `inet_aton`'s short form of `127.0.0.1`: a third loopback host name, so a third pace file.
const LOOPBACK_SHORT: &str = "127.1";
const TIMEOUT_HEAD: &str = "408 Request Timeout";
/// The statuses the test loop retries, as `collect` classes a 408 and a 503 transient.
const RETRIED_STATUSES: [u16; 2] = [408, 503];
/// Three waits of one `FLOOR`: every host's first page, its second, then host A's retry.
const ROUND_ROBIN_WAITED: Duration = Duration::from_secs(30);
/// The 120 s hold, and the `FLOOR` before the answer that asked for it.
const HELD_WAITED: Duration = Duration::from_secs(130);
const HOLD_LESS_THREE_FLOORS: Duration = Duration::from_secs(90);
const DOUBLED_FLOOR: Duration = Duration::from_secs(20);

/// A loopback host: the heads its server answers in order, and how many pages its index lists.
type Host<'a> = (&'a [&'a str], usize);

/// What [`driven`] saw.
struct Driven {
    /// Every wait the `Wire` took, in order: for a slot, or at a send gate.
    waits: Vec<Duration>,
    /// How many sends each host's server answered.
    served: Vec<usize>,
    /// Per host, each send's `requested_at` in whole seconds after `RESERVED_AT`.
    sent: Vec<Vec<i64>>,
    /// Each lane stopped at the deadline: its host's place, `go_at` likewise, `by_server`.
    late: Vec<(usize, i64, bool)>,
}

/// `collect`'s own turns, [`Turns::turn`], over `HostQueue` and a real `Wire`: one index per
/// host, on `127.0.0.1`, `localhost` and `127.1` in order, each listing its pages on its own
/// host. No time passes in a send but `slow`'s: a send of that host to a url ending so.
fn driven(
    hosts: &[Host],
    deadline: Option<&str>,
    slow: Option<(usize, &str, Duration)>,
) -> Result<Driven, Box<dyn std::error::Error>> {
    let store = tempfile::tempdir()?;
    let clock = WaitedClock::at(RESERVED_AT)?;
    let started = clock.now();
    let deadline = deadline.map(str::parse).transpose()?;
    let wire = with_sleeper(
        hosts_only_profile(),
        held(),
        store.path(),
        &SourceId::new(SOURCE),
        Box::new(clock.clone()),
    );
    let mut indexes = Vec::new();
    let mut servers = Vec::new();
    let mut pages_of = std::collections::BTreeMap::new();
    for ((heads, pages), name) in hosts
        .iter()
        .zip([LOOPBACK_IP, LOOPBACK_NAME, LOOPBACK_SHORT])
    {
        let (on_ip, served) = serve_answers(heads.iter().map(|&head| head.to_owned()).collect())?;
        let url = on_ip.replacen(LOOPBACK_IP, name, 1);
        pages_of.insert(url.clone(), *pages);
        indexes.push(Request { url, ..request() });
        servers.push(served);
    }
    let bases: Vec<String> = indexes.iter().map(|index| index.url.clone()).collect();
    let place = |url: &str| bases.iter().position(|base| url.starts_with(base));
    let mut sent = vec![Vec::new(); hosts.len()];
    let mut late = Vec::new();
    let mut queue = HostQueue::of(indexes, None);
    let mut turns = Turns::default();
    let mut ordinal = FIRST_ATTEMPT;
    while let Some(step) = turns.turn(&mut queue, &wire, &clock, deadline)? {
        let (queued, sending) = match step {
            Step::Ask {
                queued, sending, ..
            } => (queued, sending),
            Step::Late {
                queued,
                go_at,
                by_server,
                ..
            } => {
                let host = place(&queued.request.url).ok_or("a stopped url of no host")?;
                late.push((host, (go_at - started).num_seconds(), by_server));
                continue;
            }
            Step::Capped(_) => return Err("a cap where none was set".into()),
        };
        let Queued {
            request, retries, ..
        } = queued;
        let mut sink = Recorder::default();
        let Some(permit) = permit(&mut sink, ordinal) else {
            return Err("no permit".into());
        };
        ordinal += 1;
        let (status, requested_at) = match wire.send(permit, &sending.wire(), &clock) {
            Ok(answer) => (Some(answer.status()), answer.requested_at()),
            Err(SendFailure::Transport(failed)) => (failed.status(), failed.requested_at()),
            Err(other) => return Err(format!("{other:?}").into()),
        };
        let host = place(&request.url).ok_or("a sent url of no host")?;
        sent[host].push((requested_at.inner() - started).num_seconds());
        if let Some((_, _, took)) =
            slow.filter(|(slow, ending, _)| *slow == host && request.url.ends_with(ending))
        {
            clock.elapse(took);
        }
        let pages = pages_of.get(&request.url).copied().unwrap_or_default();
        let follow_ups = (0..pages)
            .map(|page| Request {
                url: format!("{}p{page}", request.url),
                phase: RequestPhase::Document,
                ..request.clone()
            })
            .collect();
        let transient = status.is_some_and(|code| RETRIED_STATUSES.contains(&code));
        let retrying = Queued::retried(transient, retries);
        let asked = Queued {
            request,
            retries,
            counted: false,
            carried: Vec::new(),
            listed_by: None,
            followed: None,
        };
        queue.requeue(follow_ups, Vec::new(), asked, retrying, None);
    }
    let served = servers
        .into_iter()
        .map(answered_by)
        .collect::<Result<_, _>>()?;
    Ok(Driven {
        waits: clock.waits(),
        served,
        sent,
        late,
    })
}

/// [`driven`] with no deadline and no slow send: every wait in order, and the sends answered.
fn driven_through_a_wire(
    hosts: &[Host],
) -> Result<(Vec<Duration>, Vec<usize>), Box<dyn std::error::Error>> {
    let Driven { waits, served, .. } = driven(hosts, None, None)?;
    Ok((waits, served))
}

/// Section 10: the three hosts' floors run together, so the run waits one `FLOOR` three times;
/// block order (A, B, C, A, A, B, B, C, C, A), the former FIFO, waited 40 s here.
#[test]
fn round_robin_by_host_overlaps_the_host_floors_through_a_real_wire() -> Checked {
    let (waits, served) = driven_through_a_wire(&[
        (&[OK_HEAD, TIMEOUT_HEAD, OK_HEAD, OK_HEAD], 2),
        (&[OK_HEAD; 3], 2),
        (&[OK_HEAD; 3], 2),
    ])?;
    let waited: Duration = waits.iter().sum();
    assert_eq!(
        (waits, waited, served),
        (vec![FLOOR; 3], ROUND_ROBIN_WAITED, vec![4, 3, 3])
    );
    Ok(())
}

/// Section 10 and row R19: A's 120 s hold is waited for only once B has nothing due, so B's
/// pages leave at B's own floor and the run waits 130 s, where sleeping the hold on A's turn
/// waited 150 s (measured 2026-11-17). Mutations 2026-12-04, each red: `Turns::turn` waiting
/// for the first closed slot it meets; `impl Exchange for Wire` without its `reserve_if_open`.
#[test]
fn a_doubled_host_s_wait_does_not_delay_another_host_s_due_request() -> Checked {
    let Driven {
        waits,
        served,
        sent,
        ..
    } = driven(
        &[
            (&[OK_HEAD, OVER_THE_LIMIT_WITH_RETRY_AFTER, OK_HEAD], 1),
            (&[OK_HEAD; 5], 4),
        ],
        None,
        None,
    )?;
    let waited: Duration = waits.iter().sum();
    assert_eq!(
        (waits, waited, served, sent),
        (
            vec![FLOOR, FLOOR, FLOOR, FLOOR, HOLD_LESS_THREE_FLOORS],
            HELD_WAITED,
            vec![3, 5],
            vec![vec![0, 10, 130], vec![0, 10, 20, 30, 40]]
        )
    );
    Ok(())
}

/// Row R19: under the turns a host's sends stay its interval apart, 10 s and then 20 s once
/// a bare 503 doubled it, while B, due every 10 s, is never kept behind A's doubled wait.
/// Mutation 2026-12-04, the `if_open` check never true in `read_reserve_write`: red.
#[test]
fn two_requests_to_one_host_stay_its_interval_apart_under_the_scheduler() -> Checked {
    let Driven { waits, sent, .. } = driven(
        &[
            (&[OK_HEAD, BARE_503, OK_HEAD, OK_HEAD], 2),
            (&[OK_HEAD; 6], 5),
        ],
        None,
        None,
    )?;
    assert_eq!(
        (sent, waits),
        (
            vec![vec![0, 10, 30, 50], vec![0, 10, 20, 30, 40, 50]],
            vec![FLOOR; 5]
        )
    );
    Ok(())
}

/// Condition A under the turns: A, doubled to 20 s, has its next slot 5 s past the deadline
/// and is stopped `host_held` at the first look, with no wait taken for it; B's two pages
/// are both asked, the second returning 5 s past the deadline, when A's own 10 s no longer
/// opens in time either. Mutation 2026-12-04, the deadline and `if_open` checks swapped in
/// `read_reserve_write`: red, A `run_deadline`.
#[test]
fn a_slot_past_the_deadline_stops_its_lane_at_the_first_look_and_the_other_hosts_go_on() -> Checked
{
    let Driven {
        waits,
        served,
        late,
        ..
    } = driven(
        &[(&[OK_HEAD, BARE_503], 2), (&[OK_HEAD; 3], 2)],
        Some(TWENTY_FIVE_S_LATER),
        Some((1, "p1", FLOOR)),
    )?;
    assert_eq!(
        (late, waits, served),
        (vec![(0, 30, true)], vec![FLOOR, FLOOR], vec![2, 3])
    );
    Ok(())
}

/// B's index is answered 503, so B is doubled and its page waits for a slot 20 s on, inside
/// the deadline. A's page then takes 20 s and returns 5 s past the deadline: B is stopped
/// `run_deadline`, since its own 10 s no longer opens by the deadline either.
/// Mutation 2026-12-04, `by_server` true whenever the host is doubled: red.
#[test]
fn a_request_in_flight_past_the_deadline_leaves_every_waiting_lane_run_deadline() -> Checked {
    let Driven {
        waits, late, sent, ..
    } = driven(
        &[(&[OK_HEAD, OK_HEAD], 1), (&[BARE_503], 1)],
        Some(TWENTY_FIVE_S_LATER),
        Some((0, "p0", DOUBLED_FLOOR)),
    )?;
    assert_eq!(
        (late, waits, sent),
        (
            vec![(1, 30, false)],
            vec![FLOOR],
            vec![vec![0, 10], vec![0]]
        )
    );
    Ok(())
}

/// A sleeper that reads `file` before each wait, then waits as its `WaitedClock` does.
#[derive(Debug)]
struct Peeking {
    clock: WaitedClock,
    file: std::path::PathBuf,
    seen: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

impl Sleeper for Peeking {
    fn sleep(&self, how_long: Duration) {
        let held = std::fs::read_to_string(&self.file).unwrap_or_default();
        self.seen.borrow_mut().push(held);
        self.clock.sleep(how_long);
    }

    fn granted(&self, queued: &Receiver<LockAnswer>, limit: Duration) -> Option<LockAnswer> {
        self.clock.granted(queued, limit)
    }
}

/// Another sender on the store holds the slot 10 s on, reserved ahead as `Wire::reserve`
/// does. The turn finds ours closed until 20 s and waits for it inside `Wire::reserve`: the
/// pace file names our 20 s slot before the 18 s wait starts, so that sender's next
/// reservation queues behind it. Measured 2026-12-04 with the wait taken as a sleep and a
/// second look: 20 of 20 looks found the slot closed while that sender, 2 s per request,
/// reserved again each time. Mutation 2026-12-04, a host slot written as the clock's instant
/// and not as the slot waited for: red.
#[test]
fn a_wait_for_the_earliest_slot_claims_it_before_it_sleeps() -> Checked {
    let store = tempfile::tempdir()?;
    let clock = WaitedClock::at(RESERVED_AT)?;
    let source = SourceId::new(SOURCE);
    let another = with_sleeper(
        hosts_only_profile(),
        held(),
        store.path(),
        &source,
        Box::new(WaitRecorder::default()),
    );
    let seen = std::rc::Rc::default();
    let ours = with_sleeper(
        hosts_only_profile(),
        held(),
        store.path(),
        &source,
        Box::new(Peeking {
            clock: clock.clone(),
            file: store.path().join(PACE_DIR).join(LOOPBACK_HOST_PACE_FILE),
            seen: std::rc::Rc::clone(&seen),
        }),
    );
    another.reserve(&request().wire(), &clock, None)?;
    clock.elapse(TWO_SECONDS);
    another.reserve(&request().wire(), &clock, None)?;
    let mut queue = HostQueue::of(vec![request()], None);
    let step = Turns::default().turn(&mut queue, &ours, &clock, None)?;
    assert_eq!(
        (
            matches!(step, Some(Step::Ask { .. })),
            seen.take(),
            clock.waits()
        ),
        (
            true,
            vec![DOUBLED_FLOOR_STAMPED.to_owned()],
            vec![EIGHTEEN_SECONDS]
        )
    );
    Ok(())
}
