//! `ledger check --at` over stores the collector wrote through a stub (architecture.md section
//! 12.2, "What complete means"): exit 1 is the answer no, and the answer is as of `--at`.

mod support;

use std::path::Path;

use chrono::{DateTime, Utc};
use filingvault::ledger::{check, Asked, Checked};
use support::*;
use tempfile::TempDir;

const NOW: &str = "2026-12-01T00:00:00Z";

fn checked(store: &Path, at: &str) -> Result<Checked, Box<dyn std::error::Error>> {
    let asked = Asked {
        at: at.parse()?,
        store: store.to_path_buf(),
        rules: rules(10),
        holidays: holidays()?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    Ok(check(&asked, NOW.parse::<DateTime<Utc>>()?)?)
}

const FIRST: [&str; 5] = LISTED;
const LATER: [&str; 8] = [
    "2026-11-05",
    "2026-11-06",
    "2026-11-09",
    "2026-11-10",
    "2026-11-11",
    "2026-11-12",
    "2026-11-13",
    "2026-11-16",
];

/// The store of three runs: 11-12 the backfill, 11-17 with 11-12 failing, 11-18 asking it again.
fn three_runs(store: &Path) -> Result<(), Box<dyn std::error::Error>> {
    run(store, &listing_of(&FIRST), RUN)??;
    let failing = listing_of(&LATER).replacing(&index_url("2026-11-12"), Reply::Transport);
    run(store, &failing, "2026-11-17T06:10:00Z")??;
    Ok(())
}

/// Mutation 2026-11-27, the forward window started from the newest collect run: red.
#[test]
fn ledger_check_exits_1_while_a_forward_day_is_unasked_and_0_when_none_is() -> TestResult {
    let temp = TempDir::new()?;
    three_runs(temp.path())?;
    let open = checked(temp.path(), "2026-11-17T12:00:00Z")?;
    let later = [&LATER[..], &["2026-11-17"]].concat();
    run(temp.path(), &listing_of(&later), "2026-11-18T06:10:00Z")??;
    let closed = checked(temp.path(), "2026-11-18T12:00:00Z")?;
    assert_eq!(
        (
            open.exit,
            open.report["forward_from"].clone(),
            open.report["forward_unasked"].clone(),
            closed.exit,
            closed.report["forward_unasked"].clone(),
        ),
        (
            1,
            serde_json::json!("2026-11-12"),
            serde_json::json!(1),
            0,
            serde_json::json!(0)
        )
    );
    Ok(())
}

/// "We looked and failed" is not "we did not look". Mutation 2026-11-27, `Failed` folded into
/// `Unasked`: red.
#[test]
fn a_day_whose_attempts_all_failed_is_failed_and_not_unasked() -> TestResult {
    let temp = TempDir::new()?;
    three_runs(temp.path())?;
    let read = checked(temp.path(), "2026-11-17T12:00:00Z")?;
    let state = |day: &str| {
        read.report["per_day"]
            .as_array()
            .and_then(|days| days.iter().find(|row| row["index_day"] == day))
            .map(|row| row["state"].clone())
    };
    assert_eq!(
        (
            state("2026-11-12"),
            state("2026-11-13"),
            read.report["days"].clone()
        ),
        (
            Some(serde_json::json!("failed")),
            Some(serde_json::json!("asked")),
            serde_json::json!({"asked": 7, "failed": 1, "narrower": 0, "truncated": 0, "unasked": 0})
        )
    );
    Ok(())
}

/// The same `--at` gives the same answer after a later run, and a run still going at `--at`
/// shows no close. Mutations 2026-11-27, each red here: the `closed_at <= at` bound dropped from
/// the index read, or from the listing read; the last run's close shown whenever it came.
#[test]
fn ledger_check_answers_as_of_at_and_a_later_attempt_changes_nothing() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let before = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    run(temp.path(), &listing_of(&LATER), "2026-11-17T06:10:00Z")??;
    let after = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    let during = checked(temp.path(), "2026-11-17T06:10:01Z")?.report["last_run"].clone();
    assert_eq!(
        (
            after.exit,
            after.report,
            during["started_at"].clone(),
            during["finished_at"].clone()
        ),
        (
            before.exit,
            before.report,
            serde_json::json!("2026-11-17T06:10:00.000000Z"),
            serde_json::Value::Null
        )
    );
    Ok(())
}

/// No collect run by `--at`: no forward window, and "we did not look" is never "nothing open".
/// Mutation 2026-11-27, exit 0 with no run: red.
#[test]
fn a_store_with_no_collect_run_by_at_has_no_forward_window_and_answers_no() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let before = checked(temp.path(), "2026-11-12T06:00:00Z")?;
    assert_eq!(
        (
            before.exit,
            before.report["forward_from"].clone(),
            before.report["last_run"].clone()
        ),
        (1, serde_json::Value::Null, serde_json::Value::Null)
    );
    Ok(())
}

/// An index body whose `Last Data Received` is not its own day is counted, not failed: 11-16's
/// url answering 11-13's body (review LBD-5; owner decision 5 of 2026-11-27, a count and not yet
/// a gate). Mutations 2026-11-27, each red here: the header not stored; the count not compared.
#[test]
fn an_index_body_of_another_day_is_counted_by_its_last_data_received() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let stale = listing_of(&LATER).replacing(
        &index_url("2026-11-16"),
        Reply::Status(OK, index_of("2026-11-13")),
    );
    run(temp.path(), &stale, "2026-11-17T06:10:00Z")??;
    let read = checked(temp.path(), "2026-11-17T12:00:00Z")?;
    assert_eq!(
        (
            read.exit,
            read.report["last_data_received_mismatch"].clone(),
            per_day(&read, "2026-11-16")["last_data_received"].clone(),
            per_day(&read, "2026-11-13")["last_data_received"].clone(),
        ),
        (
            0,
            serde_json::json!(1),
            serde_json::json!("2026-11-13"),
            serde_json::json!("2026-11-13"),
        )
    );
    Ok(())
}

/// A store whose only run received no listing answers no, even before a forward day is owed
/// (review LBD-6): robots.txt answered 503. Mutation 2026-11-27, `usable_listings` left out of
/// the exit: red here.
#[test]
fn a_store_holding_no_usable_listing_answers_no() -> TestResult {
    let temp = TempDir::new()?;
    let refused = Stub::default().answering(ROBOTS_URL, Reply::Status(503, Vec::new()));
    drop(run(temp.path(), &refused, RUN)?);
    let read = checked(temp.path(), "2026-11-15T12:00:00Z")?;
    assert_eq!(
        (read.exit, read.report["usable_listings"].clone()),
        (1, serde_json::json!(0))
    );
    Ok(())
}

/// Mutation 2026-11-27, the read-only open replaced by the writer's create: red.
#[test]
fn ledger_check_without_a_store_exits_4_and_creates_nothing() -> TestResult {
    let temp = TempDir::new()?;
    let refused = checked(temp.path(), "2026-11-17T12:00:00Z")
        .err()
        .map(|why| why.to_string());
    assert_eq!(
        (refused.is_some(), std::fs::read_dir(temp.path())?.count()),
        (true, 0)
    );
    let asked = Asked {
        at: "2026-11-17T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(10),
        holidays: holidays()?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    let code = check(&asked, NOW.parse()?).err().map(|why| why.code());
    assert_eq!(
        code.map(|code| (code.name(), code.exit())),
        Some(("input_absent", 4))
    );
    Ok(())
}

/// Section 12.3's "rows added after day D": a row first listed by a later attempt of its day,
/// counted from the day's first usable attempt. Mutations 2026-11-27, each red here: `first_seq`
/// not compared; counted from the first attempt of any verdict; `last_attempt` the oldest.
#[test]
fn a_row_listed_by_a_later_attempt_is_counted_listed_later() -> TestResult {
    let temp = TempDir::new()?;
    let failing = listing_of(&FIRST).replacing(&index_url("2026-11-10"), Reply::Transport);
    run(temp.path(), &failing, RUN)??;
    let added = "LATE FILER INC                                                10-K             \
                 7654321     20261111    edgar/data/7654321/0009999999-26-000001.txt\n";
    let relisted = listing_of(&FIRST).replacing(
        &index_url("2026-11-11"),
        Reply::Status(
            OK,
            [index_of("2026-11-11"), added.as_bytes().to_vec()].concat(),
        ),
    );
    run(temp.path(), &relisted, NEXT_RUN)??;
    let read = checked(temp.path(), "2026-11-14T00:00:00Z")?;
    let of = |text: &str| {
        read.report["per_day"]
            .as_array()
            .and_then(|days| days.iter().find(|row| row["index_day"] == text).cloned())
            .unwrap_or_default()
    };
    let (day, retried) = (of("2026-11-11"), of("2026-11-10"));
    assert_eq!(
        (
            day["listed_rows"].clone(),
            day["listed_later"].clone(),
            day["late"].clone(),
            retried["listed_later"].clone(),
            retried["last_attempt"]["verdict"].clone(),
        ),
        (
            serde_json::json!(11),
            serde_json::json!(1),
            serde_json::json!(0),
            serde_json::json!(0),
            serde_json::json!("usable"),
        )
    );
    Ok(())
}

/// Section 12.2's unlisted forward days, weekdays only, while the held days are still asked.
/// Mutations 2026-11-27, each red here: a failed listing erasing the held days;
/// `forward_unlisted` left out of the exit; a Saturday or a Sunday counted.
#[test]
fn forward_days_after_the_newest_listing_are_unlisted_and_answer_no() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let failing = listing_of(&FIRST).replacing(&listing_url(FIRST[0]), Reply::Transport);
    drop(run(temp.path(), &failing, "2026-11-17T06:10:00Z")?);
    let read = checked(temp.path(), "2026-11-21T12:00:00Z")?;
    assert_eq!(
        (
            asked_days(&failing),
            read.exit,
            read.report["forward_unasked"].clone(),
            read.report["forward_unlisted"].clone(),
        ),
        (
            vec![
                "2026-11-11".to_owned(),
                "2026-11-10".to_owned(),
                "2026-11-09".to_owned()
            ],
            1,
            serde_json::json!(0),
            serde_json::json!(4),
        )
    );
    Ok(())
}

fn per_day(read: &Checked, day: &str) -> serde_json::Value {
    read.report["per_day"]
        .as_array()
        .and_then(|days| days.iter().find(|row| row["index_day"] == day).cloned())
        .unwrap_or_default()
}

