//! `sessions collect` over a stub `Exchange` and a moving clock: what each answer leaves in the
//! store, which requests a run makes and in what order, and how it exits (architecture.md
//! section 13.4).

mod support;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use chrono::{DateTime, Utc};
use marketvault::cli::{render, Format};
use marketvault::collect::{dry_run, Deadline, DEFAULT_LIMIT};
use marketvault::error::MarketError;
use marketvault::store::{stamp, Writer, BLOBS, LOG, SCHEMA_VERSION, WRITE_POLICY};
use serde_json::{json, Value};
use support::*;
use tempfile::TempDir;
use vault_core::blobs::BlobStore;
use vendor_wire::RunId;

const NOT_JSON: &[u8] = b"<html>synthetic</html>";
/// The status of a body over the limit that is no 200: an answer a run goes on after, which
/// leaves no 200 for its day.
const PARTIAL: u16 = 206;
/// No session may be asked yet: 2025-01-15 opens on the 22nd.
const NOTHING_YET: &str = "2025-01-21T10:10:00Z";
/// Later on the day of `RUN`: no session has opened since.
const AFTER_RUN: &str = "2025-01-24T12:00:00Z";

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
            json!({"planned": 3, "asked": 3, "held": 3, "closed_outside": 0, "left_missing": 0}),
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

/// Section 13.6: an answer that disallows the path stops the run before any session, and says
/// no. Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3b-1 as built".
#[test]
fn robots_that_disallow_the_grouped_daily_path_ask_nothing_else() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED).replacing(
        &robots_url(),
        Reply::Status(OK, b"User-agent: *\nDisallow: /v2/aggs\n".to_vec()),
    );
    let refused = run(temp.path(), &stub, RUN)?;
    let Err(MarketError::RobotsRefused { reason, report }) = &refused else {
        return Err(format!("not refused by robots: {refused:?}").into());
    };
    assert_eq!(
        (
            *reason,
            refused.as_ref().err().map(ToString::to_string),
            report["exit"].clone(),
            stub.asked(),
            rows(
                temp.path(),
                "SELECT exit, stopped_by, planned, left_missing FROM runs"
            )?,
            rows(temp.path(), "SELECT kind, verdict FROM attempts")?
        ),
        (
            "disallowed",
            Some("robots.txt of api.massive.com refuses the run: disallowed".to_owned()),
            json!({"code": 2, "error_code": "robots_refused", "retryable": false}),
            vec![robots_url()],
            vec!["2|robots|3|3".to_owned()],
            vec!["robots|usable".to_owned()]
        )
    );
    Ok(())
}

