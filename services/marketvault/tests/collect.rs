//! `sessions collect` over a stub `Exchange` and a moving clock: what each answer leaves in the
//! store, which requests a run makes and in what order, and how it exits (architecture.md
//! section 13.4).

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use marketvault::cli::{render, Format};
use marketvault::error::MarketError;
use marketvault::store::{Writer, BLOBS, LOG, WRITE_POLICY};
use serde_json::{json, Value};
use support::*;
use tempfile::TempDir;
use vault_core::blobs::BlobStore;
use vendor_wire::RunId;

const NOT_JSON: &[u8] = b"<html>synthetic</html>";
/// No session may be asked yet: 2025-01-15 opens on the 22nd.
const NOTHING_YET: &str = "2025-01-21T10:10:00Z";

fn robots_url() -> String {
    massive::robots_url()
}

/// The code a run ended under, from its report or its error.
fn code_of(ended: &Result<marketvault::collect::Report, MarketError>) -> Value {
    match ended {
        Ok(report) => report.value["exit"]["error_code"].clone(),
        Err(why) => json!(why.code().name()),
    }
}

/// Section 8 row R4, the market clause: at every send a second connection already reads the
/// attempt's row, open. Mutation 2026-12-28, the `Opened` insert left in an open transaction:
/// red.
#[test]
fn no_vendor_call_leaves_without_an_open_attempt_row() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().to_path_buf();
    let seen: Rc<RefCell<Vec<String>>> = Rc::default();
    let record = Rc::clone(&seen);
    let mut stub = Stub::serving(&PLANNED);
    stub.on_send = Some(Box::new(move |attempt| {
        let open = log(&store).and_then(|db| {
            Ok(db.query_row(
                "SELECT count(*) FROM attempts WHERE attempt_id = ?1 AND closed_at IS NULL",
                [attempt],
                |row| row.get::<_, i64>(0),
            )?)
        });
        record.borrow_mut().push(format!("{open:?}"));
    }));
    let report = run(temp.path(), &stub, RUN)??;
    assert_eq!(
        (report.exit, seen.borrow().clone()),
        (0, vec!["Ok(1)".to_owned(); 4])
    );
    Ok(())
}

/// Written whether or not anything came back: a 200, a 404 and a transport error each close.
/// Mutation 2026-12-28, a transport error abandoning the attempt instead of closing it: red.
#[test]
fn an_attempt_is_closed_whatever_came_back() -> TestResult {
    let (lost, unknown) = (TempDir::new()?, TempDir::new()?);
    let losing = Stub::serving(&PLANNED).replacing(&session_url("2025-01-16"), Reply::Transport);
    let unknowing = Stub::serving(&PLANNED).replacing(
        &session_url("2025-01-15"),
        Reply::Status(404, NOT_JSON.to_vec()),
    );
    drop(run(lost.path(), &losing, RUN)?);
    drop(run(unknown.path(), &unknowing, RUN)?);
    let closed = "SELECT target, outcome, verdict, status, raw_blob IS NOT NULL,
                         closed_at IS NOT NULL FROM attempts WHERE kind = 'grouped_daily'";
    assert_eq!(
        (rows(lost.path(), closed)?, rows(unknown.path(), closed)?),
        (
            vec![
                "2025-01-15|ok|usable|200|1|1".to_owned(),
                "2025-01-16|failed|transient_failure|null|0|1".to_owned(),
            ],
            vec!["2025-01-15|failed|permanent_failure|404|1|1".to_owned()]
        )
    );
    Ok(())
}

/// Mutations 2026-12-28, each red here: the sessions asked newest first; `changed` false.
#[test]
fn a_run_asks_robots_first_and_then_each_missing_session_oldest_first() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED);
    let report = run(temp.path(), &stub, RUN)??;
    let mut expected = vec![robots_url()];
    expected.extend(PLANNED.map(session_url));
    assert_eq!(
        (
            stub.asked(),
            report.value["sessions"].clone(),
            report.value["changed"].clone()
        ),
        (
            expected,
            json!({"planned": 3, "asked": 3, "held": 3, "left_missing": 0}),
            json!(true)
        )
    );
    Ok(())
}