/// "We did not look" is never "we looked": a listed day no attempt names is `unasked`, and a day
/// on or after `--at`'s date is not counted. Mutations 2026-11-27, each red here: a day with no
/// attempt read asked; the listed days not cut at `--at`'s date.
#[test]
fn a_listed_day_no_attempt_names_is_unasked() -> TestResult {
    let temp = TempDir::new()?;
    let with_today = [&LISTED[..], &["2026-11-12"]].concat();
    let stub = listing_of(&with_today).past_deadline(&index_url("2026-11-11"));
    run(temp.path(), &stub, RUN)??;
    let read = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    assert_eq!(
        (
            per_day(&read, "2026-11-11")["state"].clone(),
            read.report["per_day"].as_array().map(Vec::len),
        ),
        (serde_json::json!("unasked"), Some(5))
    );
    Ok(())
}

/// A held listing whose blob is gone is an error, never a quarter of no day. Mutation
/// 2026-11-27, a missing blob skipped: red.
#[test]
fn a_held_listing_whose_blob_is_gone_is_an_error() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let blobs = vault_core::blobs::BlobStore::new(
        temp.path().join(filingvault::store::BLOBS),
        filingvault::store::WRITE_POLICY,
    );
    for hex in rows(
        temp.path(),
        "SELECT raw_blob FROM attempts WHERE kind = 'listing'",
    )? {
        if let Some(digest) = blobs.named(&hex) {
            std::fs::remove_file(blobs.compressed_path_of(&digest))?;
        }
    }
    let refused = checked(temp.path(), "2026-11-12T12:00:00Z")
        .err()
        .map(|why| why.to_string());
    assert!(refused.is_some_and(|why| why.contains("does not exist")));
    Ok(())
}

/// A row lives under its index day with its own filed day, and `late` and `Last-Modified` reach
/// the ledger. Mutations 2026-11-27, each red here: index and filed day swapped or made one;
/// `late` never counted; the headers not stored; `last_modified` not read.
#[test]
fn an_index_days_rows_keep_their_filed_day_and_its_last_modified() -> TestResult {
    let temp = TempDir::new()?;
    let modified = "Wed, 11 Nov 2026 22:00:00 GMT";
    let stub = listing_of(&FIRST).replacing(
        &index_url("2026-11-11"),
        Reply::Dated(OK, index_of("2026-11-10"), modified),
    );
    run(temp.path(), &stub, RUN)??;
    let read = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    let day = per_day(&read, "2026-11-11");
    assert_eq!(
        (
            rows(
                temp.path(),
                "SELECT DISTINCT index_day FROM listings WHERE filed_day = '2026-11-10' ORDER BY 1"
            )?,
            day["late"].clone(),
            day["last_modified"].clone(),
        ),
        (
            vec!["2026-11-10".to_owned(), "2026-11-11".to_owned()],
            serde_json::json!(10),
            serde_json::json!(modified),
        )
    );
    Ok(())
}

/// A forward day is owed once more than three days have passed after it, and a day asked under
/// a narrower form list is not asked. Mutations 2026-11-27, each red here: the grace `<` made
/// `<=`; the grace 0; a narrower day counted asked.
#[test]
fn a_forward_day_is_owed_after_three_days_and_a_narrower_one_is_unasked() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let mut narrow = support::ask(temp.path());
    narrow.rules.forms = vec!["10-K".to_owned()];
    let with_12 = [&FIRST[..], &["2026-11-12"]].concat();
    run_ask(&narrow, &listing_of(&with_12), NEXT_RUN)??;
    let answer = |at: &str| -> Result<(u8, serde_json::Value), Box<dyn std::error::Error>> {
        let read = checked(temp.path(), at)?;
        Ok((read.exit, read.report["forward_unasked"].clone()))
    };
    assert_eq!(
        (
            answer("2026-11-15T12:00:00Z")?,
            answer("2026-11-16T12:00:00Z")?
        ),
        ((0, serde_json::json!(0)), (1, serde_json::json!(1)))
    );
    Ok(())
}

/// Mutation 2026-11-27, an `--at` after now accepted: red.
#[test]
fn ledger_check_refuses_an_at_after_now() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let asked = Asked {
        at: "2026-12-02T00:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(10),
        holidays: holidays()?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    let code = check(&asked, NOW.parse()?)
        .err()
        .map(|why| why.code().name());
    assert_eq!(code, Some("invalid_argument"));
    Ok(())
}

/// A weekday of a quarter whose listing the store never held is unlisted too, but not a listed
/// holiday: 01-04 and 01-05, not 2027-01-01. Mutations 2026-11-27, each red here: a quarter with
/// no held listing read as covering its days; the holiday list not read.
#[test]
fn the_days_of_a_quarter_never_listed_are_unlisted() -> TestResult {
    let temp = TempDir::new()?;
    run(
        temp.path(),
        &listing_of(&["2026-12-29"]),
        "2026-12-30T06:10:00Z",
    )??;
    let q1_failing = listing_of(&["2026-12-29", "2026-12-30", "2026-12-31"])
        .answering(&listing_url("2027-01-04"), Reply::Transport);
    drop(run(temp.path(), &q1_failing, "2027-01-05T06:10:00Z")?);
    let asked = Asked {
        at: "2027-01-09T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(10),
        holidays: holidays()?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    let read = check(&asked, "2027-02-01T00:00:00Z".parse()?)?;
    assert_eq!(
        (read.exit, read.report["forward_unlisted"].clone()),
        (1, serde_json::json!(2))
    );
    Ok(())
}

/// robots.txt, one listing body for the quarter of `quarter_day`, and each of `days` answered.
fn stub_with(quarter_day: &str, body: Vec<u8>, days: &[&str]) -> Stub {
    let stub = Stub::default()
        .answering(ROBOTS_URL, Reply::Status(OK, ROBOTS.to_vec()))
        .answering(&listing_url(quarter_day), Reply::Status(OK, body));
    days.iter().fold(stub, |stub, text| {
        stub.answering(&index_url(text), Reply::Status(OK, index_of(text)))
    })
}

/// The store of [`three_runs`] up to 11-17: 11-13 failed and 11-16 listed by the 11-17 run.
fn failed_13(store: &Path) -> Result<(), Box<dyn std::error::Error>> {
    run(store, &listing_of(&FIRST), RUN)??;
    let failing = listing_of(&LATER).replacing(&index_url("2026-11-13"), Reply::Transport);
    drop(run(store, &failing, "2026-11-17T06:10:00Z")?);
    Ok(())
}

/// A later listing naming no day keeps every day an earlier one named: the ledger still counts
/// 11-13 failed and the planner asks it again (review LBD-1). Mutations 2026-11-27, each red
/// here: the ledger reading the newest listing only; the planner replacing the held days.
#[test]
fn an_empty_listing_keeps_the_days_an_earlier_listing_named() -> TestResult {
    let temp = TempDir::new()?;
    failed_13(temp.path())?;
    let empty = stub_with(FIRST[0], listing(&[]), &[]);
    drop(run(temp.path(), &empty, "2026-11-18T06:10:00Z")?);
    let read = checked(temp.path(), "2026-11-18T12:00:00Z")?;
    assert_eq!(
        (
            asked_days(&empty),
            read.exit,
            per_day(&read, "2026-11-13")["state"].clone()
        ),
        (
            vec![
                "2026-11-16".to_owned(),
                "2026-11-13".to_owned(),
                "2026-11-12".to_owned()
            ],
            1,
            serde_json::json!("failed")
        )
    );
    Ok(())
}

/// A newer listing that omits a day an older one named keeps that day (review LBD-2). Mutation
/// 2026-11-27, the ledger reading the newest listing only: red here.
#[test]
fn a_newer_listing_that_omits_a_day_keeps_it() -> TestResult {
    let temp = TempDir::new()?;
    failed_13(temp.path())?;
    let without = ["2026-11-12", "2026-11-16", "2026-11-17"];
    drop(run(
        temp.path(),
        &stub_with(FIRST[0], listing(&without), &without),
        "2026-11-18T06:10:00Z",
    )?);
    let read = checked(temp.path(), "2026-11-19T12:00:00Z")?;
    assert_eq!(
        (read.exit, read.report["forward_unasked"].clone()),
        (1, serde_json::json!(1))
    );
    Ok(())
}

/// A weekday after the newest day any held listing of its quarter names is unlisted, whenever
/// the listing came: 11-16 written after the 11-17T01:00Z run's listing, and the next listing
/// failing (review LBD-3). Mutation 2026-11-27, a listing received on day R read as naming every
/// day before R: red here.
#[test]
fn a_day_written_after_the_listing_was_read_is_unlisted() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let early = &LATER[..7];
    drop(run(
        temp.path(),
        &stub_with(FIRST[0], listing(early), early),
        "2026-11-17T01:00:00Z",
    )?);
    let failing = listing_of(&LATER).replacing(&listing_url(FIRST[0]), Reply::Transport);
    drop(run(temp.path(), &failing, "2026-11-18T06:10:00Z")?);
    let read = checked(temp.path(), "2026-11-20T12:00:00Z")?;
    assert_eq!(
        (read.exit, read.report["forward_unlisted"].clone()),
        (1, serde_json::json!(1))
    );
    Ok(())
}

/// A listing whose items name no `company.` index, held night after night, never covers a weekday
/// (review EF1). Mutation 2026-11-27, a quarter with an `empty` listing read as covering every
/// day before its receipt: red here.
#[test]
fn a_listing_naming_no_form_index_covers_no_day() -> TestResult {
    let temp = TempDir::new()?;
    let named = br#"{"directory": {"item": [{"name": "form.20261112.idx"}]}}"#;
    for at in [
        RUN,
        NEXT_RUN,
        "2026-11-16T06:10:00Z",
        "2026-11-19T06:10:00Z",
    ] {
        run(temp.path(), &stub_with(FIRST[0], named.to_vec(), &[]), at)??;
    }
    let read = checked(temp.path(), "2026-11-20T12:00:00Z")?;
    assert_eq!(
        (
            read.exit,
            read.report["forward_unlisted"].clone(),
            read.report["listing_days_without_form_index"].clone(),
        ),
        (1, serde_json::json!(3), serde_json::json!(1))
    );
    Ok(())
}

