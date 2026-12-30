//! `ledger check --at` over stores `sessions collect` wrote through a stub (architecture.md
//! section 13.4): exit 1 is the answer no, and the answer is as of `--at`.

mod support;

use std::path::Path;

use marketvault::ledger::Checked;
use marketvault::store::{self, Writer};
use serde_json::json;
use support::*;
use tempfile::TempDir;
use vendor_wire::RunId;

/// After the run of [`RUN`] has ended, before the one of [`NEXT_RUN`] starts.
const BETWEEN: &str = "2025-01-24T12:00:00Z";
/// 2025-01-22 may be asked from 08:00 that day, and no run of a test here is later.
const LATER: &str = "2025-01-28T12:00:00Z";
/// Every session that may be asked from [`NEXT_RUN`] to the end of 2025-01-27.
const FOUR: [&str; 4] = ["2025-01-15", "2025-01-16", "2025-01-17", "2025-01-21"];

/// The run of [`RUN`]: 2025-01-15 held, 2025-01-16 answered under the floor, 2025-01-17 lost
/// in transport, which stops the run.
fn first_run(store: &Path) -> TestResult {
    let stub = Stub::serving(&["2025-01-15"]).answering(&session_url("2025-01-16"), under_floor());
    run(store, &stub, RUN)??;
    Ok(())
}

/// The run of [`NEXT_RUN`] holds every session it may ask.
fn second_run(store: &Path) -> TestResult {
    run(store, &Stub::serving(&FOUR), NEXT_RUN)??;
    Ok(())
}

/// "Asked and failed" and "never asked" stay apart, a session asked twice names its last
/// attempt, the list is in a run's order and the exit follows it alone. Mutations 2026-12-28, each
/// red here: exit 0 whatever is missing; the missing list newest first; `last_attempt` the
/// session's first attempt; `rows` read from `status`; a payload counted once for each attempt
/// that shares it. Of the order: architecture.md section 13.8, "Step 3a-3b as built".
#[test]
fn a_missing_session_answers_1_named_with_its_last_attempt_or_none_and_none_missing_answers_0(
) -> TestResult {
    let temp = TempDir::new()?;
    first_run(temp.path())?;
    let asked_once = checked(temp.path(), BETWEEN)??.value["missing"][0].clone();
    let failing = Stub::serving(&FOUR).replacing(
        &session_url("2025-01-16"),
        Reply::Status(503, b"synthetic".to_vec()),
    );
    drop(run(temp.path(), &failing, NEXT_RUN)?);
    let no = checked(temp.path(), LATER)??;
    run(temp.path(), &Stub::serving(&FOUR), "2025-01-26T10:10:00Z")??;
    let yes = checked(temp.path(), "2025-01-26T12:00:00Z")??;
    let never = |session: &str| json!({"session": session, "attempts": 0, "last_attempt": null, "in_flight": false});
    assert_eq!(
        (
            asked_once,
            no.exit,
            no.value["sessions"].clone(),
            no.value["missing"].clone(),
            no.value["blobs"]["count"].clone(),
            yes.exit,
            yes.value["sessions"].clone(),
            yes.value["missing"].clone()
        ),
        (
            json!({
                "session": "2025-01-16",
                "attempts": 1,
                "last_attempt": {
                    "requested_at": "2025-01-24T10:10:10.000000Z",
                    "received_at": "2025-01-24T10:10:11.000000Z",
                    "status": 200,
                    "outcome": "failed",
                    "verdict": "transient_failure",
                    "closed_at": "2025-01-24T10:10:12.000000Z",
                    "truncated": false,
                    "rows": 4999,
                    "refusal": "under_floor",
                },
                "in_flight": false,
            }),
            1,
            json!({"may_be_asked": 5, "held": 2, "outside_history": 0, "missing": 3, "missing_from_an_earlier_run": 2}),
            json!([
                never("2025-01-22"),
                {
                    "session": "2025-01-17",
                    "attempts": 1,
                    "last_attempt": {
                        "requested_at": "2025-01-24T10:10:14.000000Z",
                        "received_at": "2025-01-24T10:10:15.000000Z",
                        "status": null,
                        "outcome": "failed",
                        "verdict": "transient_failure",
                        "closed_at": "2025-01-24T10:10:16.000000Z",
                        "truncated": null,
                        "rows": null,
                        "refusal": null,
                    },
                    "in_flight": false,
                },
                {
                    "session": "2025-01-16",
                    "attempts": 2,
                    "last_attempt": {
                        "requested_at": "2025-01-25T10:10:10.000000Z",
                        "received_at": "2025-01-25T10:10:11.000000Z",
                        "status": 503,
                        "outcome": "failed",
                        "verdict": "transient_failure",
                        "closed_at": "2025-01-25T10:10:12.000000Z",
                        "truncated": false,
                        "rows": null,
                        "refusal": null,
                    },
                    "in_flight": false,
                },
            ]),
            json!(4),
            0,
            json!({"may_be_asked": 4, "held": 4, "outside_history": 0, "missing": 0, "missing_from_an_earlier_run": 0}),
            json!([])
        )
    );
    Ok(())
}