/// A plan of no session opens no attempt, robots.txt included, and writes no session, so
/// `changed` is false. Mutations 2026-12-28, each red here: robots.txt asked for a plan of no
/// session; `changed` true whatever the run held.
#[test]
fn a_run_with_no_session_to_ask_asks_nothing_and_exits_0() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED);
    let report = run(temp.path(), &stub, NOTHING_YET)??;
    assert_eq!(
        (
            report.exit,
            stub.asked(),
            report.value["robots"].clone(),
            report.value["changed"].clone(),
            rows(temp.path(), "SELECT exit, stopped_by, planned FROM runs")?
        ),
        (
            0,
            Vec::new(),
            Value::Null,
            json!(false),
            vec!["0|null|0".to_owned()]
        )
    );
    Ok(())
}

/// Section 13.6: an answer that disallows the path stops the run before any session. Mutation
/// 2026-12-28, the path check dropped: red here.
#[test]
fn robots_that_disallow_the_grouped_daily_path_ask_nothing_else_and_exit_7() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED).replacing(
        &robots_url(),
        Reply::Status(OK, b"User-agent: *\nDisallow: /v2/aggs\n".to_vec()),
    );
    let refused = run(temp.path(), &stub, RUN)?;
    let Err(MarketError::RobotsStopped { reason, report }) = &refused else {
        return Err(format!("not stopped by robots: {refused:?}").into());
    };
    assert_eq!(
        (
            *reason,
            report["exit"].clone(),
            stub.asked(),
            rows(temp.path(), "SELECT exit, stopped_by FROM runs")?,
            rows(temp.path(), "SELECT kind, verdict FROM attempts")?
        ),
        (
            "disallowed",
            json!({"code": 7, "error_code": "robots_stopped", "retryable": true}),
            vec![robots_url()],
            vec!["7|robots".to_owned()],
            vec!["robots|usable".to_owned()]
        )
    );
    Ok(())
}

/// Every answer but a 200 that parses and a 404 stops the run, each under its reason, with the
/// attempt closed under `verdict_of`'s verdict. Mutation 2026-12-28, a stop of the reading
/// read as no rules: red here.
#[test]
fn a_robots_answer_that_is_neither_200_nor_404_asks_nothing_else() -> TestResult {
    let mut seen = Vec::new();
    for reply in [
        Reply::Status(403, Vec::new()),
        Reply::Status(503, Vec::new()),
        Reply::Transport,
        Reply::Status(OK, NOT_JSON.to_vec()),
        Reply::Status(OK, b"User-agent: *\nCrawl-delay: 14\n".to_vec()),
    ] {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(&robots_url(), reply);
        let reason = match run(temp.path(), &stub, RUN)? {
            Err(MarketError::RobotsStopped { reason, .. }) => reason,
            other => return Err(format!("not stopped by robots: {other:?}").into()),
        };
        let verdict = rows(temp.path(), "SELECT verdict FROM attempts")?.join(",");
        seen.push((reason, verdict, stub.asked().len()));
    }
    assert_eq!(
        seen,
        vec![
            ("not_answered", "permanent_failure".to_owned(), 1),
            ("not_answered", "transient_failure".to_owned(), 1),
            ("not_answered", "transient_failure".to_owned(), 1),
            ("unparseable", "usable".to_owned(), 1),
            ("crawl_delay_over_interval", "usable".to_owned(), 1),
        ]
    );
    Ok(())
}