/// The incident of 2026-12-07 (section 12.2, `FilingvaultListingDayUnread`): a business day the
/// listing names only by `index.<day>.json` counts in the gauge, while `forward_unlisted` misses
/// it, a later day being listed (the gap of section 8 row FV12). Not counted: a Saturday, a
/// holiday (11-11), a day the reader's index names, a day on or after `--at`, a day no file
/// names (11-16). Mutations 2026-12-10, each red here: every named day counted; the weekend
/// check dropped; the holiday check dropped; the `--at` bound dropped.
#[test]
fn a_business_day_the_listing_names_without_a_company_index_counts_in_the_gauge() -> TestResult {
    let temp = TempDir::new()?;
    let pm = |on: &str| format!("11/{on}/2026 10:00:00 PM");
    let days = [
        "05", "06", "09", "10", "11", "12", "13", "14", "17", "18", "19", "20",
    ];
    let names: Vec<(String, String)> = days
        .iter()
        .map(|on| {
            let kind = match *on {
                "11" | "12" | "14" | "20" => "index.202611{on}.json",
                _ => "company.202611{on}.idx",
            };
            (kind.replace("{on}", on), pm(on))
        })
        .collect();
    let items: Vec<(&str, &str)> = names
        .iter()
        .map(|(name, written)| (name.as_str(), written.as_str()))
        .collect();
    let read_days = [
        "2026-11-05",
        "2026-11-06",
        "2026-11-09",
        "2026-11-10",
        "2026-11-13",
    ];
    run(
        temp.path(),
        &stub_with(FIRST[0], listing_items(&items), &read_days),
        "2026-11-14T06:10:00Z",
    )??;
    let later = [&read_days[..], &["2026-11-17", "2026-11-18", "2026-11-19"]].concat();
    run(
        temp.path(),
        &stub_with(FIRST[0], listing_items(&items), &later),
        "2026-11-20T06:10:00Z",
    )??;
    let read = checked(temp.path(), "2026-11-20T12:00:00Z")?;
    assert_eq!(
        (
            read.report["listing_days_without_form_index"].clone(),
            read.report["days_without_form_index"].clone(),
            read.report["forward_unlisted"].clone(),
        ),
        (
            serde_json::json!(1),
            serde_json::json!(["2026-11-12"]),
            serde_json::json!(0)
        )
    );
    Ok(())
}

/// Once a listing names the reader's index of the day, the gauge falls to 0: the alert resolves
/// at the read after the run that holds such a listing.
#[test]
fn a_day_whose_company_index_a_later_listing_names_leaves_the_gauge() -> TestResult {
    let temp = TempDir::new()?;
    let first = [
        ("company.20261110.idx", "11/10/2026 10:00:00 PM"),
        ("index.20261112.json", "11/12/2026 10:00:00 PM"),
    ];
    run(
        temp.path(),
        &stub_with(FIRST[0], listing_items(&first), &["2026-11-10"]),
        "2026-11-13T06:10:00Z",
    )??;
    let before = checked(temp.path(), "2026-11-13T12:00:00Z")?;
    let both = [
        first[0],
        first[1],
        ("company.20261112.idx", "11/12/2026 10:00:00 PM"),
    ];
    run(
        temp.path(),
        &stub_with(
            FIRST[0],
            listing_items(&both),
            &["2026-11-10", "2026-11-12"],
        ),
        "2026-11-14T06:10:00Z",
    )??;
    let after = checked(temp.path(), "2026-11-14T12:00:00Z")?;
    assert_eq!(
        [before, after].map(|read| read.report["listing_days_without_form_index"].clone()),
        [serde_json::json!(1), serde_json::json!(0)]
    );
    Ok(())
}

/// A closure by executive order that the listing names only by another file is not counted, as a
/// holiday is not; under the committed list, which does not hold it, the same day counts.
/// Mutation 2026-12-10, the gauge's closure check dropped: red here, 0 red of 335 before it.
#[test]
fn a_closure_the_listing_names_without_a_company_index_is_not_counted() -> TestResult {
    let temp = TempDir::new()?;
    let named = [
        ("company.20261110.idx", "11/10/2026 10:00:00 PM"),
        ("index.20261112.json", "11/12/2026 10:00:00 PM"),
    ];
    run(
        temp.path(),
        &stub_with(FIRST[0], listing_items(&named), &["2026-11-10"]),
        "2026-11-13T06:10:00Z",
    )??;
    let committed =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/rules/holidays.json"))?;
    let mut list: serde_json::Value = serde_json::from_str(&committed)?;
    if let Some(closures) = list["closures"].as_array_mut() {
        closures.push(serde_json::json!({"day": "2026-11-12", "source": "a made-up order"}));
    }
    let path = temp.path().join("holidays.json");
    std::fs::write(&path, list.to_string())?;
    let gauge = |holidays| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let asked = Asked {
            at: "2026-11-13T12:00:00Z".parse()?,
            store: temp.path().to_path_buf(),
            rules: rules(10),
            holidays,
            limit: filingvault::cli::DEFAULT_LIMIT,
        };
        Ok(check(&asked, NOW.parse()?)?.report["listing_days_without_form_index"].clone())
    };
    assert_eq!(
        [
            gauge(filingvault::holidays::read(&path)?)?,
            gauge(holidays()?)?
        ],
        [serde_json::json!(0), serde_json::json!(1)]
    );
    Ok(())
}

/// SEC as it answers a run at `at`: each quarter's listing names every one of `days` before the
/// run's date, and each day's index answers.
fn sec_on(at: &str, days: &[String]) -> Stub {
    let run_day = day(&at[..10]);
    let mut by_quarter: std::collections::BTreeMap<String, Vec<&str>> = Default::default();
    for text in days {
        let named = by_quarter.entry(listing_url(text)).or_default();
        if day(text) < run_day {
            named.push(text);
        }
    }
    let robots = Stub::default().answering(ROBOTS_URL, Reply::Status(OK, ROBOTS.to_vec()));
    let stub = by_quarter.into_iter().fold(robots, |stub, (url, named)| {
        stub.answering(&url, Reply::Status(OK, listing(&named)))
    });
    days.iter().fold(stub, |stub, text| {
        stub.answering(&index_url(text), Reply::Status(OK, index_of(text)))
    })
}

/// A quarter ending on a federal holiday observed on a Friday, 2027-12-31 for 2028-01-01, in a
/// steady state where SEC writes every other weekday: nothing is unlisted (owner decision 1 of
/// 2026-11-27). Mutation 2026-11-27, the holiday list not read: red here, exit 1.
#[test]
fn a_quarter_ending_on_an_observed_holiday_leaves_no_day_unlisted() -> TestResult {
    let temp = TempDir::new()?;
    let written: Vec<String> = day("2027-12-13")
        .iter_days()
        .take_while(|on| *on <= day("2028-01-14"))
        .filter(|on| {
            !matches!(
                chrono::Datelike::weekday(on),
                chrono::Weekday::Sat | chrono::Weekday::Sun
            )
        })
        .map(|on| on.format("%Y-%m-%d").to_string())
        .filter(|text| !["2027-12-24", "2027-12-31"].contains(&text.as_str()))
        .collect();
    for night in day("2027-12-27")
        .iter_days()
        .take_while(|on| *on <= day("2028-01-12"))
    {
        let at = format!("{}T06:10:00Z", night.format("%Y-%m-%d"));
        run(temp.path(), &sec_on(&at, &written), &at)??;
    }
    let asked = Asked {
        at: "2028-01-12T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(10),
        holidays: holidays()?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    let read = check(&asked, "2029-01-01T00:00:00Z".parse()?)?;
    assert_eq!(
        (read.exit, read.report["forward_unlisted"].clone()),
        (0, serde_json::json!(0))
    );
    Ok(())
}

/// A weekday no listing names, before the newest day a held listing named, is not unlisted, and
/// a newer listing omitting that newest day does not move the bound back. Mutations 2026-11-27,
/// each red here: the bound dropped; the newest named day taken from the last body read.
#[test]
fn a_gap_before_the_newest_named_day_is_not_unlisted() -> TestResult {
    let temp = TempDir::new()?;
    let gapped = [
        "2026-11-05",
        "2026-11-06",
        "2026-11-09",
        "2026-11-10",
        "2026-11-11",
        "2026-11-12",
        "2026-11-16",
    ];
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    drop(run(
        temp.path(),
        &listing_of(&gapped),
        "2026-11-17T06:10:00Z",
    )?);
    drop(run(
        temp.path(),
        &listing_of(&gapped[..6]),
        "2026-11-18T06:10:00Z",
    )?);
    let read = checked(temp.path(), "2026-11-20T12:00:00Z")?;
    assert_eq!(read.report["forward_unlisted"], serde_json::json!(0));
    Ok(())
}

/// A store whose only listing is `empty` holds no usable listing and answers no. Mutation
/// 2026-11-27, every held listing counted usable: red here.
#[test]
fn a_store_holding_only_an_empty_listing_answers_no() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::default()
        .answering(ROBOTS_URL, Reply::Status(OK, ROBOTS.to_vec()))
        .answering(&listing_url(LISTED[0]), Reply::Status(OK, listing(&[])));
    drop(run(temp.path(), &stub, RUN)?);
    let read = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    assert_eq!(
        (read.exit, read.report["usable_listings"].clone()),
        (1, serde_json::json!(0))
    );
    Ok(())
}

/// `Last Data Received` is read from the day's newest usable answer: 11-12 answered stale, then
/// right, then failed. Mutations 2026-11-27, each red here: the oldest answer read; a failed
/// answer read; the last attempt shown.
#[test]
fn the_newest_usable_answer_names_the_days_last_data_received() -> TestResult {
    let temp = TempDir::new()?;
    let named: Vec<&str> = LISTED.iter().copied().chain(["2026-11-12"]).collect();
    run(temp.path(), &listing_of(&LISTED), RUN)??;
    let stale = listing_of(&named).replacing(
        &index_url("2026-11-12"),
        Reply::Status(OK, index_of("2026-11-11")),
    );
    run(temp.path(), &stale, NEXT_RUN)??;
    run(temp.path(), &listing_of(&named), "2026-11-14T06:10:00Z")??;
    let failing = listing_of(&named).replacing(&index_url("2026-11-12"), Reply::Transport);
    drop(run(temp.path(), &failing, "2026-11-16T06:10:00Z")?);
    let read = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    assert_eq!(
        (
            read.report["last_data_received_mismatch"].clone(),
            per_day(&read, "2026-11-12")["last_data_received"].clone()
        ),
        (serde_json::json!(0), serde_json::json!("2026-11-12"))
    );
    Ok(())
}