/// The same `--at` gives the same report after a later run held what was missing. Mutations
/// 2026-12-28, each red here: the `opened_at` bound dropped from the session read; the
/// `started_at` bound dropped from the run read; a session read held by any of its attempts
/// once it has a row; a session read held from the opening of the attempt that holds it.
#[test]
fn ledger_check_answers_as_of_at_and_a_later_run_changes_nothing() -> TestResult {
    let temp = TempDir::new()?;
    first_run(temp.path())?;
    let before = checked(temp.path(), BETWEEN)??;
    second_run(temp.path())?;
    let after = checked(temp.path(), BETWEEN)??;
    let opening = checked(temp.path(), "2025-01-24T10:10:06Z")??;
    assert_eq!(
        (
            after.exit,
            after.value,
            opening.value["sessions"].clone(),
            opening.value["missing"][0].clone()
        ),
        (
            1,
            before.value,
            json!({"may_be_asked": 3, "held": 0, "outside_history": 0, "missing": 3, "missing_from_an_earlier_run": 0}),
            json!({"session": "2025-01-15", "attempts": 0, "last_attempt": null, "in_flight": true})
        )
    );
    Ok(())
}

/// `outside_history` as of an instant: a refused session is missing, named by its 403 and listed
/// after those never asked, until the attempt that decided it closed; then it is counted apart,
/// inside the span the report names. Mutations: section 13.8, "Step 3a-3 as built".
#[test]
fn a_refused_session_is_outside_history_from_the_close_that_decided_it_and_is_counted_apart(
) -> TestResult {
    let temp = TempDir::new()?;
    let stub = refusing(&SEVEN, &["2025-01-15", "2025-01-16"]);
    run(temp.path(), &stub, LATER_RUN)??;
    let closed_at = |target: &str| -> Result<String, Box<dyn std::error::Error>> {
        let closed = rows(
            temp.path(),
            &format!("SELECT closed_at FROM attempts WHERE target = '{target}'"),
        )?;
        Ok(closed.concat())
    };
    let mut seen = Vec::new();
    for at in [
        closed_at("2025-01-15")?,
        rows(
            temp.path(),
            "SELECT opened_at FROM attempts WHERE target = '2025-01-24'",
        )?
        .concat(),
        closed_at("2025-01-24")?,
        closed_at("2025-01-16")?,
        "2025-01-30T12:00:00Z".to_owned(),
    ] {
        let read = checked(temp.path(), &at)??;
        let last = read.value["missing"].as_array().and_then(|all| all.last());
        seen.push((
            read.exit,
            read.value["sessions"].clone(),
            json!([
                read.value["missing"][0]["session"],
                last.map(|last| &last["session"]),
                last.map(|last| &last["last_attempt"]["refusal"])
            ]),
            read.value["last_run"]["closed_outside"].clone(),
            read.value["outside_history_span"].clone(),
        ));
    }
    let counted = |held: u32, outside: u32, missing: u32| json!({"may_be_asked": 7, "held": held, "outside_history": outside, "missing": missing, "missing_from_an_earlier_run": 0});
    let span =
        |oldest: Option<&str>, newest: Option<&str>| json!({"oldest": oldest, "newest": newest});
    let both = span(Some("2025-01-15"), Some("2025-01-16"));
    assert_eq!(
        seen,
        vec![
            (
                1,
                counted(0, 0, 7),
                json!(["2025-01-16", "2025-01-15", "not_authorized"]),
                json!(null),
                span(None, None)
            ),
            (
                1,
                counted(0, 0, 7),
                json!(["2025-01-16", "2025-01-15", "not_authorized"]),
                json!(null),
                span(None, None)
            ),
            (
                1,
                counted(1, 1, 5),
                json!(["2025-01-16", "2025-01-23", null]),
                json!(null),
                span(Some("2025-01-15"), Some("2025-01-15"))
            ),
            (
                1,
                counted(1, 2, 4),
                json!(["2025-01-17", "2025-01-23", null]),
                json!(null),
                both.clone()
            ),
            (
                0,
                counted(5, 2, 0),
                json!([null, null, null]),
                json!(2),
                both
            ),
        ]
    );
    Ok(())
}