/// A 404 is no rules, and a Crawl-delay of the interval itself is kept. A 200 that is no
/// robots.txt lets the run go on too, and the report names that reading. Mutations 2026-12-28,
/// each red here: the interval handed to the reading 12 s; `reading` left out of the report;
/// reading the constant rules.
#[test]
fn a_robots_404_or_a_crawl_delay_of_13_seconds_lets_the_run_go_on() -> TestResult {
    let mut held = Vec::new();
    for reply in [
        Reply::Status(404, Vec::new()),
        Reply::Status(OK, b"User-agent: *\nCrawl-delay: 13\n".to_vec()),
        Reply::Status(OK, br#"{"status":"NOT_FOUND"}"#.to_vec()),
    ] {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(&robots_url(), reply);
        let report = run(temp.path(), &stub, RUN)??;
        held.push((
            report.exit,
            report.value["sessions"]["held"].clone(),
            report.value["robots"]["reading"].clone(),
        ));
    }
    assert_eq!(
        held,
        vec![
            (0, json!(3), Value::Null),
            (0, json!(3), json!("rules")),
            (0, json!(3), json!("no_rules_no_group")),
        ]
    );
    Ok(())
}

/// The receive instant is the observation (section 13.4, "Times"). Mutations 2026-12-28, each
/// red here: the session row not written; `rows` left NULL; the stored body left out of the
/// commit; `blobs.bytes` written from the stored length; the `Answered` row not written;
/// `response_headers` not written; `blobs.stored_bytes` written from the received length;
/// `opened_at` written empty; `requested_at` written from the receive instant.
#[test]
fn a_usable_answer_holds_its_session_with_its_attempt_its_blob_and_its_row_count() -> TestResult {
    let temp = TempDir::new()?;
    let body = grouped_body(FLOOR + 7, "", 1);
    let bytes = body.len();
    let stub = Stub::serving(&[]).answering(&session_url("2025-01-15"), Reply::Status(OK, body));
    drop(run(temp.path(), &stub, RUN)?);
    let blobs = BlobStore::new(temp.path().join(BLOBS), WRITE_POLICY);
    let digest = rows(
        temp.path(),
        "SELECT raw_blob FROM attempts WHERE target = '2025-01-15'",
    )?;
    let digest = blobs
        .named(digest.last().map_or("", String::as_str))
        .ok_or("the attempt names no blob")?;
    let stored = blobs.stored_file(&digest)?.bytes.len();
    assert_eq!(
        (
            rows(
                temp.path(),
                "SELECT s.session, a.kind, a.target, a.url, a.outcome, a.verdict, a.rows,
                        a.refusal, a.truncated, b.bytes, b.stored_bytes, a.opened_at,
                        a.requested_at, a.received_at, a.response_headers
                   FROM sessions s JOIN attempts a ON a.seq = s.seq
                   JOIN blobs b ON b.digest = a.raw_blob"
            )?,
            stored < bytes
        ),
        (
            vec![format!(
                "2025-01-15|grouped_daily|2025-01-15|{}|ok|usable|5007|null|0|{bytes}|{stored}|\
                 2025-01-24T10:10:05.000000Z|2025-01-24T10:10:06.000000Z|\
                 2025-01-24T10:10:07.000000Z|[[\"x-synthetic\",\"kept\"]]",
                session_url("2025-01-15")
            )],
            true
        )
    );
    Ok(())
}

/// Section 13.4's floor, counted by the array: a body stating 12,000 rows and holding 4,999 is
/// not held either. Mutations 2026-12-28, each red here: `>= ROW_FLOOR` made `>`; the floor
/// made 0; the floor compared with the body's stated count.
#[test]
fn an_answer_of_4999_rows_is_not_held_and_one_of_5000_is() -> TestResult {
    let mut seen = Vec::new();
    for under in [
        grouped_body(FLOOR - 1, "", 1),
        grouped_body_stating(FLOOR - 1, 12_000, "", 1),
    ] {
        let temp = TempDir::new()?;
        let stub =
            Stub::serving(&PLANNED).replacing(&session_url("2025-01-16"), Reply::Status(OK, under));
        drop(run(temp.path(), &stub, RUN)?);
        seen.push((
            rows(temp.path(), "SELECT session FROM sessions")?,
            rows(
                temp.path(),
                "SELECT target, verdict, rows, refusal FROM attempts WHERE kind = 'grouped_daily'",
            )?,
        ));
    }
    let stopped_at_the_second = (
        vec!["2025-01-15".to_owned()],
        vec![
            "2025-01-15|usable|5000|null".to_owned(),
            "2025-01-16|transient_failure|4999|under_floor".to_owned(),
        ],
    );
    assert_eq!(seen, vec![stopped_at_the_second; 2]);
    Ok(())
}

/// `refusal` is NULL for a transient failure, body or not. Mutations 2026-12-28, each red here:
/// a body with no `results` read as 0 rows under the floor; an over-limit body closed
/// transient; a 429 given a refusal.
#[test]
fn an_answer_that_is_not_held_keeps_its_body_and_names_why() -> TestResult {
    let cases = [
        (
            Reply::Status(OK, br#"{"status":"OK"}"#.to_vec()),
            "transient_failure|null|results_absent|1|0",
            json!(null),
        ),
        (
            Reply::Status(OK, NOT_JSON.to_vec()),
            "transient_failure|null|unparseable|1|0",
            json!("not_json"),
        ),
        (
            Reply::Status(OK, b"[]".to_vec()),
            "transient_failure|null|unparseable|1|0",
            json!("not_an_object"),
        ),
        (
            Reply::Status(OK, br#"{"results":7}"#.to_vec()),
            "transient_failure|null|unparseable|1|0",
            json!("results_no_array"),
        ),
        (
            Reply::OverLimit(NOT_JSON.to_vec()),
            "permanent_failure|null|over_limit|1|1",
            json!(null),
        ),
        (
            Reply::Status(403, NOT_JSON.to_vec()),
            "permanent_failure|null|refused|1|0",
            json!(null),
        ),
        (
            Reply::Status(429, NOT_JSON.to_vec()),
            "transient_failure|null|null|1|0",
            json!(null),
        ),
    ];
    let mut seen = Vec::new();
    let mut expected = Vec::new();
    for (reply, row, reason) in cases {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(&session_url("2025-01-15"), reply);
        let ended = run(temp.path(), &stub, RUN)?;
        let stopped = match &ended {
            Ok(report) => report.value["stopped"].clone(),
            Err(MarketError::VendorUnreachable { report, .. }) => report["stopped"].clone(),
            Err(other) => return Err(format!("another error: {other:?}").into()),
        };
        seen.push((
            rows(
                temp.path(),
                "SELECT verdict, rows, refusal, raw_blob IS NOT NULL, truncated FROM attempts
                  WHERE kind = 'grouped_daily'",
            )?,
            stopped["reason"].clone(),
            rows(temp.path(), "SELECT count(*) FROM sessions")?,
        ));
        expected.push((vec![row.to_owned()], reason, vec!["0".to_owned()]));
    }
    assert_eq!(seen, expected);
    Ok(())
}

/// One fetch per session: the next run asks the session the first left missing and the one that
/// opened since, and none it holds. Mutation 2026-12-28, the plan not reading `sessions`: red.
#[test]
fn a_held_session_is_not_asked_again_and_a_missing_one_is() -> TestResult {
    let temp = TempDir::new()?;
    let first = Stub::serving(&PLANNED).replacing(&session_url("2025-01-17"), Reply::Transport);
    drop(run(temp.path(), &first, RUN)?);
    let second = Stub::serving(&["2025-01-17", "2025-01-21"]);
    let report = run(temp.path(), &second, NEXT_RUN)??;
    assert_eq!(
        (
            second.asked(),
            report.value["sessions"].clone(),
            rows(temp.path(), "SELECT session FROM sessions ORDER BY session")?
        ),
        (
            vec![
                robots_url(),
                session_url("2025-01-17"),
                session_url("2025-01-21")
            ],
            json!({"planned": 2, "asked": 2, "held": 2, "left_missing": 0}),
            vec![
                "2025-01-15".to_owned(),
                "2025-01-16".to_owned(),
                "2025-01-17".to_owned(),
                "2025-01-21".to_owned()
            ]
        )
    );
    Ok(())
}

/// Section 13.4's last answer row: the run stops, `stopped_by` `transient`, and no later
/// session is asked. Mutation 2026-12-28, the run going on after a transient failure: red.
#[test]
fn a_429_a_5xx_a_408_and_a_transport_error_stop_the_run() -> TestResult {
    let mut seen = Vec::new();
    for reply in [
        Reply::Status(429, Vec::new()),
        Reply::Status(502, Vec::new()),
        Reply::Status(408, Vec::new()),
        Reply::Transport,
    ] {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(&session_url("2025-01-16"), reply);
        let report = run(temp.path(), &stub, RUN)??;
        seen.push((
            report.value["stopped_by"].clone(),
            report.value["stopped"]["verdict"].clone(),
            stub.asked().len(),
            rows(
                temp.path(),
                "SELECT stopped_by, held, left_missing FROM runs",
            )?,
        ));
    }
    let stopped = (
        json!("transient"),
        json!("transient_failure"),
        3,
        vec!["transient|1|2".to_owned()],
    );
    assert_eq!(seen, vec![stopped; 4]);
    Ok(())
}

/// A 401, a 403 whatever its body, and a status the table has no row for stop the run
/// `refused`; the report names the session and the status. Mutations 2026-12-28, each red
/// here: a 404 read as transient; a permanent stop named `transient` in `stopped_by`.
#[test]
fn a_401_a_403_and_a_status_no_row_names_stop_the_run() -> TestResult {
    let mut seen = Vec::new();
    for status in [401, 403, 404, 400, 204, 302] {
        let temp = TempDir::new()?;
        let body = br#"{"status":"NOT_AUTHORIZED","message":"synthetic"}"#.to_vec();
        let stub = Stub::serving(&PLANNED)
            .replacing(&session_url("2025-01-16"), Reply::Status(status, body));
        let report = run(temp.path(), &stub, RUN)??;
        seen.push((
            report.value["stopped_by"].clone(),
            report.value["stopped"]["session"].clone(),
            report.value["stopped"]["status"].clone(),
            report.value["stopped"]["refusal"].clone(),
            stub.asked().len(),
        ));
    }
    let refused = |status: u16| {
        (
            json!("refused"),
            json!("2025-01-16"),
            json!(status),
            json!("refused"),
            3,
        )
    };
    assert_eq!(seen, [401, 403, 404, 400, 204, 302].map(refused).to_vec());
    Ok(())
}

/// Section 13.4's exit table, one run per bucket, and `changed` false for the run that asked
/// and held nothing. Mutations 2026-12-28, each red here: `vendor_unreachable` given exit 8; a
/// permanent failure read as transient in `Stop`; `held > 0` made `held > 1`;
/// `vendor_refused_all` named `partial_collect`; `changed` from `asked`; `changed` from
/// `planned`.
#[test]
fn every_bucket_of_the_exit_table_has_one_arm() -> TestResult {
    let second = session_url("2025-01-16");
    let first = session_url("2025-01-15");
    let buckets = [
        Stub::serving(&PLANNED),
        Stub::serving(&PLANNED).replacing(&second, Reply::Status(503, Vec::new())),
        Stub::serving(&PLANNED).replacing(&second, Reply::Status(401, Vec::new())),
        Stub::serving(&PLANNED).replacing(&first, Reply::Status(401, Vec::new())),
        Stub::serving(&PLANNED).replacing(&first, Reply::Status(503, Vec::new())),
        Stub::serving(&PLANNED).replacing(&first, Reply::GateHeld),
        Stub::serving(&PLANNED).replacing(&robots_url(), Reply::Status(500, Vec::new())),
    ];
    let mut seen = Vec::new();
    for stub in &buckets {
        let temp = TempDir::new()?;
        let ended = run(temp.path(), stub, RUN)?;
        let exit = match &ended {
            Ok(report) => report.exit,
            Err(why) => why.code().exit(),
        };
        seen.push((
            code_of(&ended),
            exit,
            ended
                .as_ref()
                .ok()
                .map(|report| report.value["changed"].clone()),
            rows(temp.path(), "SELECT exit FROM runs")?.join(","),
        ));
    }
    let bucket = |code: Value, exit: u8, changed: Option<bool>| {
        (code, exit, changed.map(Value::Bool), exit.to_string())
    };
    assert_eq!(
        seen,
        vec![
            bucket(Value::Null, 0, Some(true)),
            bucket(json!("partial_collect"), 8, Some(true)),
            bucket(json!("partial_collect"), 8, Some(true)),
            bucket(json!("vendor_refused_all"), 8, Some(false)),
            bucket(json!("vendor_unreachable"), 7, None),
            bucket(json!("gate_refused"), 7, None),
            bucket(json!("robots_stopped"), 7, None),
        ]
    );
    Ok(())
}

/// Exit 7 leaves stdout empty: the report rides the error object's `details`, with the session
/// and the status in its text (section 5.1). Mutations 2026-12-28, each red here: the report
/// of an exit-7 run written to stdout; the error's `details` without the report.
#[test]
fn a_run_that_held_nothing_and_failed_transiently_is_vendor_unreachable_with_its_report_in_details(
) -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED)
        .replacing(&session_url("2025-01-15"), Reply::Status(503, Vec::new()));
    let ended = run(temp.path(), &stub, RUN)?.map(|report| (report.value, report.exit));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let exit = render(
        &ended,
        Format::Json,
        &["marketvault".to_owned()],
        &mut out,
        &mut err,
    );
    let object: Value = serde_json::from_slice(&err)?;
    assert_eq!(
        (
            exit,
            out.len(),
            object["code"].clone(),
            object["retryable"].clone(),
            object["message"].clone(),
            object["details"]["report"]["sessions"].clone(),
            object["suggestions"].clone()
        ),
        (
            7,
            0,
            json!("vendor_unreachable"),
            json!(true),
            json!("the run held no session: session 2025-01-15 failed transiently, status 503"),
            json!({"planned": 3, "asked": 1, "held": 0, "left_missing": 3}),
            json!([["marketvault"]])
        )
    );
    Ok(())
}

/// Section 13.6: the key travels by name on a session's request alone, and no url holds a key
/// parameter. Mutation 2026-12-28, the robots.txt request keyed: red here.
#[test]
fn the_grouped_daily_request_names_the_key_and_the_robots_request_names_none() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED[..1]);
    drop(run(temp.path(), &stub, RUN)?);
    let sent: Vec<(String, Vec<_>, &str)> = stub
        .sent
        .borrow()
        .iter()
        .take(2)
        .map(|request| {
            (
                request.url.clone(),
                request.headers.clone(),
                request.provenance.name(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        vec![
            (robots_url(), Vec::new(), "live_ingest"),
            (
                "https://api.massive.com/v2/aggs/grouped/locale/us/market/stocks/2025-01-15?adjusted=false&include_otc=false".to_owned(),
                vec![massive::authorization_header()],
                "vendor_archive"
            ),
        ]
    );
    Ok(())
}

/// An error mid-run leaves no attempt and no run open. Mutations 2026-12-28, each red here: the
/// attempt not abandoned after a missing credential or after a budget error; not closed after
/// a failed blob write; the run row not closed.
#[test]
fn an_error_at_the_send_closes_its_attempt_and_its_run() -> TestResult {
    let mut seen = Vec::new();
    for case in ["credential", "budget", "blob"] {
        let temp = TempDir::new()?;
        let stub = match case {
            "credential" => {
                Stub::serving(&PLANNED).replacing(&session_url("2025-01-15"), Reply::NoCredential)
            }
            "budget" => {
                Stub::serving(&PLANNED).replacing(&session_url("2025-01-15"), Reply::Budget)
            }
            _ => {
                std::fs::write(temp.path().join("blobs"), b"")?;
                Stub::serving(&PLANNED)
            }
        };
        let code = run(temp.path(), &stub, RUN)?
            .err()
            .map(|why| why.code().name());
        seen.push((
            code,
            rows(
                temp.path(),
                "SELECT kind, outcome, status FROM attempts ORDER BY seq DESC LIMIT 1",
            )?,
            rows(
                temp.path(),
                "SELECT exit, stopped_by, finished_at IS NOT NULL, planned FROM runs",
            )?,
        ));
    }
    let closed = |code: &'static str, attempt: &str| {
        (
            Some(code),
            vec![attempt.to_owned()],
            vec!["2|error|1|null".to_owned()],
        )
    };
    assert_eq!(
        seen,
        vec![
            closed("credential_key_missing", "grouped_daily|interrupted|null"),
            closed("io_failed", "grouped_daily|interrupted|null"),
            closed("io_failed", "robots|failed|200"),
        ]
    );
    Ok(())
}

/// A run row that cannot be closed does not hide why the run ended: the next sweep closes it.
/// Mutation 2026-12-28, the close's error returned in place of the run's: red here.
#[test]
fn the_error_that_ended_a_run_is_returned_when_its_run_row_cannot_be_closed() -> TestResult {
    let temp = TempDir::new()?;
    Writer::open(temp.path(), &RunId::new("sessions-first"))?
        .db()
        .execute_batch(
            "CREATE TRIGGER injected BEFORE UPDATE ON runs
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )?;
    let stub = Stub::serving(&PLANNED).replacing(&session_url("2025-01-15"), Reply::NoCredential);
    let ended = run(temp.path(), &stub, RUN)?;
    assert_eq!(
        (
            ended.err().map(|why| why.code().name()),
            rows(temp.path(), "SELECT finished_at, exit FROM runs")?
        ),
        (Some("credential_key_missing"), vec!["null|null".to_owned()])
    );
    Ok(())
}

/// Mutations 2026-12-28, each red here: the sweep skipped; the dead run's row left open.
#[test]
fn a_dead_writers_open_attempt_and_run_are_swept_interrupted() -> TestResult {
    let temp = TempDir::new()?;
    {
        let writer = Writer::open(temp.path(), &RunId::new("sessions-dead"))?;
        writer.start_run("2025-01-23T10:10:00Z".parse()?, "a digest")?;
        writer.db().execute(
            "INSERT INTO attempts (attempt_id, run_id, kind, target, url, opened_at)
             VALUES ('dead', 'sessions-dead', 'robots', 'api.massive.com', 'u',
                     '2025-01-23T10:10:01.000000Z')",
            [],
        )?;
    }
    let report = run(temp.path(), &Stub::serving(&PLANNED), RUN)??;
    assert_eq!(
        (
            report.value["swept"].clone(),
            rows(
                temp.path(),
                "SELECT outcome, verdict, closed_at FROM attempts WHERE attempt_id = 'dead'"
            )?,
            rows(
                temp.path(),
                "SELECT stopped_by, exit, finished_at FROM runs ORDER BY started_at LIMIT 1"
            )?,
        ),
        (
            json!({"attempts": 1, "runs": 1}),
            vec!["interrupted|null|2025-01-24T10:10:00.000000Z".to_owned()],
            vec!["interrupted|null|2025-01-24T10:10:00.000000Z".to_owned()],
        )
    );
    Ok(())
}

/// A start that cannot take the lease writes no row, asks nothing and sweeps nothing: the run
/// and the attempt the live writer holds open stay open. Mutations 2026-12-28, each red here:
/// the lease taken on another file; the open rows swept before the lease is asked for.
#[test]
fn a_second_writer_is_refused_lease_held() -> TestResult {
    let temp = TempDir::new()?;
    let live = Writer::open(temp.path(), &RunId::new("sessions-live"))?;
    live.start_run("2025-01-23T10:10:00Z".parse()?, "a digest")?;
    live.db().execute(
        "INSERT INTO attempts (attempt_id, run_id, kind, target, url, opened_at)
         VALUES ('live', 'sessions-live', 'robots', 'api.massive.com', 'u',
                 '2025-01-23T10:10:01.000000Z')",
        [],
    )?;
    let stub = Stub::serving(&PLANNED);
    let refused = run(temp.path(), &stub, RUN)?;
    assert_eq!(
        (
            refused.err().map(|why| why.code().name()),
            stub.asked().len(),
            rows(
                temp.path(),
                "SELECT run_id, finished_at, stopped_by FROM runs"
            )?,
            rows(
                temp.path(),
                "SELECT attempt_id, outcome, closed_at FROM attempts"
            )?
        ),
        (
            Some("lease_held"),
            0,
            vec!["sessions-live|null|null".to_owned()],
            vec!["live|null|null".to_owned()]
        )
    );
    drop(live);
    Ok(())
}

/// A connection from outside this context keeps the log locked: past SQLite's busy wait the
/// writer's open ends `lease_held`, exit 7 and retryable, never `io_failed`, with nothing asked
/// (a refused close: section 13.8). Mutation 2026-12-28, every SQLite error `io_failed`: red here.
#[test]
fn a_log_another_connection_keeps_locked_is_lease_held_for_the_writer() -> TestResult {
    let temp = TempDir::new()?;
    drop(Writer::open(temp.path(), &RunId::new("sessions-made"))?);
    let other = rusqlite::Connection::open(temp.path().join(LOG))?;
    other.execute_batch("BEGIN EXCLUSIVE")?;
    let stub = Stub::serving(&PLANNED);
    let refused = run(temp.path(), &stub, RUN)?;
    assert_eq!(
        (
            refused
                .err()
                .map(|why| (why.code().name(), why.code().exit(), why.code().retryable())),
            stub.asked().len()
        ),
        (Some(("lease_held", 7, true)), 0)
    );
    Ok(())
}

/// Nothing was asked of the vendor: the attempt closes `not_sent` with no verdict and no blob,
/// and `asked` does not count its session. Mutations 2026-12-28, each red here: a gate refusal
/// read as a budget error; its attempt abandoned instead of closed `not_sent`; `asked` counted
/// before the send.
#[test]
fn a_gate_refusal_closes_the_attempt_not_sent_and_ends_gate_refused() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED).replacing(&session_url("2025-01-16"), Reply::GateHeld);
    let refused = run(temp.path(), &stub, RUN)?;
    let Err(MarketError::GateRefused { report, .. }) = refused else {
        return Err(format!("not refused at the gate: {refused:?}").into());
    };
    assert_eq!(
        (
            report["sessions"].clone(),
            rows(
                temp.path(),
                "SELECT outcome, verdict, requested_at, raw_blob FROM attempts
                  WHERE target = '2025-01-16'"
            )?,
            rows(temp.path(), "SELECT exit, stopped_by FROM runs")?,
        ),
        (
            json!({"planned": 3, "asked": 1, "held": 1, "left_missing": 2}),
            vec!["not_sent|null|null|null".to_owned()],
            vec!["7|gate_refused".to_owned()],
        )
    );
    Ok(())
}