/// A holiday list whose years end before a forward day aborts `holidays_uncovered` even when
/// every forward weekday is listed (reviews 2026-11-27, F1 and N5: exit 0 before). Mutation
/// 2026-11-27, `holds` read as "no holiday" on an uncovered year: red here.
#[test]
fn a_holiday_list_not_covering_a_forward_day_aborts_the_check() -> TestResult {
    let temp = TempDir::new()?;
    three_runs(temp.path())?;
    let later = [&LATER[..], &["2026-11-17"]].concat();
    run(temp.path(), &listing_of(&later), "2026-11-18T06:10:00Z")??;
    let path = temp.path().join("holidays-2025.json");
    std::fs::write(
        &path,
        format!(
            r#"{{"schema": "{}", "first_year": 2025, "last_year": 2025, "days": [], "closures": []}}"#,
            filingvault::holidays::HOLIDAYS_SCHEMA
        ),
    )?;
    let asked = Asked {
        at: "2026-11-18T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(10),
        holidays: filingvault::holidays::read(&path)?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    let code = check(&asked, NOW.parse()?)
        .err()
        .map(|why| why.code().name());
    assert_eq!(code, Some("holidays_uncovered"));
    Ok(())
}

/// The list is read for an owed weekend day too: at 2028-01-05 the only owed day of 2028 is
/// Saturday 01-01, and a list ending in 2027 aborts. Mutation 2026-11-27, `holds` skipped on a
/// weekend: green before this test (review M5), red here.
#[test]
fn a_holiday_list_not_covering_an_owed_weekend_day_aborts_the_check() -> TestResult {
    let temp = TempDir::new()?;
    let written: Vec<String> = ["2027-12-20", "2027-12-21", "2027-12-22", "2027-12-23"]
        .map(str::to_owned)
        .to_vec();
    let at = "2027-12-28T06:10:00Z";
    run(temp.path(), &sec_on(at, &written), at)??;
    let path = temp.path().join("holidays-2027.json");
    std::fs::write(
        &path,
        format!(
            r#"{{"schema": "{}", "first_year": 2027, "last_year": 2027, "days": ["2027-12-24", "2027-12-31"], "closures": []}}"#,
            filingvault::holidays::HOLIDAYS_SCHEMA
        ),
    )?;
    let asked = Asked {
        at: "2028-01-05T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(10),
        holidays: filingvault::holidays::read(&path)?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    let code = check(&asked, "2029-01-01T00:00:00Z".parse()?)
        .err()
        .map(|why| why.code().name());
    assert_eq!(code, Some("holidays_uncovered"));
    Ok(())
}

/// A forward day SEC rewrote after we read it, whose re-ask fails, answers no (review
/// 2026-11-27, N3: it read `asked`, exit 0). Mutation 2026-11-27, `forward_rewritten` left out
/// of the exit: red here.
#[test]
fn a_forward_day_rewritten_and_not_read_again_answers_no() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let named: Vec<&str> = FIRST.iter().copied().chain(["2026-11-12"]).collect();
    let dated = listing_of(&named).replacing(
        &index_url("2026-11-12"),
        Reply::Dated(OK, index_of("2026-11-12"), "Fri, 13 Nov 2026 03:00:00 GMT"),
    );
    run(temp.path(), &dated, NEXT_RUN)??;
    let later = [&LATER[..], &["2026-11-17", "2026-11-18"]].concat();
    let written: Vec<(&str, String)> = later
        .iter()
        .map(|text| match *text {
            "2026-11-12" => (*text, "11/18/2026 09:00:00 PM".to_owned()),
            _ => (
                *text,
                format!("{}/{}/2026 10:00:00 PM", &text[5..7], &text[8..]),
            ),
        })
        .collect();
    let failing = listing_of(&later)
        .replacing(
            &listing_url(LISTED[0]),
            Reply::Status(OK, listing_written(&written)),
        )
        .replacing(&index_url("2026-11-12"), Reply::Transport);
    drop(run(temp.path(), &failing, "2026-11-19T06:10:00Z")?);
    let read = checked(temp.path(), "2026-11-19T12:00:00Z")?;
    assert_eq!(
        (
            read.exit,
            read.report["forward_rewritten"].clone(),
            read.report["forward_unasked"].clone(),
            per_day(&read, "2026-11-12")["rewritten"].clone(),
        ),
        (
            1,
            serde_json::json!(1),
            serde_json::json!(0),
            serde_json::json!(true)
        )
    );
    Ok(())
}

/// `ledger check` reads the last run's budget and the open filings it closed with, the count
/// only once the run closed by `--at`. Mutations 2026-11-28, each red here: `planned` not
/// written by `finish_run`; the count shown before the close.
#[test]
fn the_last_run_reports_its_budget_and_the_filings_it_left_planned() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST).documents_failing(), RUN)??;
    let read = |at: &str| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let last = checked(temp.path(), at)?.report["last_run"].clone();
        Ok(serde_json::json!([last["budget"], last["planned"]]))
    };
    assert_eq!(
        (read("2026-11-12T06:10:01Z")?, read("2026-11-16T12:00:00Z")?),
        (
            serde_json::json!([FILING_BUDGET, null]),
            serde_json::json!([FILING_BUDGET, 10])
        )
    );
    Ok(())
}

const FASTLY: &str = "0001517413-26-000357";

fn checked_limit(
    store: &Path,
    at: &str,
    limit: usize,
) -> Result<Checked, Box<dyn std::error::Error>> {
    let asked = Asked {
        at: at.parse()?,
        store: store.to_path_buf(),
        rules: rules(10),
        holidays: holidays()?,
        limit,
    };
    Ok(check(&asked, NOW.parse::<DateTime<Utc>>()?)?)
}

/// Open filings as of `--at`, oldest index day first, then accession, each with its manifest's
/// rows once a usable one closed by `--at`; a filing whose manifest closed `permanent_failure` by
/// `--at` is not open; `--limit` cuts the list and not the count. Mutations 2026-11-28, each red
/// here: a `permanent_failure` manifest read open; the `--at` bound dropped from that check; the
/// list ordered newest first; `--limit` applied to the count.
#[test]
fn open_filings_are_listed_oldest_first_with_their_filers_and_a_closed_manifest_is_not_open(
) -> TestResult {
    let temp = TempDir::new()?;
    let url = manifest_url("1517413", FASTLY);
    run(
        temp.path(),
        &listing_of(&FIRST)
            .documents_failing()
            .replacing(&url, Reply::Transport),
        RUN,
    )??;
    run(
        temp.path(),
        &listing_of(&FIRST)
            .documents_failing()
            .replacing(&url, Reply::Status(404, b"Not Found".to_vec())),
        NEXT_RUN,
    )??;
    let open = |at: &str, limit: usize| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        Ok(checked_limit(temp.path(), at, limit)?.report["open_filings"].clone())
    };
    let between = open("2026-11-12T12:00:00Z", 50)?;
    let after = open("2026-11-16T12:00:00Z", 2)?;
    let fastly = between["filings"]
        .as_array()
        .and_then(|filings| filings.iter().find(|filing| filing["accession"] == FASTLY))
        .cloned()
        .unwrap_or_default();
    let first = &after["filings"][0];
    let filers = &first["manifest"]["filers"];
    assert_eq!(
        (
            (between["count"].clone(), fastly["manifest"].clone()),
            (
                after["count"].clone(),
                after["filings"].as_array().map(Vec::len)
            ),
            (
                first["index_day"].clone(),
                first["accession"].clone(),
                first["lowest_cik"].clone(),
                first["manifest"]["form"].clone(),
                first["manifest"]["provenance"].clone(),
                filers.as_array().map(Vec::len),
                first["manifest"]["documents"][0]["sequence"].clone(),
            ),
        ),
        (
            (serde_json::json!(10), serde_json::Value::Null),
            (serde_json::json!(9), Some(2)),
            (
                serde_json::json!("2026-11-05"),
                serde_json::json!("0000004127-26-000055"),
                serde_json::json!("4127"),
                serde_json::json!("10-K/A"),
                serde_json::json!("vendor_archive"),
                Some(1),
                serde_json::json!(1),
            ),
        )
    );
    let distinct = TempDir::new()?;
    run(
        distinct.path(),
        &distinct_filings().documents_failing(),
        RUN,
    )??;
    let days: Vec<serde_json::Value> = checked(distinct.path(), "2026-11-16T12:00:00Z")?.report
        ["open_filings"]["filings"]
        .as_array()
        .map(|filings| filings.iter().map(|f| f["index_day"].clone()).collect())
        .unwrap_or_default();
    let oldest_first = |at: usize| days.get(at).cloned().unwrap_or_default();
    assert_eq!(
        (days.len(), oldest_first(0), oldest_first(49)),
        (
            50,
            serde_json::json!("2026-11-05"),
            serde_json::json!("2026-11-11")
        )
    );
    Ok(())
}

/// The last run's manifest counts and the versions its manifests were read under, as of `--at`
/// (owner decision 2026-11-28, step 11's plan Q4). Mutations 2026-11-28, each red here: `closed`
/// counting every run's failures; `rules_versions` read over every run.
#[test]
fn the_last_run_reports_its_closed_and_left_open_and_its_versions() -> TestResult {
    let temp = TempDir::new()?;
    let url = manifest_url("1517413", FASTLY);
    run(
        temp.path(),
        &listing_of(&FIRST).replacing(&url, Reply::Status(404, b"Not Found".to_vec())),
        RUN,
    )??;
    run(temp.path(), &listing_of(&FIRST), NEXT_RUN)??;
    let last = |at: &str| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let last = checked(temp.path(), at)?.report["last_run"].clone();
        Ok(serde_json::json!([
            last["closed"],
            last["left_open"],
            last["rules_versions"],
            last["manifest_versions"]
        ]))
    };
    let version = filing_contract::manifest_version()
        .map(|version| version.hex().to_owned())
        .unwrap_or_default();
    assert_eq!(
        (last("2026-11-12T12:00:00Z")?, last("2026-11-16T12:00:00Z")?),
        (
            serde_json::json!([10, 0, [support::rules(10).version], [version]]),
            serde_json::json!([0, 0, [], []])
        )
    );
    Ok(())
}

fn open_entry(open: &serde_json::Value, accession: &str) -> serde_json::Value {
    open["open_filings"]["filings"]
        .as_array()
        .and_then(|filings| {
            filings
                .iter()
                .find(|filing| filing["accession"] == accession)
        })
        .cloned()
        .unwrap_or_default()
}

/// `--at` between two runs: the 10 filings a second run listed first are not open yet, and the
/// manifest the second run read is not shown. Mutations 2026-11-28, each red here: the listing's
/// `--at` bound dropped from `OPEN_FILINGS` (count 20); the manifest's dropped from `filed_at`.
#[test]
fn as_of_between_two_runs_the_second_runs_listings_and_manifests_are_not_shown() -> TestResult {
    let temp = TempDir::new()?;
    let url = manifest_url("1517413", FASTLY);
    run(
        temp.path(),
        &listing_of(&["2026-11-10"])
            .documents_failing()
            .replacing(&url, Reply::Transport),
        RUN,
    )??;
    run(
        temp.path(),
        &listing_of(&["2026-11-10", "2026-11-11"])
            .documents_failing()
            .replacing(
                &index_url("2026-11-11"),
                Reply::Status(OK, distinct_index("2026-11-11")),
            ),
        NEXT_RUN,
    )??;
    let between = checked(temp.path(), "2026-11-12T12:00:00Z")?.report;
    assert_eq!(
        (
            between["open_filings"]["count"].clone(),
            open_entry(&between, FASTLY)["manifest"].clone()
        ),
        (serde_json::json!(10), serde_json::Value::Null)
    );
    Ok(())
}