/// `missing_from_an_earlier_run` counts a missing session once a run before the last one started
/// by `--at` closed an attempt of it, however often: 0 before any run and while the asking run is
/// the last; from the next run's start until the close that holds it. A session only the last run
/// asked and one never asked count for nothing.
/// Mutations: architecture.md section 13.8, "Step 3b-4 as built".
#[test]
fn a_missing_session_counts_from_the_start_of_the_run_after_the_one_that_asked_it() -> TestResult {
    let temp = TempDir::new()?;
    first_run(temp.path())?;
    let second = Stub::serving(&FOUR)
        .replacing(&session_url("2025-01-16"), under_floor())
        .replacing(&session_url("2025-01-21"), under_floor());
    run(temp.path(), &second, NEXT_RUN)??;
    let closed = |target: &str| -> Result<String, Box<dyn std::error::Error>> {
        Ok(rows(
            temp.path(),
            &format!("SELECT max(closed_at) FROM attempts WHERE target = '{target}'"),
        )?
        .concat())
    };
    let mut seen = Vec::new();
    for at in [
        "2025-01-24T10:09:59Z",
        "2025-01-25T10:09:59.999999Z",
        NEXT_RUN,
        &closed("2025-01-21")?,
        &closed("2025-01-17")?,
        LATER,
    ] {
        let sessions = checked(temp.path(), at)??.value["sessions"].clone();
        seen.push(json!([
            sessions["missing"],
            sessions["missing_from_an_earlier_run"]
        ]));
    }
    let writer = Writer::open(temp.path(), &RunId::new("sessions-dead"))?;
    writer.start_run(LATER.parse()?, "a digest")?;
    writer.db().execute(
        "INSERT INTO attempts (attempt_id, run_id, kind, target, url, opened_at)
         VALUES ('dead', 'sessions-dead', 'grouped_daily', '2025-01-22', 'u',
                 '2025-01-28T12:00:05.000000Z')",
        [],
    )?;
    drop(writer);
    drop(run(
        temp.path(),
        &Stub::serving(&[]),
        "2025-01-28T14:00:00Z",
    )?);
    for at in ["2025-01-28T13:59:59Z", "2025-01-28T14:00:00Z"] {
        let sessions = checked(temp.path(), at)??.value["sessions"].clone();
        seen.push(json!([
            sessions["missing"],
            sessions["missing_from_an_earlier_run"]
        ]));
    }
    // A run stopped at robots.txt asks no session and is the last run all the same.
    let stopped = TempDir::new()?;
    first_run(stopped.path())?;
    drop(run(
        stopped.path(),
        &Stub::default(),
        "2025-01-24T14:00:00Z",
    )?);
    let report = checked(stopped.path(), "2025-01-24T15:00:00Z")??.value;
    seen.push(json!([
        report["last_run"]["stopped_by"],
        report["sessions"]["missing_from_an_earlier_run"]
    ]));
    assert_eq!(
        seen,
        vec![
            json!([3, 0]),
            json!([3, 0]),
            json!([3, 2]),
            json!([3, 2]),
            json!([2, 1]),
            json!([3, 1]),
            json!([3, 2]),
            json!([3, 3]),
            json!(["robots", 2]),
        ]
    );
    Ok(())
}