/// Mutations 2026-12-28, each red here: the run row written with an empty digest; its counts
/// not written.
#[test]
fn the_run_row_names_the_calendar_it_planned_under_and_its_counts() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED).replacing(&session_url("2025-01-17"), Reply::Transport);
    let report = run(temp.path(), &stub, RUN)??;
    let digest = canon::FileDigest::of(&std::fs::read(COMMITTED_CALENDAR)?);
    assert_eq!(
        (
            rows(
                temp.path(),
                "SELECT run_id, started_at, calendar_sha256, planned, held, left_missing, exit,
                        stopped_by FROM runs"
            )?,
            report.value["calendar"].clone()
        ),
        (
            vec![format!(
                "sessions-20250124T101000.000000Z|2025-01-24T10:10:00.000000Z|{}|3|2|1|8|transient",
                digest.hex()
            )],
            json!({"sha256": digest.hex(), "first": "2025-01-02", "last": "2027-12-31"})
        )
    );
    Ok(())
}

/// Section 13.4: `calendar_uncovered`, exit 2, with no store made. Mutation 2026-12-28, the
/// calendar asked after the writer opened: red here.
#[test]
fn a_run_past_the_calendars_last_day_stops_before_the_store_is_written() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    let stub = Stub::serving(&PLANNED);
    let refused = run(&store, &stub, "2028-01-02T10:10:00Z")?;
    assert_eq!(
        (
            refused
                .err()
                .map(|why| (why.code().name(), why.code().exit())),
            store.join(LOG).exists(),
            store.exists(),
            stub.asked().len()
        ),
        (Some(("calendar_uncovered", 2)), false, false, 0)
    );
    Ok(())
}