/// Inside a run, `last_run.manifest_versions` names no manifest that closed after `--at`.
/// Mutation 2026-11-28, its `--at` bound dropped: red here.
#[test]
fn the_last_runs_manifest_versions_count_only_manifests_closed_by_at() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let inside = checked(temp.path(), "2026-11-12T06:10:05Z")?.report;
    assert_eq!(
        inside["last_run"]["manifest_versions"],
        serde_json::json!([])
    );
    Ok(())
}

/// The lowest CIK is read over every day that listed the filing, not over its earliest day's
/// rows. Mutation 2026-11-28, the earliest day's CIK kept: red here.
#[test]
fn an_open_filings_lowest_cik_counts_every_day_that_listed_it() -> TestResult {
    let temp = TempDir::new()?;
    let mut index = String::from_utf8_lossy(&index_of("2026-11-10")).into_owned();
    index.push_str(&format!(
        "FASTLY CO-FILER                                               10-K/A           883107      20261110    edgar/data/883107/{FASTLY}.txt\n"
    ));
    let stub = listing_of(&["2026-11-09", "2026-11-10"])
        .documents_failing()
        .replacing(
            &index_url("2026-11-10"),
            Reply::Status(OK, index.into_bytes()),
        );
    run(temp.path(), &stub, RUN)??;
    let entry = open_entry(
        &checked(temp.path(), "2026-11-16T12:00:00Z")?.report,
        FASTLY,
    );
    assert_eq!(
        (entry["index_day"].clone(), entry["lowest_cik"].clone()),
        (serde_json::json!("2026-11-09"), serde_json::json!("883107"))
    );
    Ok(())
}

/// Each open filing states its last manifest attempt closed by `--at`, or `null` when none was:
/// a filing the budget left unasked and one whose manifest failed in transit read apart.
#[test]
fn each_open_filing_states_its_last_manifest_attempt_or_none() -> TestResult {
    let budget = TempDir::new()?;
    let mut asked = support::ask(budget.path());
    asked.rules.filing_budget = 31;
    run_ask(&asked, &distinct_filings(), RUN)??;
    let unasked = rows(
        budget.path(),
        "SELECT l.accession FROM listings l WHERE NOT EXISTS (SELECT 1 FROM attempts a
          WHERE a.kind = 'manifest' AND a.target = l.accession) ORDER BY 1 LIMIT 1",
    )?;
    let transit = TempDir::new()?;
    run(
        transit.path(),
        &listing_of(&["2026-11-10"])
            .documents_failing()
            .replacing(&manifest_url("1517413", FASTLY), Reply::Transport),
        RUN,
    )??;
    let at = "2026-11-16T12:00:00Z";
    let state = |entry: serde_json::Value| {
        let attempt = &entry["manifest_attempt"];
        (attempt["outcome"].clone(), attempt["verdict"].clone())
    };
    let none = state(open_entry(
        &checked(budget.path(), at)?.report,
        unasked.first().map_or("", String::as_str),
    ));
    let failed = state(open_entry(&checked(transit.path(), at)?.report, FASTLY));
    let read = state(open_entry(
        &checked(transit.path(), at)?.report,
        "0000004127-26-000055",
    ));
    assert_eq!(
        (unasked.len(), none, failed, read),
        (
            1,
            (serde_json::Value::Null, serde_json::Value::Null),
            (
                serde_json::json!("failed"),
                serde_json::json!("transient_failure")
            ),
            (serde_json::json!("ok"), serde_json::json!("usable")),
        )
    );
    Ok(())
}

fn fastly_document() -> String {
    document_url("1517413", FASTLY)
}

/// `per_day`'s `complete` and `open_filings` of `day`, and the report's day counts.
fn day_close(read: &Checked, day: &str) -> serde_json::Value {
    let row = per_day(read, day);
    serde_json::json!([
        row["complete"],
        row["open_filings"],
        read.report["complete_days"],
        read.report["open_days"]
    ])
}

/// A filing whose usable manifest is held and whose primary document is not is open, and so is
/// its day (row FV3; with the primary document alone this is the two-file case of §12.7, whose
/// second file arrives in step 14). Mutation 2026-11-28, `closed_seq` set in the manifest's
/// commit: red here.
#[test]
fn a_filing_whose_primary_document_is_not_held_is_open() -> TestResult {
    let temp = TempDir::new()?;
    run(
        temp.path(),
        &listing_of(&["2026-11-10"]).replacing(&fastly_document(), Reply::Transport),
        RUN,
    )??;
    let read = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    assert_eq!(
        (
            day_close(&read, "2026-11-10"),
            read.report["open_filings"]["count"].clone(),
            open_entry(&read.report, FASTLY)["manifest"]["form"].clone(),
        ),
        (
            serde_json::json!([false, 1, 0, 1]),
            serde_json::json!(1),
            serde_json::json!("10-K/A")
        )
    );
    Ok(())
}

/// Row FV3's two-file clause: a filing whose primary document is held and whose EX-21 answered
/// 503 is open, and so is its day; once the EX-21 is held the day is complete. Mutation
/// 2026-11-30, `close_document`'s `NOT EXISTS` over the filing's open rows dropped: red here.
#[test]
fn a_two_file_filing_with_one_file_missing_is_open() -> TestResult {
    let temp = TempDir::new()?;
    let first = with_bitmine(listing_of(&["2026-11-10"]), str::to_owned).replacing(
        &bitmine_url(BITMINE_EX21),
        Reply::Status(503, b"Service Unavailable".to_vec()),
    );
    run(temp.path(), &first, RUN)??;
    let open = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    run(
        temp.path(),
        &with_bitmine(listing_of(&["2026-11-10"]), str::to_owned),
        NEXT_RUN,
    )??;
    let closed = checked(temp.path(), "2026-11-13T12:00:00Z")?;
    assert_eq!(
        (
            day_close(&open, "2026-11-10"),
            open_entry(&open.report, BITMINE)["accession"].clone(),
            day_close(&closed, "2026-11-10"),
        ),
        (
            serde_json::json!([false, 1, 0, 1]),
            serde_json::json!(BITMINE),
            serde_json::json!([true, 0, 1, 0]),
        )
    );
    Ok(())
}

/// A manifest's permanent failure closes its filing, and the day of closed filings is complete.
/// Mutation 2026-11-28, the manifest's permanent failure dropped from the closed rule: red here.
#[test]
fn a_manifest_404_closes_its_filing_and_its_day() -> TestResult {
    let temp = TempDir::new()?;
    run(
        temp.path(),
        &listing_of(&["2026-11-10"]).replacing(
            &manifest_url("1517413", FASTLY),
            Reply::Status(404, b"Not Found".to_vec()),
        ),
        RUN,
    )??;
    let read = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    assert_eq!(
        (
            day_close(&read, "2026-11-10"),
            read.report["open_filings"]["count"].clone(),
            read.report["complete_from"].clone(),
        ),
        (
            serde_json::json!([true, 0, 1, 0]),
            serde_json::json!(0),
            serde_json::json!("2026-11-10")
        )
    );
    Ok(())
}

/// A document's permanent failure closes its filing and its day: "complete" is "nothing left to
/// ask" (§12.2). Mutation 2026-11-28, `closed_seq` set on `usable` only: red here.
#[test]
fn a_document_404_closes_its_filing_and_its_day() -> TestResult {
    let temp = TempDir::new()?;
    run(
        temp.path(),
        &listing_of(&["2026-11-10"]).replacing(
            &fastly_document(),
            Reply::Status(404, b"Not Found".to_vec()),
        ),
        RUN,
    )??;
    let read = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    assert_eq!(
        (
            day_close(&read, "2026-11-10"),
            read.report["open_filings"]["count"].clone()
        ),
        (serde_json::json!([true, 0, 1, 0]), serde_json::json!(0))
    );
    Ok(())
}

/// Exit 1 while an owed forward day is asked and holds an open filing; 0 once it closed.
/// Mutations 2026-11-28, each red here: the day counted complete on its index attempt alone;
/// `forward_open` left out of the exit.
#[test]
fn ledger_check_exits_1_while_a_forward_day_is_open_and_0_when_none_is() -> TestResult {
    let temp = TempDir::new()?;
    let failing = |days: &[&str]| listing_of(days).replacing(&fastly_document(), Reply::Transport);
    run(temp.path(), &failing(&FIRST), RUN)??;
    run(temp.path(), &failing(&LATER), "2026-11-17T06:10:00Z")??;
    let open = checked(temp.path(), "2026-11-17T12:00:00Z")?;
    let later = [&LATER[..], &["2026-11-17"]].concat();
    run(temp.path(), &listing_of(&later), "2026-11-18T06:10:00Z")??;
    let closed = checked(temp.path(), "2026-11-18T12:00:00Z")?;
    let read = |checked: &Checked| {
        (
            checked.exit,
            checked.report["forward_unasked"].clone(),
            checked.report["forward_open"].clone(),
        )
    };
    assert_eq!(
        (read(&open), read(&closed)),
        (
            (1, serde_json::json!(0), serde_json::json!(2)),
            (0, serde_json::json!(0), serde_json::json!(0))
        )
    );
    Ok(())
}

/// A store of `LISTED`, each day its own 10 filings, one filing of `open_day` left open.
fn one_open_filing_on(store: &Path, open_day: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (cik, accession) = annual_filings().into_iter().next().unwrap_or_default();
    let accession = accession.replace("-26-", &format!("-{}-", &open_day[8..]));
    let stub = distinct_filings().replacing(&document_url(&cik, &accession), Reply::Transport);
    run(store, &stub, RUN)??;
    Ok(())
}

/// `complete_from` is the first day of the unbroken run of complete days ending at the newest
/// listed day. Mutation 2026-11-28, open days skipped in the walk: red here.
#[test]
fn complete_from_stops_at_the_first_day_that_is_not_complete() -> TestResult {
    let temp = TempDir::new()?;
    one_open_filing_on(temp.path(), "2026-11-09")?;
    let read = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    assert_eq!(
        (
            read.report["complete_from"].clone(),
            read.report["complete_days"].clone(),
            read.report["open_days"].clone(),
        ),
        (
            serde_json::json!("2026-11-10"),
            serde_json::json!(4),
            serde_json::json!(1)
        )
    );
    Ok(())
}