/// Mutations 2026-12-28, each red here: `exit` read from `planned`; `calendar_sha256` read
/// from another column; `bytes` summed from `stored_bytes`; the `closed_at` bound dropped from
/// the blob read; the blob read bound by `opened_at`; `exit`, `planned`, `held` or
/// `closed_outside` or `left_missing` of a run shown before its close; `at` null, or not the
/// stored form; `schema` another version.
#[test]
fn the_report_states_how_the_last_run_ended_and_what_the_answers_closed_by_at_hold() -> TestResult {
    let temp = TempDir::new()?;
    first_run(temp.path())?;
    let stored = rows(temp.path(), "SELECT sum(stored_bytes) FROM blobs")?.concat();
    let digest = canon::FileDigest::of(&std::fs::read(COMMITTED_CALENDAR)?);
    let read = checked(temp.path(), BETWEEN)??;
    let during = checked(temp.path(), "2025-01-24T10:10:08Z")??;
    let answering = checked(temp.path(), "2025-01-24T10:10:11Z")??;
    let cut = checked(temp.path(), "2025-01-24T13:00:00.1234567+01:00")??;
    let bodies = ROBOTS.len() + grouped_body(FLOOR, "", 1).len();
    assert_eq!(
        (
            read.value["last_run"].clone(),
            read.value["runs"].clone(),
            read.value["calendar"]["sha256"].clone(),
            read.value["blobs"].clone(),
            during.value["blobs"]["count"].clone(),
            during.value["blobs"]["bytes"].clone(),
            [
                "in_flight",
                "exit",
                "planned",
                "held",
                "closed_outside",
                "left_missing"
            ]
            .map(|member| during.value["last_run"][member].clone()),
            answering.value["blobs"]["count"].clone(),
            (cut.value["schema"].clone(), cut.value["at"].clone())
        ),
        (
            json!({
                "run_id": "sessions-20250124T101000.000000Z",
                "started_at": "2025-01-24T10:10:00.000000Z",
                "in_flight": false,
                "finished_at": "2025-01-24T10:10:17.000000Z",
                "exit": 8,
                "stopped_by": "transient",
                "calendar_sha256": digest.hex(),
                "planned": 3,
                "held": 1,
                "closed_outside": 0,
                "left_missing": 2,
            }),
            json!({"started": 1, "in_flight": 0, "interrupted": 0}),
            json!(digest.hex()),
            json!({
                "count": 3,
                "bytes": bodies + grouped_body(FLOOR - 1, "", 1).len(),
                "stored_bytes": stored.parse::<u64>()?,
            }),
            json!(2),
            json!(bodies),
            [
                json!(true),
                json!(null),
                json!(null),
                json!(null),
                json!(null),
                json!(null)
            ],
            json!(2),
            (
                json!("marketvault.ledger/1"),
                json!("2025-01-24T12:00:00.123456Z")
            )
        )
    );
    Ok(())
}

/// A writer's run and attempt read in flight from the instant each opened, while it holds the
/// lease and after it died, until the next run's sweep closes them; the earlier instant reads
/// the same after that sweep; an open attempt of another kind whose target is a day is no
/// session's. Mutations 2026-12-28, each red here: an attempt opened after `--at` read in
/// flight; an attempt closed after `--at` read closed; a run's close, or its `stopped_by` alone,
/// shown whenever it came; the kind not asked; no attempt, or no run, read in flight;
/// `interrupted` never counted; the reader taking the lease; the runs read newest first.
#[test]
fn what_a_writer_left_open_is_in_flight_until_a_sweep_closes_it_interrupted() -> TestResult {
    let temp = TempDir::new()?;
    let writer = Writer::open(temp.path(), &RunId::new("sessions-dead"))?;
    writer.start_run(RUN.parse()?, "a digest")?;
    writer.db().execute(
        "INSERT INTO attempts (attempt_id, run_id, kind, target, url, opened_at)
         VALUES ('dead', 'sessions-dead', 'grouped_daily', '2025-01-15', 'u',
                 '2025-01-24T10:10:05.000000Z'),
                ('other', 'sessions-dead', 'robots', '2025-01-16', 'u',
                 '2025-01-24T10:10:01.000000Z')",
        [],
    )?;
    let first = |read: &Checked| read.value["missing"][0].clone();
    let unopened = checked(temp.path(), "2025-01-24T10:10:04Z")??;
    let open = checked(temp.path(), "2025-01-24T10:10:05Z")??;
    drop(writer);
    let sweeping = Stub::serving(&[]);
    drop(run(temp.path(), &sweeping, NEXT_RUN)?);
    let open_again = checked(temp.path(), "2025-01-24T10:10:05Z")??;
    let swept = checked(temp.path(), NEXT_RUN)??;
    assert_eq!(
        (
            first(&unopened),
            first(&open),
            open.value["missing"][1]["in_flight"].clone(),
            open.value["runs"].clone(),
            open.value["last_run"].clone(),
            open_again.value == open.value,
            swept.value["missing"][3].clone(),
            swept.value["runs"].clone(),
            swept.value["last_run"]["run_id"].clone(),
            sweeping.asked().last().cloned()
        ),
        (
            json!({"session": "2025-01-15", "attempts": 0, "last_attempt": null, "in_flight": false}),
            json!({"session": "2025-01-15", "attempts": 0, "last_attempt": null, "in_flight": true}),
            json!(false),
            json!({"started": 1, "in_flight": 1, "interrupted": 0}),
            json!({
                "run_id": "sessions-dead",
                "started_at": "2025-01-24T10:10:00.000000Z",
                "in_flight": true,
                "finished_at": null,
                "exit": null,
                "stopped_by": null,
                "calendar_sha256": "a digest",
                "planned": null,
                "held": null,
                "closed_outside": null,
                "left_missing": null,
            }),
            true,
            json!({
                "session": "2025-01-15",
                "attempts": 1,
                "last_attempt": {
                    "requested_at": null,
                    "received_at": null,
                    "status": null,
                    "outcome": "interrupted",
                    "verdict": null,
                    "closed_at": "2025-01-25T10:10:00.000000Z",
                    "truncated": null,
                    "rows": null,
                    "refusal": null,
                },
                "in_flight": false,
            }),
            json!({"started": 2, "in_flight": 1, "interrupted": 1}),
            json!("sessions-20250125T101000.000000Z"),
            Some(session_url("2025-01-16"))
        )
    );
    Ok(())
}