/// Every answer but a 200 that parses and a 404 stops the run, each under its reason, with the
/// attempt closed under `verdict_of`'s verdict: a no under `robots_refused`, exit 2, suggesting
/// nothing; an outage under `robots_stopped`, exit 7, suggesting its argv.
/// Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3b-1 as built".
#[test]
fn a_robots_answer_that_is_neither_200_nor_404_asks_nothing_else() -> TestResult {
    let mut seen = Vec::new();
    for reply in [
        Reply::Status(401, Vec::new()),
        Reply::Status(403, Vec::new()),
        Reply::Status(408, Vec::new()),
        Reply::Status(302, Vec::new()),
        Reply::OverLimit(OK, ROBOTS.to_vec()),
        Reply::Status(429, Vec::new()),
        Reply::Status(503, Vec::new()),
        Reply::Transport,
        Reply::Status(OK, NOT_JSON.to_vec()),
        Reply::Status(OK, b"User-agent: *\nCrawl-delay: 14\n".to_vec()),
    ] {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(&robots_url(), reply);
        let ended = run(temp.path(), &stub, RUN)?.map(|report| (report.value, report.exit));
        let (argv, mut err) = (["marketvault".to_owned()], Vec::new());
        let exit = render(&ended, Format::Json, &argv, &mut Vec::new(), &mut err);
        let object: Value = serde_json::from_slice(&err)?;
        let verdict = rows(temp.path(), "SELECT verdict FROM attempts")?.join(",");
        seen.push((
            object["details"]["reason"].clone(),
            verdict.clone(),
            json!([exit, object["code"], object["suggestions"]]),
            object["details"]["report"]["exit"]["error_code"] == object["code"]
                && object["details"]["report"]["robots"]["verdict"] == verdict,
            stub.asked().len(),
        ));
    }
    let ended = |reason: &str, verdict: &str, told: Value| {
        (json!(reason), verdict.to_owned(), told, true, 1)
    };
    let refused = json!([2, "robots_refused", []]);
    let stopped = json!([7, "robots_stopped", [["marketvault"]]]);
    assert_eq!(
        seen,
        vec![
            ended("not_answered", "permanent_failure", refused.clone()),
            ended("not_answered", "permanent_failure", refused.clone()),
            ended("not_answered", "permanent_failure", refused.clone()),
            ended("not_answered", "permanent_failure", refused.clone()),
            ended("not_answered", "permanent_failure", refused.clone()),
            ended("not_answered", "transient_failure", stopped.clone()),
            ended("not_answered", "transient_failure", stopped.clone()),
            ended("not_answered", "transient_failure", stopped),
            ended("unparseable", "usable", refused.clone()),
            ended("crawl_delay_over_interval", "usable", refused),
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
                "SELECT s.session, s.state, s.decided_seq = s.answer_seq, a.kind, a.target, a.url,
                        a.outcome, a.verdict, a.rows, a.refusal, a.truncated, b.bytes,
                        b.stored_bytes, a.opened_at, a.requested_at, a.received_at,
                        a.response_headers
                   FROM sessions s JOIN attempts a ON a.seq = s.answer_seq
                   JOIN blobs b ON b.digest = a.raw_blob"
            )?,
            stored < bytes
        ),
        (
            vec![format!(
                "2025-01-15|held|1|grouped_daily|2025-01-15|{}|ok|usable|5007|null|0|{bytes}|{stored}|\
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
/// not held either, and the run goes on to the session after it. Mutations 2026-12-28, each
/// red here: `< ROW_FLOOR` made `<=`; the floor made 0; the floor compared with the body's
/// stated count; an unusable 200 stopping the run.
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
    let the_second_left_missing = (
        vec!["2025-01-15".to_owned(), "2025-01-17".to_owned()],
        vec![
            "2025-01-15|usable|5000|null".to_owned(),
            "2025-01-16|transient_failure|4999|under_floor".to_owned(),
            "2025-01-17|usable|5000|null".to_owned(),
        ],
    );
    assert_eq!(seen, vec![the_second_left_missing; 2]);
    Ok(())
}

/// Section 13.4's answer table, one reply a row, answered for the first of three sessions: what
/// the attempt keeps, that the session is not held, under what the run stopped, the closed
/// reason and how many urls the run asked (4: it went on; 2: it stopped). What a body states
/// of itself is read before its row count. `refusal` is NULL for a transient failure.
/// Mutations 2026-12-28, each red here: a body with no `results` read as 0 rows under the
/// floor; an over-limit body closed transient; a 429 given a refusal; the run stopping after an
/// over-limit body; the `status` check dropped; the `adjusted` check dropped; a body with no
/// `adjusted` member held; the floor read before `status`, and before `adjusted`; `adjusted`
/// read before `status`.
#[test]
fn an_answer_that_is_not_held_keeps_its_body_and_names_why() -> TestResult {
    let saying = |rows: usize, adjusted: &str, status: &str| {
        Reply::Status(
            OK,
            grouped_body_saying(rows, rows, ("", 1), adjusted, status),
        )
    };
    let (raw, adjusted) = (r#""adjusted":false,"#, r#""adjusted":true,"#);
    let body = |bytes: &[u8]| Reply::Status(OK, bytes.to_vec());
    let status = |status: u16| Reply::Status(status, NOT_JSON.to_vec());
    let replies = [
        body(br#"{"status":"OK"}"#),
        status(OK),
        body(b"[]"),
        body(br#"{"results":7}"#),
        saying(FLOOR, raw, "DELAYED"),
        saying(FLOOR, adjusted, "OK"),
        saying(FLOOR, "", "OK"),
        saying(FLOOR - 1, adjusted, "DELAYED"),
        saying(FLOOR - 1, adjusted, "OK"),
        Reply::OverLimit(OK, NOT_JSON.to_vec()),
        status(403),
        status(429),
    ];
    let mut seen = Vec::new();
    for reply in replies {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(&session_url("2025-01-15"), reply);
        let ended = run(temp.path(), &stub, RUN)?;
        let listed = match &ended {
            Ok(report) => report.value["unusable"][0].clone(),
            Err(MarketError::VendorUnreachable { report, .. }) => report["unusable"][0].clone(),
            Err(other) => return Err(format!("another error: {other:?}").into()),
        };
        let attempt = rows(
            temp.path(),
            "SELECT verdict, rows, refusal, raw_blob IS NOT NULL, truncated,
                    (SELECT count(*) FROM sessions WHERE session = target),
                    (SELECT stopped_by FROM runs)
               FROM attempts WHERE target = '2025-01-15'",
        )?;
        seen.push(format!(
            "{} reason {} asked {}",
            attempt.concat(),
            listed["reason"],
            stub.asked().len()
        ));
    }
    // verdict|rows|refusal|body kept|truncated|session rows|stopped_by, `reason`, urls asked.
    assert_eq!(
        seen,
        [
            "transient_failure|null|results_absent|1|0|0|null reason null asked 4",
            "transient_failure|null|unparseable|1|0|0|null reason \"not_json\" asked 4",
            "transient_failure|null|unparseable|1|0|0|null reason \"not_an_object\" asked 4",
            "transient_failure|null|unparseable|1|0|0|null reason \"results_no_array\" asked 4",
            "transient_failure|5000|status_not_ok|1|0|0|null reason null asked 4",
            "transient_failure|5000|adjusted_not_as_asked|1|0|0|null reason null asked 4",
            "transient_failure|5000|adjusted_not_as_asked|1|0|0|null reason null asked 4",
            "transient_failure|4999|status_not_ok|1|0|0|null reason null asked 4",
            "transient_failure|4999|adjusted_not_as_asked|1|0|0|null reason null asked 4",
            "permanent_failure|null|over_limit|1|1|0|null reason null asked 4",
            "permanent_failure|null|refused|1|0|0|refused reason null asked 2",
            "transient_failure|null|null|1|0|0|transient reason null asked 2",
        ]
    );
    Ok(())
}

/// `stub`, with the slot of `url` opening after any deadline handed over.
fn late(mut stub: Stub, url: &str) -> Stub {
    stub.late = Some(url.to_owned());
    stub
}

/// The sessions asked, in order, as days.
fn sessions_asked(stub: &Stub) -> Vec<String> {
    stub.asked()
        .iter()
        .filter(|url| **url != robots_url())
        .filter_map(|url| url.split('?').next()?.rsplit('/').next())
        .map(str::to_owned)
        .collect()
}

/// Each session row with the days its two attempts asked.
const SESSION_ROWS: &str = "SELECT s.session, s.state, a.target, d.target
      FROM sessions s JOIN attempts a ON a.seq = s.answer_seq
      JOIN attempts d ON d.seq = s.decided_seq ORDER BY s.session";

/// The run stops at the third answer in a row that left its session missing, whatever the
/// refusal, `third_refusal` in the run's row and in `ledger check`; after two, a 401 or an unproved
/// 403 is `refused`; a session held or closed starts the count again; `--limit` bounds the list.
/// Mutations: architecture.md section 13.8, "Step 3a-3", "3a-3b" and "Step 3b-1 as built".
#[test]
fn the_third_refusal_in_a_row_stops_the_run_and_a_held_session_starts_the_count_again() -> TestResult
{
    let failing = |sessions: &[(&str, Reply)]| {
        sessions
            .iter()
            .fold(Stub::serving(&SEVEN), |stub, (text, reply)| {
                stub.replacing(&session_url(text), reply.clone())
            })
    };
    let cut = Reply::OverLimit(OK, NOT_JSON.to_vec());
    let partial = Reply::OverLimit(PARTIAL, NOT_JSON.to_vec());
    let absent = Reply::Status(OK, br#"{"status":"OK"}"#.to_vec());
    let apart = failing(&[
        ("2025-01-15", under_floor()),
        ("2025-01-16", cut.clone()),
        ("2025-01-21", under_floor()),
        ("2025-01-22", absent.clone()),
    ]);
    // Asked by an earlier run, 2025-01-15 is refused after two newer days: no older day precedes.
    let around_a_close = failing(&[
        ("2025-01-15", partial.clone()),
        ("2025-01-16", partial.clone()),
        ("2025-01-17", partial.clone()),
        ("2025-01-23", partial.clone()),
        ("2025-01-24", partial.clone()),
    ])
    .answering(&session_url("2025-01-15"), not_served());
    let together = failing(&[
        ("2025-01-16", under_floor()),
        ("2025-01-17", absent),
        ("2025-01-21", cut),
    ]);
    let key_died = failing(&[
        ("2025-01-15", under_floor()),
        ("2025-01-16", under_floor()),
        ("2025-01-17", Reply::Status(401, Vec::new())),
    ]);
    // The second run counts 2025-01-17 and 2025-01-21, then probes 2025-01-16 for 2025-01-15.
    let at_a_probe = failing(&[
        ("2025-01-15", partial.clone()),
        ("2025-01-16", partial),
        ("2025-01-17", under_floor()),
        ("2025-01-21", under_floor()),
    ])
    .answering(&session_url("2025-01-15"), not_served())
    .answering(&session_url("2025-01-16"), under_floor());
    let probing = TempDir::new()?;
    drop(run(probing.path(), &at_a_probe, "2025-01-23T10:10:00Z")?);
    let probed = run(probing.path(), &at_a_probe, NEXT_RUN)??;
    let left_pending = failing(&[
        ("2025-01-15", Reply::OverLimit(PARTIAL, NOT_JSON.to_vec())),
        ("2025-01-16", under_floor()),
        ("2025-01-17", under_floor()),
    ])
    .answering(&session_url("2025-01-15"), not_served());
    let pending = TempDir::new()?;
    drop(run(pending.path(), &left_pending, "2025-01-22T10:10:00Z")?);
    let left = run(pending.path(), &left_pending, RUN)??;
    let (first, second, third) = (TempDir::new()?, TempDir::new()?, TempDir::new()?);
    let after_two = run(TempDir::new()?.path(), &key_died, LATER_RUN)??;
    let two_listed = ask_by(first.path(), None, 2)?;
    let went_on = run_asking(&two_listed, &apart, LATER_RUN)??;
    let two_of_three = ask_by(second.path(), None, 2)?;
    let stopped = run_asking(&two_of_three, &together, LATER_RUN)??;
    drop(run(third.path(), &around_a_close, RUN)?);
    let closed_between = run(third.path(), &around_a_close, LATER_RUN)??;
    let saying = |adjusted: &str, status: &str| {
        Reply::Status(
            OK,
            grouped_body_saying(FLOOR, FLOOR, ("", 1), adjusted, status),
        )
    };
    let mut last_asked = Vec::new();
    for reply in [
        not_served(),
        saying(r#""adjusted":false,"#, "DELAYED"),
        saying(r#""adjusted":true,"#, "OK"),
        Reply::Status(OK, NOT_JSON.to_vec()),
    ] {
        let temp = TempDir::new()?;
        let each = failing(&[
            ("2025-01-16", reply.clone()),
            ("2025-01-17", reply.clone()),
            ("2025-01-21", reply),
        ]);
        drop(run(temp.path(), &each, LATER_RUN)?);
        last_asked.push(sessions_asked(&each).last().cloned());
    }
    let told = |report: &marketvault::collect::Report| {
        (
            report.value["sessions"].clone(),
            report.value["stopped_by"].clone(),
            report.value["stopped"]["session"].clone(),
            report.value["unusable"]
                .as_array()
                .map_or(0, std::vec::Vec::len),
            report.value["exit"]["error_code"].clone(),
            report.value["unusable"][0]["rows"].clone(),
        )
    };
    assert_eq!(
        (
            told(&went_on),
            told(&stopped),
            sessions_asked(&together).last().cloned(),
            json!([
                checked(second.path(), "2025-01-30T12:00:00Z")??.value["last_run"]["stopped_by"],
                after_two.value["stopped_by"],
                probed.value["stopped_by"],
                probed.value["stopped"]["session"],
                left.value["stopped_by"],
                left.value["stopped"]["session"]
            ]),
            last_asked,
            closed_between.value["sessions"].clone(),
            closed_between.value["stopped_by"].clone()
        ),
        (
            (
                json!({"planned": 7, "asked": 7, "held": 3, "closed_outside": 0, "left_missing": 4}),
                json!(null),
                json!(null),
                2,
                json!("partial_collect"),
                json!(4999)
            ),
            (
                json!({"planned": 7, "asked": 4, "held": 1, "closed_outside": 0, "left_missing": 6}),
                json!("third_refusal"),
                json!("2025-01-21"),
                2,
                json!("partial_collect"),
                json!(4999)
            ),
            Some("2025-01-21".to_owned()),
            json!([
                "third_refusal",
                "refused",
                "third_refusal",
                "2025-01-16",
                "refused",
                "2025-01-15"
            ]),
            vec![Some("2025-01-21".to_owned()); 4],
            json!({"planned": 7, "asked": 7, "held": 2, "closed_outside": 1, "left_missing": 4}),
            json!(null)
        )
    );
    Ok(())
}

/// Rules 2, 3 and 1 of section 13.4 over two runs: the newest missing session is asked after
/// the first refusal and closes it; a later refusal closes itself; the next run asks neither.
/// Mutations: architecture.md section 13.8, "Step 3a-3 as built".
#[test]
fn a_403_not_authorized_closes_outside_history_by_a_later_usable_answer_of_its_run_and_is_never_asked_again(
) -> TestResult {
    let temp = TempDir::new()?;
    let refused = ["2025-01-15", "2025-01-16", "2025-01-17"];
    let stub = late(refusing(&SEVEN, &refused), &session_url("2025-01-17"));
    let within_the_hour = ask_by(temp.path(), Some(Deadline::After(3_600)), DEFAULT_LIMIT)?;
    let report = run_asking(&within_the_hour, &stub, LATER_RUN)??;
    let next = refusing(&SEVEN[3..], &refused).answering(&session_url("2025-01-27"), usable());
    let again = run(temp.path(), &next, "2025-01-31T10:10:00Z")??;
    // Three runs leave 2025-01-15 asked longest ago, then the 17th, then the 16th: the fourth
    // asks them in that order, and its probe is the newest day left, not the last of them.
    let apart = TempDir::new()?;
    let (lost, partial) = (
        Reply::Status(503, Vec::new()),
        Reply::OverLimit(PARTIAL, NOT_JSON.to_vec()),
    );
    let turns = [
        ("2025-01-15", vec![lost.clone(), lost.clone(), not_served()]),
        ("2025-01-16", vec![partial.clone(), lost, usable()]),
        ("2025-01-17", vec![partial, usable()]),
    ]
    .into_iter()
    .fold(Stub::serving(&[]), |stub, (day, replies)| {
        replies
            .into_iter()
            .fold(stub, |stub, reply| stub.answering(&session_url(day), reply))
    });
    for at in [
        "2025-01-22T10:10:00Z",
        "2025-01-23T10:10:00Z",
        RUN,
        AFTER_RUN,
    ] {
        drop(run(apart.path(), &turns, at)?);
    }
    assert_eq!(
        (
            report.value["unusable"].as_array().map(Vec::len),
            (report.exit, report.value["sessions"].clone()),
            (again.exit, again.value["sessions"].clone()),
            rows(temp.path(), SESSION_ROWS)?
                .into_iter()
                .take(3)
                .collect(),
            rows(temp.path(), "SELECT closed_outside, left_missing FROM runs")?,
            sessions_asked(&next),
            sessions_asked(&turns).join(" ").replace("2025-01-", ""),
            rows(apart.path(), SESSION_ROWS)?.into_iter().next()
        ),
        (
            Some(2),
            (
                8,
                json!({"planned": 7, "asked": 3, "held": 1, "closed_outside": 2, "left_missing": 4})
            ),
            (
                0,
                json!({"planned": 5, "asked": 5, "held": 4, "closed_outside": 1, "left_missing": 0})
            ),
            vec![
                "2025-01-15|outside_history|2025-01-15|2025-01-24".to_owned(),
                "2025-01-16|outside_history|2025-01-16|2025-01-16".to_owned(),
                "2025-01-17|outside_history|2025-01-17|2025-01-27".to_owned(),
            ],
            vec!["2|4".to_owned(), "1|0".to_owned()],
            ["01-17", "01-27", "01-21", "01-22", "01-23"]
                .map(|day| format!("2025-{day}"))
                .to_vec(),
            "15 16 15 17 16 15 17 16".to_owned(),
            Some("2025-01-15|outside_history|2025-01-15|2025-01-17".to_owned())
        )
    );
    Ok(())
}

/// Rule 4: a run that cannot hold its newest missing session, or has no other to ask, closes
/// nothing and stops there; the next run asks the refused session again, after those never asked.
/// Mutations: architecture.md section 13.8, "Step 3a-3 as built".
#[test]
fn a_run_that_cannot_hold_its_newest_missing_session_stops_and_closes_no_session() -> TestResult {
    let mut seen = Vec::new();
    for (at, probe) in [
        (LATER_RUN, Some(not_served())),
        (LATER_RUN, Some(under_floor())),
        ("2025-01-22T10:10:00Z", None),
    ] {
        let temp = TempDir::new()?;
        let stub = refusing(&SEVEN, &["2025-01-15"]);
        let stub = match probe {
            Some(reply) => stub.replacing(&session_url("2025-01-24"), reply),
            None => stub,
        };
        let report = run(temp.path(), &stub, at)??;
        let again = Stub::serving(&SEVEN);
        drop(run(temp.path(), &again, "2025-01-30T12:00:00Z")?);
        seen.push((
            sessions_asked(&stub),
            json!([
                report.value["stopped_by"],
                report.value["stopped"]["session"],
                report.value["sessions"]["closed_outside"],
                report.value["exit"]["error_code"]
            ]),
            sessions_asked(&again)
                .iter()
                .position(|day| day == "2025-01-15"),
        ));
    }
    let stopped = |asked: &[&str], stopped_by: &str, never_asked: usize| {
        (
            asked.iter().map(|day| (*day).to_owned()).collect(),
            json!([stopped_by, asked.last(), 0, "vendor_refused_all"]),
            Some(never_asked),
        )
    };
    assert_eq!(
        seen,
        vec![
            stopped(&["2025-01-15", "2025-01-24"], "refused", 5),
            stopped(&["2025-01-15", "2025-01-24"], "transient", 5),
            stopped(&["2025-01-15"], "refused", 6),
        ]
    );
    Ok(())
}

/// Rule 5: a refused session stays missing and is counted, with no probe, while an older day
/// asked by this run or an earlier one is not closed `outside_history`, whatever came back, and
/// once it was itself answered 200.
/// Mutations: architecture.md section 13.8, "Step 3a-3 as built" and "Step 3a-3b as built".
#[test]
fn a_403_not_authorized_for_a_session_a_held_one_precedes_is_not_outside_history() -> TestResult {
    let temp = TempDir::new()?;
    let stub = refusing(&PLANNED, &["2025-01-16"]);
    let report = run(temp.path(), &stub, RUN)??;
    let next = refusing(&["2025-01-17", "2025-01-21"], &["2025-01-16"]);
    let again = run(temp.path(), &next, NEXT_RUN)??;
    let proved = TempDir::new()?;
    let after_proof = run(
        proved.path(),
        &refusing(&SEVEN, &["2025-01-15", "2025-01-17"]),
        LATER_RUN,
    )??;
    let asked = TempDir::new()?;
    // An earlier run's 503 for 2025-01-15: the next asks 2025-01-16 first, and only the store's
    // read of that attempt precedes it.
    let once_lost = refusing(&SEVEN, &["2025-01-16"])
        .replacing(&session_url("2025-01-15"), Reply::Status(503, Vec::new()))
        .answering(&session_url("2025-01-15"), usable());
    drop(run(asked.path(), &once_lost, "2025-01-22T10:10:00Z")?);
    let after_an_older_ask = run(asked.path(), &once_lost, LATER_RUN)??;
    let own = TempDir::new()?;
    // A 200 cut at the limit stores no row count and holds nothing: its status alone is read.
    let cut = Reply::OverLimit(OK, NOT_JSON.to_vec());
    let answered = Stub::serving(&PLANNED).replacing(&session_url("2025-01-15"), cut);
    drop(run(own.path(), &answered, RUN)?);
    let thrice = refusing(&SEVEN, &["2025-01-15", "2025-01-23", "2025-01-24"]);
    let after_its_own_200 = run(own.path(), &thrice, LATER_RUN)??;
    assert_eq!(
        (
            (
                sessions_asked(&thrice),
                after_its_own_200.value["sessions"].clone(),
                after_its_own_200.value["stopped_by"].clone()
            ),
            (
                sessions_asked(&once_lost).into_iter().take(3).collect(),
                after_an_older_ask.value["sessions"].clone()
            ),
            rows(
                asked.path(),
                "SELECT session, state FROM sessions ORDER BY session LIMIT 2"
            )?,
            sessions_asked(&stub),
            report.value["sessions"].clone(),
            (
                report.value["stopped_by"].clone(),
                report.value["exit"]["error_code"].clone()
            ),
            report.value["unusable"][0]["refusal"].clone(),
            sessions_asked(&next),
            again.value["sessions"].clone(),
            rows(temp.path(), "SELECT session, state FROM sessions")?,
            after_proof.value["sessions"].clone(),
            rows(
                proved.path(),
                "SELECT session FROM sessions WHERE state = 'outside_history'"
            )?
        ),
        (
            (
                ["21", "22", "23", "24", "15"]
                    .map(|day| format!("2025-01-{day}"))
                    .to_vec(),
                json!({"planned": 5, "asked": 5, "held": 2, "closed_outside": 0, "left_missing": 3}),
                json!("third_refusal")
            ),
            (
                ["15", "16", "17"]
                    .map(|day| format!("2025-01-{day}"))
                    .to_vec(),
                json!({"planned": 7, "asked": 7, "held": 6, "closed_outside": 0, "left_missing": 1})
            ),
            ["15", "17"]
                .map(|day| format!("2025-01-{day}|held"))
                .to_vec(),
            PLANNED.map(str::to_owned).to_vec(),
            json!({"planned": 3, "asked": 3, "held": 2, "closed_outside": 0, "left_missing": 1}),
            (json!(null), json!("partial_collect")),
            json!("not_authorized"),
            vec!["2025-01-21".to_owned(), "2025-01-16".to_owned()],
            json!({"planned": 2, "asked": 2, "held": 1, "closed_outside": 0, "left_missing": 1}),
            vec![
                "2025-01-15|held".to_owned(),
                "2025-01-17|held".to_owned(),
                "2025-01-21|held".to_owned()
            ],
            json!({"planned": 7, "asked": 7, "held": 5, "closed_outside": 1, "left_missing": 1}),
            vec!["2025-01-15".to_owned()]
        )
    );
    Ok(())
}

/// Five daily runs on one store, each after the first with one session that opened since.
const DAILY: [&str; 5] = [
    LATER_RUN,
    "2025-01-31T10:10:00Z",
    "2025-02-03T10:10:00Z",
    "2025-02-04T10:10:00Z",
    "2025-02-05T10:10:00Z",
];
const AFTER_DAILY: &str = "2025-02-05T12:00:00Z";
/// The sessions that open over [`DAILY`], after [`SEVEN`].
const OPENING: [&str; 4] = ["2025-01-27", "2025-01-28", "2025-01-29", "2025-01-30"];

/// Section 13.4's order over [`DAILY`], a row per set of standing answers: the days each run
/// asked, what it held, closed and ended as; none is `off-plan`, its dry run's order left, or
/// `unstated`, that order not `ledger check`'s. Mutations: 13.8, "Step 3a-3b as built".
#[test]
fn standing_refusals_are_asked_after_the_sessions_never_asked_least_recently_asked_first(
) -> TestResult {
    let absent = Reply::Status(OK, br#"{"status":"OK"}"#.to_vec());
    let partial = Reply::OverLimit(PARTIAL, NOT_JSON.to_vec());
    let unknown = Reply::Status(404, NOT_JSON.to_vec());
    let three = |reply: &Reply| ["22", "23", "24"].map(|day| (day, reply.clone())).to_vec();
    let standing = [
        three(&absent),
        three(&not_served()),
        vec![("23", under_floor()), ("24", under_floor())],
        vec![("16", unknown.clone())],
        [three(&absent), vec![("21", absent.clone())]].concat(),
        vec![
            ("15", partial),
            ("16", not_served()),
            ("17", not_served()),
            ("24", unknown),
        ],
    ];
    let days = |listed: &Value| -> Vec<String> {
        let listed = listed.as_array().map_or(&[][..], Vec::as_slice);
        let days = listed
            .iter()
            .filter_map(|day| day["session"].as_str().or(day.as_str()));
        days.map(|day| day.replace("2025-01-", "")).collect()
    };
    let mut seen = Vec::new();
    for replies in standing {
        let temp = TempDir::new()?;
        let mut runs = Vec::new();
        for at in DAILY {
            let served = Stub::serving(&[SEVEN.as_slice(), OPENING.as_slice()].concat());
            let stub = replies.iter().fold(served, |stub, (day, reply)| {
                stub.replacing(&session_url(&format!("2025-01-{day}")), reply.clone())
            });
            let planned = days(&dry_run(&ask(temp.path())?, &Tick::at(at)?)?.value["plan"]);
            let stated = match checked(temp.path(), at)? {
                Ok(read) => days(&read.value["missing"]) == planned,
                Err(_) => !temp.path().join(LOG).exists(),
            };
            let report = run(temp.path(), &stub, at)??.value;
            let asked = days(&json!(sessions_asked(&stub)));
            runs.push(format!(
                "{}|{}|{}|{}{}{}",
                asked.join(" "),
                report["sessions"]["held"],
                report["sessions"]["closed_outside"],
                report["exit"]["error_code"].as_str().unwrap_or_default(),
                if planned.starts_with(&asked) {
                    ""
                } else {
                    " off-plan"
                },
                if stated { "" } else { " unstated" },
            ));
        }
        let left = checked(temp.path(), AFTER_DAILY)??.value["sessions"].clone();
        runs.push(format!(
            "{} held, {} outside, {} missing",
            left["held"], left["outside_history"], left["missing"]
        ));
        seen.push(runs);
    }
    let later = |first: &str, days: [&str; 4]| -> Vec<String> {
        let runs = OPENING.iter().zip(days).map(|(new, again)| {
            format!(
                "{} {again}|1|0|partial_collect",
                new.replace("2025-01-", "")
            )
        });
        std::iter::once(first.to_owned()).chain(runs).collect()
    };
    let with = |mut runs: Vec<String>, left: &str| {
        runs.push(left.to_owned());
        runs
    };
    let three_standing = with(
        later("15 16 17 21 22 23 24|4|0|partial_collect", ["22 23 24"; 4]),
        "8 held, 0 outside, 3 missing",
    );
    // 2025-01-15 is asked and never closed, so the 403s of the 16th and 17th are counted.
    let preceded = [
        "15 16 17|0|0|vendor_refused_all",
        "21 22 23 24|3|0|partial_collect",
        "27 28 15 16 17|2|0|partial_collect",
        "29 24|1|0|partial_collect",
        "30 15 16 17|1|0|partial_collect",
        "7 held, 0 outside, 4 missing",
    ];
    assert_eq!(
        seen,
        vec![
            three_standing.clone(),
            three_standing,
            with(
                later("15 16 17 21 22 23 24|5|0|partial_collect", ["23 24"; 4]),
                "9 held, 0 outside, 2 missing"
            ),
            vec![
                "15 16|1|0|partial_collect".to_owned(),
                "17 21 22 23 24 27 16|6|0|partial_collect".to_owned(),
                "28 16|1|0|partial_collect".to_owned(),
                "29 16|1|0|partial_collect".to_owned(),
                "30 16|1|0|partial_collect".to_owned(),
                "10 held, 0 outside, 1 missing".to_owned(),
            ],
            vec![
                "15 16 17 21 22 23|3|0|partial_collect".to_owned(),
                "24 27 21 22 23|1|0|partial_collect".to_owned(),
                "28 24 21 22|1|0|partial_collect".to_owned(),
                "29 23 24 21|1|0|partial_collect".to_owned(),
                "30 22 23 24|1|0|partial_collect".to_owned(),
                "7 held, 0 outside, 4 missing".to_owned(),
            ],
            preceded.map(str::to_owned).to_vec(),
        ]
    );
    Ok(())
}

/// One fetch per session: the next run asks the session that opened since, then the one the first
/// left missing, and none it holds. Mutation 2026-12-28, the plan not reading `sessions`: red.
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
                session_url("2025-01-21"),
                session_url("2025-01-17")
            ],
            json!({"planned": 2, "asked": 2, "held": 2, "closed_outside": 0, "left_missing": 0}),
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

/// A 401, a 403 whose body names another status or is no JSON, and a status the table has no
/// row for stop the run `refused` at once, whatever the body says; the report names the session
/// and the status. Mutations 2026-12-28, each red here: a 404 read as transient; a permanent
/// stop named `transient` in `stopped_by`; every 403 read `NotAuthorized`; a 401 read by its
/// body; the run going on after an answer read `refused`.
#[test]
fn a_401_a_403_and_a_status_no_row_names_stop_the_run() -> TestResult {
    let answers = [
        (401, NOT_SERVED),
        (
            403,
            &br#"{"status":"FORBIDDEN","message":"NOT_AUTHORIZED"}"#[..],
        ),
        (403, NOT_JSON),
        (404, NOT_SERVED),
        (400, NOT_SERVED),
        (204, NOT_SERVED),
        (302, NOT_SERVED),
    ];
    let mut seen = Vec::new();
    for (status, body) in answers {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(
            &session_url("2025-01-16"),
            Reply::Status(status, body.to_vec()),
        );
        let report = run(temp.path(), &stub, RUN)??;
        seen.push((
            report.value["stopped_by"].clone(),
            report.value["stopped"]["session"].clone(),
            report.value["stopped"]["status"].clone(),
            report.value["stopped"]["refusal"].clone(),
            stub.asked().len(),
        ));
    }
    let refused = |(status, _): (u16, &[u8])| {
        (
            json!("refused"),
            json!("2025-01-16"),
            json!(status),
            json!("refused"),
            3,
        )
    };
    assert_eq!(seen, answers.map(refused).to_vec());
    Ok(())
}

/// Section 13.4's exit table, one run per bucket, with `runs.stopped_by`, and `changed` false
/// for a run that asked and held nothing. The table is read from what the run left: a run no
/// answer stopped ends `partial_collect` when a session stays missing. Mutations 2026-12-28,
/// each red here: `vendor_unreachable` given exit 8; a permanent failure read as transient in
/// `Stop`; `held > 0` made `held > 1`; `vendor_refused_all` named `partial_collect`; `changed`
/// from `asked`; `changed` from `planned`; exit 0 for a run no answer stopped; the failures
/// read from the stopping answer alone; a run the deadline stopped before any answer failed
/// given exit 0; every run the deadline stopped named `partial_collect`.
#[test]
fn every_bucket_of_the_exit_table_has_one_arm() -> TestResult {
    let [first, second, third] = PLANNED.map(session_url);
    let cut = Reply::OverLimit(OK, NOT_JSON.to_vec());
    let buckets = [
        Stub::serving(&PLANNED),
        Stub::serving(&PLANNED).replacing(&second, Reply::Status(503, Vec::new())),
        Stub::serving(&PLANNED).replacing(&second, Reply::Status(401, Vec::new())),
        Stub::serving(&PLANNED).replacing(&second, under_floor()),
        Stub::serving(&PLANNED).replacing(&first, Reply::Status(401, Vec::new())),
        Stub::serving(&[])
            .answering(&first, cut)
            .answering(&second, under_floor())
            .answering(&third, under_floor()),
        Stub::serving(&PLANNED).replacing(&first, Reply::Status(503, Vec::new())),
        Stub::serving(&[])
            .answering(&first, under_floor())
            .answering(&second, under_floor())
            .answering(&third, under_floor()),
        Stub::serving(&PLANNED).replacing(&first, Reply::GateHeld),
        Stub::serving(&PLANNED).replacing(&robots_url(), Reply::Status(500, Vec::new())),
        Stub::serving(&PLANNED).replacing(&robots_url(), Reply::Status(403, Vec::new())),
        Stub::serving(&PLANNED).replacing(
            &robots_url(),
            Reply::Status(
                OK,
                b"User-agent: *\nDisallow: /v2/aggs/*/2025-01-16\n".to_vec(),
            ),
        ),
        late(Stub::serving(&PLANNED), &first),
        late(
            Stub::serving(&PLANNED).replacing(&first, under_floor()),
            &second,
        ),
    ];
    let mut seen = Vec::new();
    for stub in &buckets {
        let temp = TempDir::new()?;
        let asking = ask_by(temp.path(), Some(Deadline::After(3_600)), DEFAULT_LIMIT)?;
        let ended = run_asking(&asking, stub, RUN)?;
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
            rows(temp.path(), "SELECT exit, stopped_by FROM runs")?.join(","),
        ));
    }
    let bucket = |code: Value, exit: u8, changed: Option<bool>, stopped_by: &str| {
        (
            code,
            exit,
            changed.map(Value::Bool),
            format!("{exit}|{stopped_by}"),
        )
    };
    assert_eq!(
        seen,
        vec![
            bucket(Value::Null, 0, Some(true), "null"),
            bucket(json!("partial_collect"), 8, Some(true), "transient"),
            bucket(json!("partial_collect"), 8, Some(true), "refused"),
            bucket(json!("partial_collect"), 8, Some(true), "null"),
            bucket(json!("vendor_refused_all"), 8, Some(false), "refused"),
            bucket(json!("vendor_refused_all"), 8, Some(false), "third_refusal"),
            bucket(json!("vendor_unreachable"), 7, None, "transient"),
            bucket(json!("vendor_unreachable"), 7, None, "third_refusal"),
            bucket(json!("gate_refused"), 7, None, "gate_refused"),
            bucket(json!("robots_stopped"), 7, None, "robots"),
            bucket(json!("robots_refused"), 2, None, "robots"),
            bucket(json!("robots_refused"), 2, None, "robots"),
            bucket(json!("partial_collect"), 8, Some(false), "deadline"),
            bucket(json!("vendor_unreachable"), 7, None, "deadline"),
        ]
    );
    Ok(())
}

/// Exit 7 leaves stdout empty: the report rides the error object's `details`, with the session
/// and the status in its text (section 5.1); an argv holding `--deadline` is not suggested again.
/// Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3a-3 as built".
#[test]
fn a_run_that_held_nothing_and_failed_transiently_is_vendor_unreachable_with_its_report_in_details(
) -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::serving(&PLANNED)
        .replacing(&session_url("2025-01-15"), under_floor())
        .replacing(&session_url("2025-01-16"), Reply::Status(503, Vec::new()));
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
    let mut suggested = Vec::new();
    for option in [
        "--deadline-after=60",
        "--deadline",
        "--deadline=2030-01-01T00:00:00Z",
    ] {
        let (argv, mut dated) = (["marketvault", option].map(str::to_owned), Vec::new());
        render(&ended, Format::Json, &argv, &mut Vec::new(), &mut dated);
        let object: Value = serde_json::from_slice(&dated)?;
        suggested.push(object["suggestions"].as_array().map(Vec::len));
    }
    assert_eq!(
        (
            exit,
            out.len(),
            object["code"].clone(),
            object["retryable"].clone(),
            object["message"].clone(),
            object["details"]["report"]["sessions"].clone(),
            object["suggestions"].clone(),
            suggested
        ),
        (
            7,
            0,
            json!("vendor_unreachable"),
            json!(true),
            json!(
                "the run held no session and each of its 2 answers that held none failed \
                 transiently: the last, session 2025-01-16, status 503"
            ),
            json!({"planned": 3, "asked": 2, "held": 0, "closed_outside": 0, "left_missing": 3}),
            json!([["marketvault"]]),
            vec![Some(1), Some(0), Some(0)]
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

/// An error mid-run leaves no attempt and no run open, a close the store refuses at `Answered`
/// or at `Finalised` included, and the attempt closed `interrupted` keeps nothing of its answer.
/// Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3a-3 as built".
#[test]
fn an_error_at_the_send_closes_its_attempt_and_its_run() -> TestResult {
    let one = |reply| Stub::serving(&PLANNED).replacing(&session_url("2025-01-15"), reply);
    // `Answered` alone writes `status`: the close of that day's attempt fails there.
    let answered = |day: &str| format!("UPDATE OF status ON attempts WHEN NEW.target = '{day}'");
    let mut seen = Vec::new();
    // What the store refuses: nothing, its blob tree, or the write a trigger is set before.
    for (refused, stub, at) in [
        (String::new(), one(Reply::NoCredential), RUN),
        (String::new(), one(Reply::Budget), RUN),
        (BLOBS.to_owned(), Stub::serving(&PLANNED), RUN),
        (
            "INSERT ON sessions".to_owned(),
            Stub::serving(&PLANNED),
            RUN,
        ),
        (answered("2025-01-15"), Stub::serving(&PLANNED), RUN),
        (
            answered("2025-01-16"),
            refusing(&SEVEN, &["2025-01-15", "2025-01-16"]),
            LATER_RUN,
        ),
        (
            answered("2025-01-24"),
            refusing(&SEVEN, &["2025-01-15"]),
            LATER_RUN,
        ),
    ] {
        let temp = TempDir::new()?;
        if refused == BLOBS {
            std::fs::write(temp.path().join(BLOBS), b"")?;
        } else if !refused.is_empty() {
            Writer::open(temp.path(), &RunId::new("sessions-first"))?
                .db()
                .execute_batch(&format!(
                    "CREATE TRIGGER injected BEFORE {refused}
                     BEGIN SELECT RAISE(ABORT, 'injected'); END;"
                ))?;
        }
        let code = run(temp.path(), &stub, at)?
            .err()
            .map(|why| why.code().name());
        seen.push((
            code,
            rows(
                temp.path(),
                "SELECT kind, outcome, status, verdict, rows, refusal, raw_blob, truncated,
                        response_headers FROM attempts ORDER BY seq DESC LIMIT 1",
            )?,
            rows(
                temp.path(),
                "SELECT exit, stopped_by, finished_at IS NOT NULL, planned FROM runs",
            )?,
            rows(temp.path(), "SELECT count(*) FROM blobs")?,
            rows(
                temp.path(),
                "SELECT session, state FROM sessions ORDER BY session",
            )?,
        ));
    }
    let closed = |code: &'static str, attempt: &str, blobs: &str, sessions: &[&str]| {
        (
            Some(code),
            vec![format!("{attempt}|null|null|null|null|null")],
            vec!["2|error|1|null".to_owned()],
            vec![blobs.to_owned()],
            sessions.iter().map(|row| (*row).to_owned()).collect(),
        )
    };
    let interrupted = "grouped_daily|interrupted|null|null";
    let proved = ["2025-01-15|outside_history", "2025-01-24|held"];
    assert_eq!(
        seen,
        vec![
            closed("credential_key_missing", interrupted, "1", &[]),
            closed("io_failed", interrupted, "1", &[]),
            closed("io_failed", "robots|failed|200|transient_failure", "0", &[]),
            closed("io_failed", "grouped_daily|interrupted|200|null", "1", &[]),
            closed("io_failed", interrupted, "1", &[]),
            closed("io_failed", interrupted, "3", &proved),
            closed("io_failed", interrupted, "2", &[]),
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

/// A swept run keeps its counts NULL: "we did not look" never reads as "nothing happened".
/// Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3a-3 as built".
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
                "SELECT stopped_by, exit, finished_at, planned, held, closed_outside, left_missing
                   FROM runs ORDER BY started_at LIMIT 1"
            )?,
        ),
        (
            json!({"attempts": 1, "runs": 1}),
            vec!["interrupted|null|2025-01-24T10:10:00.000000Z".to_owned()],
            vec!["interrupted|null|2025-01-24T10:10:00.000000Z|null|null|null|null".to_owned()],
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
/// `asked` does not count its session, and the next plan and `ledger check` list it after the one
/// never asked. A wait owed past the deadline ends the run `deadline`.
/// Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3a-3 as built".
#[test]
fn a_gate_refusal_closes_the_attempt_not_sent_and_ends_gate_refused_or_deadline() -> TestResult {
    let mut seen = Vec::new();
    for reply in [Reply::GateHeld, Reply::DeadlineOwed, Reply::DeadlineFree] {
        let temp = TempDir::new()?;
        let stub = Stub::serving(&PLANNED).replacing(&session_url("2025-01-16"), reply);
        let (on_stdout, report) = match run(temp.path(), &stub, RUN)? {
            Ok(report) => (true, report.value),
            Err(MarketError::GateRefused { report, .. }) => (false, report),
            Err(other) => return Err(format!("another error: {other:?}").into()),
        };
        seen.push((
            on_stdout,
            report["sessions"].clone(),
            rows(
                temp.path(),
                "SELECT outcome, verdict, requested_at, raw_blob FROM attempts
                  WHERE target = '2025-01-16'",
            )?,
            rows(temp.path(), "SELECT exit, stopped_by FROM runs")?,
            report["past_deadline"].clone(),
            dry_run(&ask(temp.path())?, &Tick::at(AFTER_RUN)?)?.value["plan"].clone(),
            checked(temp.path(), AFTER_RUN)??.value["missing"][0]["session"].clone(),
        ));
    }
    let not_sent = |on_stdout: bool, run_row: &str, past_deadline: Value| {
        (
            on_stdout,
            json!({"planned": 3, "asked": 1, "held": 1, "closed_outside": 0, "left_missing": 2}),
            vec!["not_sent|null|null|null".to_owned()],
            vec![run_row.to_owned()],
            past_deadline,
            json!(["2025-01-17", "2025-01-16"]),
            json!("2025-01-17"),
        )
    };
    let owed = json!({"go_at": null, "by_server": null, "owed_ms": 13_000, "left_ms": 1_000});
    let free = json!({"go_at": null, "by_server": null, "owed_ms": 0, "left_ms": 0});
    assert_eq!(
        seen,
        vec![
            not_sent(false, "7|gate_refused", json!(null)),
            not_sent(true, "8|deadline", owed),
            not_sent(true, "8|deadline", free)
        ]
    );
    Ok(())
}

/// Section 13.4's deadline, on the stub's reservations of a run that asks robots.txt, seven
/// sessions and the newest one out of its place.
/// Mutations: architecture.md section 13.8, "Step 3a-3 as built".
#[test]
fn the_deadline_is_handed_to_every_reservation_and_deadline_after_counts_from_the_runs_start(
) -> TestResult {
    let at: DateTime<Utc> = "2025-01-30T11:00:00Z".parse()?;
    let mut seen = Vec::new();
    for deadline in [None, Some(Deadline::At(at)), Some(Deadline::After(600))] {
        let temp = TempDir::new()?;
        let stub = refusing(&SEVEN, &["2025-01-15"]);
        let asking = ask_by(temp.path(), deadline, DEFAULT_LIMIT)?;
        let report = run_asking(&asking, &stub, LATER_RUN)??;
        let handed: BTreeSet<Option<String>> = stub
            .reserved
            .borrow()
            .iter()
            .map(|by| by.map(stamp))
            .collect();
        seen.push((
            stub.reserved.borrow().len(),
            handed.into_iter().collect::<Vec<Option<String>>>(),
            report.value["deadline"].clone(),
        ));
    }
    let handed = |by: Option<&str>| (8, vec![by.map(str::to_owned)], json!(by));
    assert_eq!(
        seen,
        vec![
            handed(None),
            handed(Some("2025-01-30T11:00:00.000000Z")),
            handed(Some("2025-01-30T10:20:00.000000Z")),
        ]
    );
    Ok(())
}

/// A request whose slot opens after the deadline has no attempt row, robots.txt as a session,
/// and the run ends `deadline`, exit 8.
/// Mutations: architecture.md section 13.8, "Step 3a-3 as built".
#[test]
fn a_reservation_past_the_deadline_opens_no_attempt_and_the_run_is_partial() -> TestResult {
    let mut seen = Vec::new();
    for (url, by_server) in [(robots_url(), true), (session_url("2025-01-16"), false)] {
        let temp = TempDir::new()?;
        let mut stub = late(Stub::serving(&PLANNED), &url);
        stub.by_server = by_server;
        let asking = ask_by(temp.path(), Some(Deadline::After(60)), DEFAULT_LIMIT)?;
        let report = run_asking(&asking, &stub, RUN)??;
        seen.push((
            json!([
                report.exit,
                report.value["stopped_by"],
                report.value["exit"]["error_code"],
                report.value["sessions"]["asked"],
                report.value["sessions"]["left_missing"],
                report.value["past_deadline"]
            ]),
            stub.asked().len(),
            rows(temp.path(), "SELECT target FROM attempts")?,
            rows(temp.path(), "SELECT exit, stopped_by FROM runs")?,
        ));
    }
    let stopped = |asked: usize, left: usize, by_server: bool, attempts: &[&str]| {
        let late = json!({"go_at": "2025-01-24T10:11:01.000000Z", "by_server": by_server,
                          "owed_ms": null, "left_ms": null});
        (
            json!([8, "deadline", "partial_collect", asked, left, late]),
            attempts.len(),
            attempts.iter().map(|target| (*target).to_owned()).collect(),
            vec!["8|deadline".to_owned()],
        )
    };
    assert_eq!(
        seen,
        vec![
            stopped(0, 3, true, &[]),
            stopped(1, 2, false, &["api.massive.com", "2025-01-15"])
        ]
    );
    Ok(())
}

/// `--dry-run`: the whole plan over no store, and no directory; over a live writer's store what
/// it has not closed, the session of its open attempt in its place, nothing leased or written;
/// another version refused; `--limit` on the list. Mutations: section 13.8, "Step 3a-3 as built".
#[test]
fn a_dry_run_plans_from_the_store_and_the_calendar_and_creates_nothing() -> TestResult {
    let temp = TempDir::new()?;
    let (absent, store) = (temp.path().join("absent"), temp.path().join("store"));
    let whole = dry_run(&ask(&absent)?, &Tick::at(RUN)?)?;
    drop(run(&store, &refusing(&SEVEN, &["2025-01-15"]), LATER_RUN)?);
    let live = Writer::open(&store, &RunId::new("sessions-live"))?;
    live.start_run("2025-02-04T10:00:00Z".parse()?, "a digest")?;
    live.db().execute(
        "INSERT INTO attempts (attempt_id, run_id, kind, target, url, opened_at)
         VALUES ('open', 'sessions-live', 'grouped_daily', '2025-01-27', 'u',
                 '2025-02-04T10:00:01.000000Z')",
        [],
    )?;
    let before = files_under(&store)?;
    let two_listed = ask_by(&store, Some(Deadline::After(60)), 2)?;
    let planned = dry_run(&two_listed, &Tick::at("2025-02-04T10:10:00Z")?)?;
    let after = files_under(&store)?;
    drop(live);
    let at_version = |version: i64| {
        rusqlite::Connection::open(store.join(LOG))?
            .execute_batch(&format!("PRAGMA user_version = {version}"))
    };
    at_version(SCHEMA_VERSION - 1)?;
    let older = dry_run(&ask(&store)?, &Tick::at(RUN)?)
        .err()
        .map(|why| why.code().name());
    at_version(SCHEMA_VERSION)?;
    let digest = canon::FileDigest::of(&std::fs::read(COMMITTED_CALENDAR)?);
    assert_eq!(
        (
            older,
            whole.exit,
            whole.value,
            absent.exists(),
            planned.value["plan"].clone(),
            planned.value["limit"].clone(),
            planned.value["sessions"].clone(),
            planned.value["deadline"].clone(),
            before == after,
            rows(&store, "SELECT count(*) FROM runs")?
        ),
        (
            Some("input_schema_mismatch"),
            0,
            json!({
                "schema": "marketvault.collect/1",
                "run_id": null,
                "at": "2025-01-24T10:10:00.000000Z",
                "dry_run": true,
                "deadline": null,
                "calendar": {"sha256": digest.hex(), "first": "2025-01-02", "last": "2027-12-31"},
                "limit": 50,
                "plan": PLANNED,
                "swept": {"attempts": 0, "runs": 0},
                "robots": null,
                "sessions": {"planned": 3, "asked": 0, "held": 0, "closed_outside": 0, "left_missing": 3},
                "unusable": [],
                "stopped_by": null,
                "stopped": null,
                "past_deadline": null,
                "changed": false,
                "exit": {"code": 0, "error_code": null, "retryable": false},
            }),
            false,
            json!(["2025-01-27", "2025-01-28"]),
            json!(2),
            json!({"planned": 3, "asked": 0, "held": 0, "closed_outside": 0, "left_missing": 3}),
            json!("2025-02-04T10:11:00.000000Z"),
            true,
            vec!["2".to_owned()]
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
                "SELECT run_id, started_at, calendar_sha256, planned, held, closed_outside,
                        left_missing, exit, stopped_by FROM runs"
            )?,
            report.value["calendar"].clone()
        ),
        (
            vec![format!(
                "sessions-20250124T101000.000000Z|2025-01-24T10:10:00.000000Z|{}|3|2|0|1|8|transient",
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