/// `complete_from` is null when the newest listed day is not complete. Mutation 2026-11-28, the
/// walk starting at the newest complete day: red here.
#[test]
fn complete_from_is_null_when_the_newest_listed_day_is_not_complete() -> TestResult {
    let temp = TempDir::new()?;
    one_open_filing_on(temp.path(), "2026-11-11")?;
    let read = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    assert_eq!(
        (
            read.report["complete_from"].clone(),
            read.report["complete_days"].clone()
        ),
        (serde_json::Value::Null, serde_json::json!(4))
    );
    Ok(())
}

/// `known_at` rests on the window's own reads and closes, not on every attempt: a later run
/// robots.txt stopped moves it nowhere. Mutation: the filing closes left out.
#[test]
fn known_at_is_the_last_close_the_window_rests_on() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let stopped = Stub::sec().replacing(
        ROBOTS_URL,
        Reply::Status(OK, b"User-agent: *\nDisallow: /Archives/edgar/\n".to_vec()),
    );
    let robots = run(temp.path(), &stopped, NEXT_RUN)?.is_err();
    let read = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    let max = |sql: &str| -> Result<String, Box<dyn std::error::Error>> {
        Ok(rows(temp.path(), sql)?.first().cloned().unwrap_or_default())
    };
    let last_close =
        max("SELECT max(a.closed_at) FROM filings f JOIN attempts a ON a.seq = f.closed_seq")?;
    let last_attempt = max("SELECT max(closed_at) FROM attempts")?;
    assert_eq!(
        (
            robots,
            read.report["known_at"].clone(),
            last_attempt > last_close
        ),
        (true, serde_json::json!(last_close), true)
    );
    Ok(())
}

/// `known_at` moves to a re-read that a later write of a window day made necessary: 11-10
/// written again at 23:00 New York on 11-12, after run 1 read it, and read by run 2. Review of
/// PR #108, 2026-11-29. Mutation: the read that covers the day's newest write left out.
#[test]
fn known_at_is_the_read_after_a_window_days_newest_write() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let written: Vec<(&str, String)> = LISTED
        .iter()
        .map(|text| {
            let [year, month, on] = [&text[..4], &text[5..7], &text[8..]];
            let written = if *text == "2026-11-10" {
                "11/12/2026 11:00:00 PM".to_owned()
            } else {
                format!("{month}/{on}/{year} 10:00:00 PM")
            };
            (*text, written)
        })
        .collect();
    let rewritten = Stub::sec().replacing(
        &listing_url(LISTED[0]),
        Reply::Status(OK, listing_written(&written)),
    );
    run(temp.path(), &rewritten, NEXT_RUN)??;
    let reread = rows(
        temp.path(),
        "SELECT closed_at FROM attempts WHERE kind = 'index' AND target = '2026-11-10'
          ORDER BY seq DESC LIMIT 1",
    )?;
    let read = checked(temp.path(), "2026-11-13T12:00:00Z")?;
    assert_eq!(
        (
            read.report["complete_through"].clone(),
            read.report["known_at"].clone()
        ),
        (
            serde_json::json!("2026-11-11"),
            serde_json::json!(reread.first())
        )
    );
    Ok(())
}

/// `known_at` moves to the first read asked under every form of the rules: run 1 asked the two
/// annual forms, run 2 asked `20-F` as well, which no row of the fixture names, so no filing
/// closes after run 1. Review of PR #108, 2026-11-29. Mutation: the first such read left out.
#[test]
fn known_at_is_the_first_read_asked_under_every_form() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let mut wider = ask(temp.path());
    wider.rules.forms.push("20-F".to_owned());
    run_ask(&wider, &Stub::sec(), NEXT_RUN)??;
    let asked = Asked {
        at: "2026-11-13T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: wider.rules,
        holidays: holidays()?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    let read = check(&asked, NOW.parse::<DateTime<Utc>>()?)?;
    let last_read = rows(
        temp.path(),
        "SELECT max(closed_at) FROM attempts WHERE kind = 'index'",
    )?;
    let last_close = rows(
        temp.path(),
        "SELECT max(a.closed_at) FROM filings f JOIN attempts a ON a.seq = f.closed_seq",
    )?;
    assert_eq!(
        (
            read.report["complete_through"].clone(),
            read.report["known_at"].clone(),
            last_close.first() < last_read.first()
        ),
        (
            serde_json::json!("2026-11-11"),
            serde_json::json!(last_read.first()),
            true
        )
    );
    Ok(())
}

/// As of an instant before the document closed its filing, the filing and its day are open.
/// Mutation 2026-11-28, the `closed_at <= --at` bound of `closed_seq` dropped: red here.
#[test]
fn as_of_before_the_document_closed_its_day_is_open() -> TestResult {
    let temp = TempDir::new()?;
    let one = |reply: Reply| listing_of(&["2026-11-10"]).replacing(&fastly_document(), reply);
    run(temp.path(), &one(Reply::Transport), RUN)??;
    run(
        temp.path(),
        &one(Reply::Status(OK, DOCUMENT.to_vec())),
        NEXT_RUN,
    )??;
    let between = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    let after = checked(temp.path(), "2026-11-16T12:00:00Z")?;
    assert_eq!(
        (
            day_close(&between, "2026-11-10"),
            day_close(&after, "2026-11-10")
        ),
        (
            serde_json::json!([false, 1, 0, 1]),
            serde_json::json!([true, 0, 1, 0])
        )
    );
    Ok(())
}

/// Each open filing's document states its last attempt closed by `--at`, or `null` when none
/// was: a document never asked and one asked and failed read apart. Mutation 2026-11-28, the
/// `--at` bound of the document attempt dropped: red here.
#[test]
fn each_open_filing_states_its_documents_last_attempt_or_none() -> TestResult {
    let temp = TempDir::new()?;
    let one = |reply: Reply| listing_of(&["2026-11-10"]).replacing(&fastly_document(), reply);
    run(temp.path(), &one(Reply::Transport), RUN)??;
    run(
        temp.path(),
        &one(Reply::Status(OK, DOCUMENT.to_vec())),
        NEXT_RUN,
    )??;
    let never = TempDir::new()?;
    run(
        never.path(),
        &listing_of(&["2026-11-10"]).past_deadline(&fastly_document()),
        RUN,
    )??;
    let last = |store: &Path| -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let read = checked(store, "2026-11-12T12:00:00Z")?;
        let attempt = &open_entry(&read.report, FASTLY)["manifest"]["documents"][0]["last_attempt"];
        Ok(serde_json::json!([
            attempt["outcome"],
            attempt["verdict"],
            attempt["truncated"]
        ]))
    };
    assert_eq!(
        (last(temp.path())?, last(never.path())?),
        (
            serde_json::json!(["failed", "transient_failure", null]),
            serde_json::json!([null, null, null])
        )
    );
    Ok(())
}

/// Fastly's first attempt of `kind` whose verdict is `verdict`: its `requested_at`.
fn requested_at(
    store: &Path,
    kind: &str,
    verdict: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    let found = rows(
        store,
        &format!(
            "SELECT requested_at FROM attempts WHERE kind = '{kind}' AND verdict = '{verdict}'
                AND target LIKE '{FASTLY}%'
              ORDER BY seq LIMIT 1"
        ),
    )?;
    Ok(found.into_iter().next().unwrap_or_default())
}

/// As of the instant the closing document was requested, its answer not yet read, the day is
/// open: a close is dated by its observation, `closed_at`.
#[test]
fn as_of_the_closing_documents_request_its_day_is_open() -> TestResult {
    let temp = TempDir::new()?;
    let one = |reply: Reply| listing_of(&["2026-11-10"]).replacing(&fastly_document(), reply);
    run(temp.path(), &one(Reply::Transport), RUN)??;
    run(
        temp.path(),
        &one(Reply::Status(OK, DOCUMENT.to_vec())),
        NEXT_RUN,
    )??;
    let at = requested_at(temp.path(), "document", "usable")?;
    let read = checked(temp.path(), &at)?;
    assert_eq!(
        day_close(&read, "2026-11-10"),
        serde_json::json!([false, 1, 0, 1])
    );
    Ok(())
}

/// As of the instant a manifest's 404 was requested, its answer not yet read, its filing and its
/// day are open.
#[test]
fn as_of_a_manifests_request_its_404_has_not_closed_the_day() -> TestResult {
    let temp = TempDir::new()?;
    let one = |reply: Reply| {
        listing_of(&["2026-11-10"]).replacing(&manifest_url("1517413", FASTLY), reply)
    };
    run(temp.path(), &one(Reply::Transport), RUN)??;
    run(
        temp.path(),
        &one(Reply::Status(404, b"Not Found".to_vec())),
        NEXT_RUN,
    )??;
    let at = requested_at(temp.path(), "manifest", "permanent_failure")?;
    let read = checked(temp.path(), &at)?;
    assert_eq!(
        day_close(&read, "2026-11-10"),
        serde_json::json!([false, 1, 0, 1])
    );
    Ok(())
}

/// A listed day no attempt read is not complete, though it holds no open filing.
#[test]
fn an_unasked_day_is_not_complete() -> TestResult {
    let temp = TempDir::new()?;
    let stub = listing_of(&LISTED).past_deadline(&index_url("2026-11-11"));
    drop(run(temp.path(), &stub, RUN)?);
    let read = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    let day = per_day(&read, "2026-11-11");
    assert_eq!(
        (
            day["state"].clone(),
            day["open_filings"].clone(),
            day["complete"].clone()
        ),
        (
            serde_json::json!("unasked"),
            serde_json::json!(0),
            serde_json::json!(false)
        )
    );
    Ok(())
}

/// A day rewritten since it was read and not read again is not complete, though none of its
/// filings is open (Q6 of step 12's plan).
#[test]
fn a_rewritten_day_is_not_complete() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let named: Vec<&str> = FIRST.iter().copied().chain(["2026-11-12"]).collect();
    let dated = listing_of(&named).replacing(
        &index_url("2026-11-12"),
        Reply::Dated(OK, index_of("2026-11-12"), "Fri, 13 Nov 2026 03:00:00 GMT"),
    );
    run(temp.path(), &dated, NEXT_RUN)??;
    let later = [&LATER[..], &["2026-11-17", "2026-11-18"]].concat();
    let written: Vec<(&str, String)> = later
        .iter()
        .map(|text| match *text {
            "2026-11-12" => (*text, "11/18/2026 09:00:00 PM".to_owned()),
            _ => (
                *text,
                format!("{}/{}/2026 10:00:00 PM", &text[5..7], &text[8..]),
            ),
        })
        .collect();
    let failing = listing_of(&later)
        .replacing(
            &listing_url(LISTED[0]),
            Reply::Status(OK, listing_written(&written)),
        )
        .replacing(&index_url("2026-11-12"), Reply::Transport);
    drop(run(temp.path(), &failing, "2026-11-19T06:10:00Z")?);
    let read = checked(temp.path(), "2026-11-19T12:00:00Z")?;
    let day = per_day(&read, "2026-11-12");
    assert_eq!(
        (
            day["rewritten"].clone(),
            day["open_filings"].clone(),
            day["complete"].clone()
        ),
        (
            serde_json::json!(true),
            serde_json::json!(0),
            serde_json::json!(false)
        )
    );
    Ok(())
}