/// A reader makes no store, reads no other version, opens the log read-only and never reads a
/// day past the calendar, or a stored session that is no day, as "no session". Mutations
/// 2026-12-28, each red here: the log's absence not asked; the version not asked; the plan's
/// error read as no session; the store's directory asked for, not its log; a version under
/// this one read; the connection opened with a writer's flags; a held session that is no day
/// skipped by the reader; `store::day_of` reading any text as a day; `Path::exists` asking for
/// the log; a store path that is a file read as any other error; the log's path left out of
/// the error's text.
#[test]
fn no_store_another_version_and_an_instant_past_the_calendar_are_refused_and_nothing_is_made(
) -> TestResult {
    let temp = TempDir::new()?;
    let (absent, another) = (temp.path().join("absent"), temp.path().join("another"));
    let (older, no_day) = (temp.path().join("older"), temp.path().join("no-day"));
    let made = RunId::new("sessions-made");
    let writer = Writer::open(&another, &made)?;
    let at_version = |version: i64| format!("PRAGMA user_version = {version}");
    writer
        .db()
        .execute_batch(&at_version(store::SCHEMA_VERSION + 1))?;
    drop(writer);
    let writer = Writer::open(&older, &made)?;
    writer
        .db()
        .execute_batch(&at_version(store::SCHEMA_VERSION - 1))?;
    drop(writer);
    let writer = Writer::open(&no_day, &made)?;
    writer.start_run(RUN.parse()?, "a digest")?;
    writer.db().execute_batch(
        "INSERT INTO attempts (attempt_id, run_id, kind, target, url, opened_at, closed_at)
         VALUES ('a', 'sessions-made', 'grouped_daily', '2025-02-30', 'u',
                 '2025-01-24T10:10:01.000000Z', '2025-01-24T10:10:02.000000Z');
         INSERT INTO sessions (session, state, answer_seq, decided_seq)
         SELECT target, 'held', seq, seq FROM attempts",
    )?;
    drop(writer);
    let (looped, file) = (temp.path().join("looped"), temp.path().join("file"));
    std::fs::create_dir(&looped)?;
    std::os::unix::fs::symlink(store::LOG, looped.join(store::LOG))?;
    std::fs::write(&file, b"")?;
    let named = checked(&looped, BETWEEN)?
        .err()
        .map(|why| why.to_string().contains(store::LOG));
    let code = |store: &Path, at: &str| -> Result<_, Box<dyn std::error::Error>> {
        Ok(checked(store, at)?
            .err()
            .map(|why| (why.code().name(), why.code().exit())))
    };
    assert_eq!(
        (
            code(&absent, BETWEEN)?,
            absent.exists(),
            code(&another, BETWEEN)?,
            code(&another, "2028-01-02T00:00:00Z")?,
            code(temp.path(), BETWEEN)?,
            code(&older, BETWEEN)?,
            store::open_read(&no_day)?.is_readonly("main")?,
            code(&no_day, BETWEEN)?,
            (code(&looped, BETWEEN)?, named),
            code(&file, BETWEEN)?
        ),
        (
            Some(("input_absent", 4)),
            false,
            Some(("input_schema_mismatch", 2)),
            Some(("calendar_uncovered", 2)),
            Some(("input_absent", 4)),
            Some(("input_schema_mismatch", 2)),
            true,
            Some(("input_unparseable", 2)),
            (Some(("io_failed", 2)), Some(true)),
            Some(("input_absent", 4))
        )
    );
    Ok(())
}