/// Each open filing's document `last_attempt` is the newest closed by `--at`: a transport error
/// in one run, then a 503 in the next, reads the 503.
#[test]
fn an_open_documents_last_attempt_is_its_newest() -> TestResult {
    let temp = TempDir::new()?;
    let one = |reply: Reply| listing_of(&["2026-11-10"]).replacing(&fastly_document(), reply);
    run(temp.path(), &one(Reply::Transport), RUN)??;
    run(
        temp.path(),
        &one(Reply::Status(503, b"Service Unavailable".to_vec())),
        NEXT_RUN,
    )??;
    let read = checked(temp.path(), "2026-11-14T12:00:00Z")?;
    let attempt = &open_entry(&read.report, FASTLY)["manifest"]["documents"][0]["last_attempt"];
    assert_eq!(
        (attempt["status"].clone(), attempt["verdict"].clone()),
        (
            serde_json::json!(503),
            serde_json::json!("transient_failure")
        )
    );
    Ok(())
}

/// The report names the last day of the complete run: the newest listed day before `--at`'s
/// date. Weekdays after it that no listing names are outside the run and counted in
/// `forward_unlisted` (review of PR #103: at 11-30 the run read from 11-05 with nothing saying
/// it stopped at 11-11).
#[test]
fn complete_through_is_the_newest_listed_day_and_unlisted_days_after_it_are_not_in_the_run(
) -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&LISTED), RUN)??;
    let read = checked(temp.path(), "2026-11-30T12:00:00Z")?;
    assert_eq!(
        (
            read.report["complete_from"].clone(),
            read.report["complete_through"].clone(),
            read.report["forward_unlisted"].clone()
        ),
        (
            serde_json::json!("2026-11-05"),
            serde_json::json!("2026-11-11"),
            serde_json::json!(10)
        )
    );
    Ok(())
}

/// The weekdays SEC writes from 2026-12-14 to 2027-01-15 but the statute days and 2026-12-31, as
/// each nightly run from 2026-12-28 to 2027-01-12 finds them; then the check at 2027-01-12 under
/// `holidays`.
fn a_quarter_ending_on_a_closure(
    holidays: filingvault::holidays::Holidays,
) -> Result<Checked, Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let written: Vec<String> = day("2026-12-14")
        .iter_days()
        .take_while(|on| *on <= day("2027-01-15"))
        .filter(|on| {
            !matches!(
                chrono::Datelike::weekday(on),
                chrono::Weekday::Sat | chrono::Weekday::Sun
            )
        })
        .map(|on| on.format("%Y-%m-%d").to_string())
        .filter(|text| !["2026-12-25", "2026-12-31", "2027-01-01"].contains(&text.as_str()))
        .collect();
    for night in day("2026-12-28")
        .iter_days()
        .take_while(|on| *on <= day("2027-01-12"))
    {
        let at = format!("{}T06:10:00Z", night.format("%Y-%m-%d"));
        run(temp.path(), &sec_on(&at, &written), &at)??;
    }
    let asked = Asked {
        at: "2027-01-12T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(10),
        holidays,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    Ok(check(&asked, "2029-01-01T00:00:00Z".parse()?)?)
}

/// Section 12.2's closure gate: a closure on a quarter's last weekday answers 0 and counts in
/// `forward_closed`; the committed list, which does not hold it, answers no with it unlisted.
/// Mutation 2026-12-01, the closure branch of `ledger::check` removed: red here, exit 1.
#[test]
fn a_closure_on_a_quarters_last_weekday_is_closed_and_not_unlisted() -> TestResult {
    let temp = TempDir::new()?;
    let committed =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/rules/holidays.json"))?;
    let mut list: serde_json::Value = serde_json::from_str(&committed)?;
    if let Some(closures) = list["closures"].as_array_mut() {
        closures.push(serde_json::json!({"day": "2026-12-31", "source": "a made-up order"}));
    }
    let path = temp.path().join("holidays.json");
    std::fs::write(&path, list.to_string())?;
    let closed = a_quarter_ending_on_a_closure(filingvault::holidays::read(&path)?)?;
    let unlisted = a_quarter_ending_on_a_closure(holidays()?)?;
    let read = |checked: &Checked| {
        (
            checked.exit,
            checked.report["forward_closed"].clone(),
            checked.report["forward_unlisted"].clone(),
            checked.report["forward_days_not_complete"].clone(),
        )
    };
    assert_eq!(
        (read(&closed), read(&unlisted)),
        (
            (
                0,
                serde_json::json!(1),
                serde_json::json!(0),
                serde_json::json!(0)
            ),
            (
                1,
                serde_json::json!(0),
                serde_json::json!(1),
                serde_json::json!(1)
            )
        )
    );
    Ok(())
}

/// `forward_days_not_complete` counts each owed day once, whatever makes it so: 11-12 is both
/// rewritten and open here, so the four counts it is in sum above it. `backfill_days_not_complete`
/// equals the days before the first run that are not complete: the fill start, 11-02, is before
/// every listed day, and the next tests hold that bound. Mutations 2026-12-01, each red here: the
/// gauge as the sum of the four counts; the open clause dropped from it; the backfill count taken
/// over every listed day.
#[test]
fn the_forward_gauge_counts_each_day_not_complete_once() -> TestResult {
    let temp = TempDir::new()?;
    let failing_document = |stub: Stub| stub.replacing(&fastly_document(), Reply::Transport);
    run(temp.path(), &failing_document(listing_of(&FIRST)), RUN)??;
    let named: Vec<&str> = FIRST.iter().copied().chain(["2026-11-12"]).collect();
    let dated = listing_of(&named).replacing(
        &index_url("2026-11-12"),
        Reply::Dated(OK, index_of("2026-11-12"), "Fri, 13 Nov 2026 03:00:00 GMT"),
    );
    run(temp.path(), &failing_document(dated), NEXT_RUN)??;
    let later = [&LATER[..], &["2026-11-17", "2026-11-18"]].concat();
    let written: Vec<(&str, String)> = later
        .iter()
        .map(|text| match *text {
            "2026-11-12" => (*text, "11/18/2026 09:00:00 PM".to_owned()),
            _ => (
                *text,
                format!("{}/{}/2026 10:00:00 PM", &text[5..7], &text[8..]),
            ),
        })
        .collect();
    let failing = listing_of(&later)
        .replacing(
            &listing_url(LISTED[0]),
            Reply::Status(OK, listing_written(&written)),
        )
        .replacing(&index_url("2026-11-12"), Reply::Transport);
    drop(run(
        temp.path(),
        &failing_document(failing),
        "2026-11-19T06:10:00Z",
    )?);
    let read = checked(temp.path(), "2026-11-19T12:00:00Z")?;
    let count = |name: &str| read.report[name].as_u64().unwrap_or(u64::MAX);
    let days = read.report["per_day"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let owed_not_complete = days
        .iter()
        .filter(|day| day["forward"] == true && day["complete"] == false)
        .count();
    let backfill_not_complete = days
        .iter()
        .filter(|day| day["index_day"].as_str() < Some("2026-11-12") && day["complete"] == false)
        .count();
    assert_eq!(
        (
            per_day(&read, "2026-11-12")["rewritten"].clone(),
            per_day(&read, "2026-11-12")["open_filings"].as_u64() > Some(0),
            count("forward_unasked")
                + count("forward_unlisted")
                + count("forward_rewritten")
                + count("forward_open")
                > count("forward_days_not_complete"),
            count("forward_days_not_complete"),
            count("backfill_days_not_complete"),
            backfill_not_complete > 0,
        ),
        (
            serde_json::json!(true),
            true,
            true,
            u64::try_from(owed_not_complete)? + count("forward_unlisted"),
            u64::try_from(backfill_not_complete)?,
            true,
        )
    );
    Ok(())
}

/// A store whose five listed days, 11-05 to 11-11, each failed: none is complete. Its first
/// collect run is on 11-12, so `fill_days` 6 starts the fill on 11-06, a listed day.
fn none_complete(fill_days: u32) -> Result<Checked, Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let failing = FIRST.iter().fold(listing_of(&FIRST), |stub, text| {
        stub.replacing(&index_url(text), Reply::Transport)
    });
    drop(run(temp.path(), &failing, RUN)?);
    let asked = Asked {
        at: "2026-11-12T12:00:00Z".parse()?,
        store: temp.path().to_path_buf(),
        rules: rules(fill_days),
        holidays: holidays()?,
        limit: filingvault::cli::DEFAULT_LIMIT,
    };
    Ok(check(&asked, NOW.parse::<DateTime<Utc>>()?)?)
}

/// `backfill_days_not_complete` counts no day before the fill start: `discover::days_to_ask`
/// never asks one, so counting it holds the gauge above 0 for good (43 days on the VPS,
/// 2026-12-02). Mutation 2026-12-02, the `start <= day` clause dropped: red here, 5 for 3.
#[test]
fn the_backfill_gauge_counts_no_day_before_the_fill_start() -> TestResult {
    let read = none_complete(3)?;
    assert_eq!(
        (
            read.report["fill_start"].clone(),
            read.report["backfill_days_not_complete"].clone()
        ),
        (serde_json::json!("2026-11-09"), serde_json::json!(3))
    );
    Ok(())
}

/// The fill start itself is counted and the day before it is not: 11-06 starts the fill, so of
/// the five days not complete 11-05 alone is left out. Mutations 2026-12-02, each red here:
/// `start < day` (3); the start taken one day earlier (5).
#[test]
fn the_backfill_gauge_counts_the_fill_start_and_not_the_day_before() -> TestResult {
    let read = none_complete(6)?;
    let complete = |day: &str| per_day(&read, day)["complete"].clone();
    assert_eq!(
        (
            read.report["fill_start"].clone(),
            complete("2026-11-05"),
            complete("2026-11-06"),
            read.report["backfill_days_not_complete"].clone()
        ),
        (
            serde_json::json!("2026-11-06"),
            serde_json::json!(false),
            serde_json::json!(false),
            serde_json::json!(4)
        )
    );
    Ok(())
}

/// A complete day in the fill window is not counted: 11-10 failed and every other listed day was
/// read, so the count is 1. Mutation 2026-12-02, the `!complete` clause dropped: red here, 5 for 1.
#[test]
fn the_backfill_gauge_counts_no_complete_day() -> TestResult {
    let temp = TempDir::new()?;
    let failing = listing_of(&FIRST).replacing(&index_url("2026-11-10"), Reply::Transport);
    drop(run(temp.path(), &failing, RUN)?);
    let read = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    let complete = |day: &str| per_day(&read, day)["complete"].clone();
    assert_eq!(
        (
            complete("2026-11-09"),
            complete("2026-11-10"),
            read.report["backfill_days_not_complete"].clone()
        ),
        (
            serde_json::json!(true),
            serde_json::json!(false),
            serde_json::json!(1)
        )
    );
    Ok(())
}

/// A fill day whose index body passed the limit stays `truncated` and counted: no run under the
/// same limit asks it again (`discover::days_to_ask`), so the gauge reaches 0 only after a run
/// under a higher limit reads it.
#[test]
fn a_truncated_fill_day_holds_the_backfill_gauge_under_the_same_limit() -> TestResult {
    let temp = TempDir::new()?;
    let cut =
        listing_of(&FIRST).replacing(&index_url("2026-11-09"), Reply::OverLimit(b"cut".to_vec()));
    run(temp.path(), &cut, RUN)??;
    run(temp.path(), &listing_of(&FIRST), NEXT_RUN)??;
    let read = checked(temp.path(), "2026-11-13T12:00:00Z")?;
    assert_eq!(
        (
            per_day(&read, "2026-11-09")["state"].clone(),
            read.report["backfill_days_not_complete"].clone()
        ),
        (serde_json::json!("truncated"), serde_json::json!(1))
    );
    Ok(())
}

/// No collect run by `--at`: no fill start, so the backfill count is null, never a 0, and
/// `ledger::gauged` refuses the report by name (section 8 row R6). Mutation 2026-12-02, the
/// refusal dropped: red here.
#[test]
fn with_no_collect_run_the_backfill_count_is_null_and_the_gauges_are_refused() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let before = checked(temp.path(), "2026-11-12T06:00:00Z")?;
    let report = before.report.clone();
    let refused = matches!(
        filingvault::ledger::gauged(before),
        Err(filingvault::error::FilingsError::NoFillStart { .. })
    );
    assert_eq!(
        (
            report["fill_start"].clone(),
            report["backfill_days_not_complete"].clone(),
            refused
        ),
        (serde_json::Value::Null, serde_json::Value::Null, true)
    );
    Ok(())
}

/// `--format prometheus` writes the instant and each gauge of `ledger::GAUGES` under the report
/// field of its name, and a report missing one is an error, never a 0 (section 8 row R6).
/// Mutation 2026-12-01, a missing field written as 0: red here.
#[test]
fn the_prometheus_rendering_is_the_reports_gauges_and_refuses_a_missing_one() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&FIRST), RUN)??;
    let read = checked(temp.path(), "2026-11-12T12:00:00Z")?;
    let mut text = Vec::new();
    filingvault::ledger::prometheus(&read.report, &mut text)?;
    let mut lacking = read.report.clone();
    if let Some(fields) = lacking.as_object_mut() {
        fields.remove("blob_stored_bytes");
    }
    let refused = filingvault::ledger::prometheus(&lacking, &mut Vec::new()).is_err();
    let gauges: Vec<String> = String::from_utf8(text)?
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(str::to_owned)
        .collect();
    let expected: Vec<String> = std::iter::once(format!(
        "filingvault_ledger_at_timestamp_seconds{{schema=\"filingvault.prom/1\"}} {}",
        "2026-11-12T12:00:00Z".parse::<DateTime<Utc>>()?.timestamp()
    ))
    .chain(
        filingvault::ledger::GAUGES
            .iter()
            .map(|name| format!("filingvault_{name} {}", read.report[*name])),
    )
    .collect();
    assert_eq!((gauges, refused), (expected, true));
    Ok(())
}

/// The gauge equals the per-day count of owed days not complete plus the unlisted ones, for a
/// failed day with nothing open (`three_runs`' 11-12) and for a rewritten day with nothing open.
#[test]
fn the_forward_gauge_counts_a_failed_day_and_a_rewritten_day_with_nothing_open() -> TestResult {
    let gauge_and_days = |read: &Checked| {
        let count = |name: &str| read.report[name].as_u64().unwrap_or(u64::MAX);
        let owed = read.report["per_day"]
            .as_array()
            .map(|days| {
                days.iter()
                    .filter(|day| day["forward"] == true && day["complete"] == false)
                    .count()
            })
            .unwrap_or_default();
        (
            count("forward_days_not_complete"),
            u64::try_from(owed).unwrap_or(u64::MAX) + count("forward_unlisted"),
        )
    };
    let failed = TempDir::new()?;
    three_runs(failed.path())?;
    let failed_read = checked(failed.path(), "2026-11-17T12:00:00Z")?;

    let rewritten = TempDir::new()?;
    run(rewritten.path(), &listing_of(&FIRST), RUN)??;
    let named: Vec<&str> = FIRST.iter().copied().chain(["2026-11-12"]).collect();
    let dated = listing_of(&named).replacing(
        &index_url("2026-11-12"),
        Reply::Dated(OK, index_of("2026-11-12"), "Fri, 13 Nov 2026 03:00:00 GMT"),
    );
    run(rewritten.path(), &dated, NEXT_RUN)??;
    let later = [&LATER[..], &["2026-11-17", "2026-11-18"]].concat();
    let written: Vec<(&str, String)> = later
        .iter()
        .map(|text| match *text {
            "2026-11-12" => (*text, "11/18/2026 09:00:00 PM".to_owned()),
            _ => (
                *text,
                format!("{}/{}/2026 10:00:00 PM", &text[5..7], &text[8..]),
            ),
        })
        .collect();
    let failing = listing_of(&later)
        .replacing(
            &listing_url(LISTED[0]),
            Reply::Status(OK, listing_written(&written)),
        )
        .replacing(&index_url("2026-11-12"), Reply::Transport);
    drop(run(rewritten.path(), &failing, "2026-11-19T06:10:00Z")?);
    let rewritten_read = checked(rewritten.path(), "2026-11-19T12:00:00Z")?;
    let (failed_gauge, failed_days) = gauge_and_days(&failed_read);
    let (rewritten_gauge, rewritten_days) = gauge_and_days(&rewritten_read);
    assert_eq!(
        (
            per_day(&failed_read, "2026-11-12")["state"].clone(),
            per_day(&rewritten_read, "2026-11-12")["rewritten"].clone(),
            per_day(&rewritten_read, "2026-11-12")["open_filings"].clone(),
            failed_gauge,
            rewritten_gauge,
            failed_gauge > 0 && rewritten_gauge > 0,
        ),
        (
            serde_json::json!("failed"),
            serde_json::json!(true),
            serde_json::json!(0),
            failed_days,
            rewritten_days,
            true,
        )
    );
    Ok(())
}

const THIRD_RUN: &str = "2026-11-14T06:10:00Z";

fn failed_again(store: &Path, at: &str) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    Ok(checked(store, at)?.report["open_filings_failed_again"].clone())
}

/// `open_filings_failed_again` counts an open filing on which two collect runs each closed a
/// `transient_failure`, by its document or by its manifest; not after the first run, not as of a
/// read between the two, and not once a third run closed it.
#[test]
fn an_open_filing_two_runs_failed_counts_and_one_run_or_a_close_does_not() -> TestResult {
    let document = TempDir::new()?;
    let failing = listing_of(&["2026-11-10"]).replacing(&fastly_document(), Reply::Transport);
    run(document.path(), &failing, RUN)??;
    let after_one = failed_again(document.path(), "2026-11-12T12:00:00Z")?;
    run(document.path(), &failing, NEXT_RUN)??;
    let between = failed_again(document.path(), "2026-11-12T12:00:00Z")?;
    let after_two = failed_again(document.path(), "2026-11-13T12:00:00Z")?;
    run(document.path(), &listing_of(&["2026-11-10"]), THIRD_RUN)??;
    let closed = failed_again(document.path(), "2026-11-14T12:00:00Z")?;
    let manifest = TempDir::new()?;
    let failing =
        listing_of(&["2026-11-10"]).replacing(&manifest_url("1517413", FASTLY), Reply::Transport);
    run(manifest.path(), &failing, RUN)??;
    run(manifest.path(), &failing, NEXT_RUN)??;
    assert_eq!(
        (
            after_one,
            between,
            after_two,
            closed,
            failed_again(manifest.path(), "2026-11-13T12:00:00Z")?,
        ),
        (
            serde_json::json!(0),
            serde_json::json!(0),
            serde_json::json!(1),
            serde_json::json!(0),
            serde_json::json!(1),
        )
    );
    Ok(())
}

/// Two runs each failing a different filing count none (the second first listed by the second
/// run), and so does one run failing two files of one filing: runs per filing, not failures.
#[test]
fn two_filings_failing_once_each_or_two_files_failing_in_one_run_count_none() -> TestResult {
    let later = "2026-11-11";
    let fastly_later = document_url("1517413", &FASTLY.replace("-26-", "-11-"));
    let two = TempDir::new()?;
    run(
        two.path(),
        &listing_of(&["2026-11-10"]).replacing(&fastly_document(), Reply::Transport),
        RUN,
    )??;
    run(
        two.path(),
        &listing_of(&["2026-11-10", later])
            .replacing(&index_url(later), Reply::Status(OK, distinct_index(later)))
            .replacing(&fastly_later, Reply::Transport),
        NEXT_RUN,
    )??;
    let read = checked(two.path(), "2026-11-13T12:00:00Z")?;
    let files = TempDir::new()?;
    let unavailable = || Reply::Status(503, b"Service Unavailable".to_vec());
    let both = with_bitmine(listing_of(&["2026-11-10"]), str::to_owned)
        .replacing(&bitmine_url(BITMINE_PRIMARY), unavailable())
        .replacing(&bitmine_url(BITMINE_EX21), unavailable());
    run(files.path(), &both, RUN)??;
    let failures = rows(
        files.path(),
        "SELECT count(*) FROM attempts WHERE verdict = 'transient_failure'",
    )?;
    assert_eq!(
        (
            read.report["open_filings"]["count"].clone(),
            read.report["open_filings_failed_again"].clone(),
            failures,
            failed_again(files.path(), "2026-11-12T12:00:00Z")?,
        ),
        (
            serde_json::json!(1),
            serde_json::json!(0),
            vec!["2".to_owned()],
            serde_json::json!(0),
        )
    );
    Ok(())
}
