//! `filings show --at` over stores the collector wrote through a stub (architecture.md section
//! 12.5): a row is shown only when visible at `--at` and written at or below `--through-seq`,
//! and an empty answer says whether the window was asked.

mod support;

use std::path::Path;

use chrono::{DateTime, Utc};
use filingvault::show::{show, Asked, Shown};
use serde_json::{json, Value};
use support::*;
use tempfile::TempDir;

const NOW: &str = "2026-12-01T00:00:00Z";
/// After every listed day of [`LISTED`] is observable and the run's fetches are made.
const LATE: &str = "2026-11-20T00:00:00Z";
const SKYWORKS: &str = "4127";
const SKYWORKS_FILING: &str = "0000004127-26-000055";
const SOLESENCE: &str = "883107";
const SOLESENCE_FIRST: &str = "0001999371-26-025091";
const SOLESENCE_SECOND: &str = "0001999371-26-025093";
/// No row of the index names it.
const ABSENT: &str = "999999";
/// [`MANIFEST`]'s acceptance, 17:28:01 New York, and its observation for an index day before it.
const VALID_AT: &str = "2026-11-10T22:28:01.000000Z";
const OBSERVED_AT: &str = "2026-11-11T22:33:42.000000Z";
/// The end of 2026-11-05 in New York plus [`LAG_SECONDS`]: the first listed day's rows.
const FIRST_DAY_OBSERVABLE: &str = "2026-11-07T05:05:40.999999Z";

type Shows = Result<Shown, Box<dyn std::error::Error>>;

fn asked(store: &Path, at: &str) -> Result<Asked, Box<dyn std::error::Error>> {
    Ok(Asked {
        at: at.parse()?,
        store: store.to_path_buf(),
        rules: rules(10),
        lag: lag(),
        lag_version: "the test lag".to_owned(),
        through_seq: None,
        ciks: Vec::new(),
        forms: Vec::new(),
        limit: filingvault::cli::DEFAULT_LIMIT,
        fields: None,
        extract_version: None,
        section_text: false,
        accept_unmeasured_cut: false,
        trust: filingvault::trust::Trust::committed()?,
    })
}

fn now() -> Result<DateTime<Utc>, chrono::ParseError> {
    NOW.parse()
}

fn shown(store: &Path, at: &str, ciks: &[&str]) -> Shows {
    let mut asked = asked(store, at)?;
    asked.ciks = ciks.iter().map(|cik| (*cik).to_owned()).collect();
    Ok(show(&asked, now()?)?)
}

fn record(shown: &Shown, cik: &str) -> Value {
    shown.report["filers"]["records"]
        .as_array()
        .and_then(|records| records.iter().find(|record| record["cik"] == cik))
        .cloned()
        .unwrap_or_default()
}

fn high_water(store: &Path) -> Result<i64, Box<dyn std::error::Error>> {
    Ok(log(store)?.query_row("SELECT max(seq) FROM attempts", [], |row| row.get(0))?)
}

/// The window's two days, without `known_at`.
fn days(window: &Value) -> Value {
    json!({
        "complete_from": window["complete_from"],
        "complete_through": window["complete_through"],
    })
}

/// [`manifest_of`] with every `10-K/A` written `10-K`: an original of the same period.
fn original(accession: &str, cik: &str) -> Vec<u8> {
    String::from_utf8_lossy(&manifest_of(accession, cik))
        .replace("10-K/A", "10-K")
        .into_bytes()
}

#[test]
fn a_held_filing_reads_annual_report_with_its_filers_and_primary_document() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let read = shown(temp.path(), LATE, &[SKYWORKS])?;
    let stored = rows(
        temp.path(),
        "SELECT f.accession, f.form, f.period, f.valid_at, f.observed_at, d.file, d.type,
                a.raw_blob, b.bytes, b.stored_bytes, a.truncated, a.verdict, l.name, l.sic
           FROM filings f JOIN documents d ON d.accession = f.accession
           JOIN attempts a ON a.seq = d.seq JOIN blobs b ON b.digest = a.raw_blob
           JOIN filers l ON l.accession = f.accession
          WHERE f.accession = '0000004127-26-000055'",
    )?;
    let filer = record(&read, SKYWORKS);
    let latest = &filer["latest"];
    let document = &latest["documents"][0];
    let shown_row = [
        &latest["accession"],
        &latest["form"],
        &latest["period"],
        &latest["valid_at"],
        &latest["observed_at"],
        &document["file"],
        &document["type"],
        &document["raw_blob"],
        &document["bytes"],
        &document["stored_bytes"],
        &json!(u8::from(document["truncated"] == true)),
        &document["verdict"],
        &filer["name"]["value"],
        &filer["sic"]["value"],
    ]
    .map(|field| {
        field
            .as_str()
            .map_or_else(|| field.to_string(), str::to_owned)
    })
    .join("|");
    assert_eq!(
        (
            filer["state"].clone(),
            vec![shown_row],
            latest["period"].clone(),
            latest["valid_at"].clone(),
            latest["observed_at"].clone(),
            filer["name"]["as_of"].clone(),
            filer["sic"]["as_of"].clone(),
            read.exit,
        ),
        (
            json!("annual_report"),
            stored,
            json!("2025-12-31"),
            json!(VALID_AT),
            json!(OBSERVED_AT),
            json!("filing"),
            json!("fetch"),
            0
        )
    );
    Ok(())
}

/// A filing whose primary document answered 404 and whose EX-21 is held reads `listed_not_held`:
/// the state is the primary's, the row typed as the form (owner decision 2026-11-30), and both
/// rows are printed. Mutation 2026-11-30, the primary pick `.find` replaced by `.last()`: red here.
#[test]
fn a_filing_whose_primary_failed_and_exhibit_is_held_reads_listed_not_held() -> TestResult {
    let temp = TempDir::new()?;
    let stub = with_bitmine(Stub::sec(), str::to_owned).replacing(
        &bitmine_url(BITMINE_PRIMARY),
        Reply::Status(404, b"Not Found".to_vec()),
    );
    run(temp.path(), &stub, RUN)??;
    let read = shown(temp.path(), LATE, &[BITMINE_CIK])?;
    let filer = record(&read, BITMINE_CIK);
    let documents: Vec<(Value, Value)> = filer["latest"]["documents"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| (row["file"].clone(), row["verdict"].clone()))
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        (
            filer["state"].clone(),
            filer["listed"]["last_attempt"]["status"].clone(),
            documents,
        ),
        (
            json!("listed_not_held"),
            json!(404),
            vec![
                (json!(BITMINE_PRIMARY), json!("permanent_failure")),
                (json!(BITMINE_EX21), json!("usable")),
            ]
        )
    );
    Ok(())
}

/// Row FV4. A 404 closes the filing and completes its day, and the filer is still listed, not
/// "none". Mutation: the state computed from `filings` only.
#[test]
fn a_listed_filing_whose_manifest_was_404_is_listed_not_held_and_not_none_in_window() -> TestResult
{
    let temp = TempDir::new()?;
    let stub = Stub::sec().replacing(
        &manifest_url(SKYWORKS, SKYWORKS_FILING),
        Reply::Status(404, b"Not Found".to_vec()),
    );
    run(temp.path(), &stub, RUN)??;
    let read = shown(temp.path(), LATE, &[SKYWORKS])?;
    let filer = record(&read, SKYWORKS);
    assert_eq!(
        (
            filer["state"].clone(),
            filer["listed"]["accession"].clone(),
            filer["listed"]["last_attempt"]["kind"].clone(),
            filer["listed"]["last_attempt"]["verdict"].clone(),
            filer["latest"].clone(),
            days(&read.report["window"]),
            read.exit,
        ),
        (
            json!("listed_not_held"),
            json!(SKYWORKS_FILING),
            json!("manifest"),
            json!("permanent_failure"),
            Value::Null,
            json!({"complete_from": "2026-11-05", "complete_through": "2026-11-11"}),
            8
        )
    );
    Ok(())
}

/// Row FV4. "None" is claimed only inside a window we fully asked. Mutation: every absent filer
/// reported `none_in_window`.
#[test]
fn a_filer_with_no_listing_reads_none_in_window_only_inside_complete_from() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let inside = shown(temp.path(), LATE, &[ABSENT])?;
    let before = shown(temp.path(), "2026-11-07T00:00:00Z", &[ABSENT])?;
    assert_eq!(
        (
            record(&inside, ABSENT)["state"].clone(),
            days(&inside.report["window"]),
            inside.exit,
            record(&before, ABSENT)["state"].clone(),
            days(&before.report["window"]),
            before.exit,
        ),
        (
            json!("none_in_window"),
            json!({"complete_from": "2026-11-05", "complete_through": "2026-11-11"}),
            1,
            json!("window_incomplete"),
            json!({"complete_from": null, "complete_through": null}),
            8
        )
    );
    Ok(())
}

/// Row FV4. 11-11's rows are observable from 2026-11-13T05:05:41Z, so at 11-12 06:00 the window
/// ends at 11-10. Mutation: the observable-day clip replaced by `ledger check`'s UTC-date rule.
#[test]
fn a_day_not_yet_observable_at_at_is_outside_the_window() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let read = shown(temp.path(), "2026-11-12T06:00:00Z", &[ABSENT])?;
    assert_eq!(
        days(&read.report["window"]),
        json!({"complete_from": "2026-11-05", "complete_through": "2026-11-10"})
    );
    Ok(())
}

/// Row FV4. An open filing on the newest observable day breaks the window. Mutation: the window
/// computed from the index attempts alone.
#[test]
fn a_window_day_left_open_reads_window_incomplete() -> TestResult {
    let temp = TempDir::new()?;
    let open = "0000004127-11-000055";
    let stub = distinct_filings().replacing(&document_url(SKYWORKS, open), Reply::Transport);
    run(temp.path(), &stub, RUN)??;
    let read = shown(temp.path(), LATE, &[ABSENT])?;
    assert_eq!(
        (
            record(&read, ABSENT)["state"].clone(),
            read.report["window"]["complete_through"].clone(),
            read.exit
        ),
        (json!("window_incomplete"), Value::Null, 8)
    );
    Ok(())
}

/// Mutation: the filing shown by its valid time alone.
#[test]
fn a_filing_is_hidden_until_its_observation_and_shown_at_it() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let before = shown(temp.path(), "2026-11-11T22:33:41.999999Z", &[SKYWORKS])?;
    let at = shown(temp.path(), OBSERVED_AT, &[SKYWORKS])?;
    let read = |shown: &Shown| {
        let filer = record(shown, SKYWORKS);
        (filer["state"].clone(), filer["latest"]["accession"].clone())
    };
    assert_eq!(
        (read(&before), read(&at)),
        (
            (json!("listed_not_held"), Value::Null),
            (json!("annual_report"), json!(SKYWORKS_FILING))
        )
    );
    Ok(())
}

/// A filing whose manifest states no acceptance carries its day and zone, never an instant, and
/// no `modified_after_acceptance_seconds`. Mutation: the day rendered as its midnight `valid_at`.
#[test]
fn a_filing_dated_by_its_day_shows_the_day_and_no_instant() -> TestResult {
    let temp = TempDir::new()?;
    let page = String::from_utf8_lossy(&manifest_of(SKYWORKS_FILING, SKYWORKS))
        .replace("<ACCEPTANCE-DATETIME>20261110172801\n", "");
    let stub = Stub::sec()
        .replacing(
            &manifest_url(SKYWORKS, SKYWORKS_FILING),
            Reply::Status(OK, page.into_bytes()),
        )
        .replacing(
            &document_url(SKYWORKS, SKYWORKS_FILING),
            Reply::Dated(OK, DOCUMENT.to_vec(), "Wed, 11 Nov 2026 03:01:42 GMT"),
        );
    run(temp.path(), &stub, RUN)??;
    let latest = record(&shown(temp.path(), LATE, &[SKYWORKS])?, SKYWORKS)["latest"].clone();
    assert_eq!(
        (
            latest.get("valid_at").cloned(),
            latest["valid_day"].clone(),
            latest["valid_tz"].clone(),
            latest["documents"][0]["last_modified"].clone(),
            latest["documents"][0]["modified_after_acceptance_seconds"].clone(),
        ),
        (
            None,
            json!("2026-11-10"),
            json!("America/New_York"),
            json!("Wed, 11 Nov 2026 03:01:42 GMT"),
            Value::Null
        )
    );
    Ok(())
}

/// A listing no manifest dated is visible from the end of its index day in New York plus the
/// lag. Mutation: the listing dated by its day's start.
#[test]
fn a_listing_with_no_manifest_is_visible_from_its_index_days_end_plus_the_lag() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::sec().replacing(&manifest_url(SKYWORKS, SKYWORKS_FILING), Reply::Transport);
    run(temp.path(), &stub, RUN)??;
    let before = shown(temp.path(), "2026-11-07T05:05:40.999998Z", &[SKYWORKS])?;
    let at = shown(temp.path(), FIRST_DAY_OBSERVABLE, &[SKYWORKS])?;
    let read = |shown: &Shown| {
        let filer = record(shown, SKYWORKS);
        (filer["state"].clone(), filer["listed"]["index_day"].clone())
    };
    assert_eq!(
        (read(&before), read(&at)),
        (
            (json!("window_incomplete"), Value::Null),
            (json!("listed_not_held"), json!("2026-11-05"))
        )
    );
    Ok(())
}

/// Row FV5: the same `--at` and `--through-seq` give the same bytes after a run that adds a
/// listed day, a filing and a held document, but for `seq_high_water`, which names the store
/// as read. Mutations, each red here: the bound not applied to
/// `listings`, to `filings.manifest_seq`, or to `documents.seq`.
#[test]
fn the_same_at_and_through_seq_give_the_same_register_after_a_later_commit() -> TestResult {
    let temp = TempDir::new()?;
    let first = listing_of(&LISTED)
        .documents_failing()
        .replacing(&manifest_url(SKYWORKS, SKYWORKS_FILING), Reply::Transport);
    run(temp.path(), &first, RUN)??;
    let bound = high_water(temp.path())?;
    let mut asked = asked(temp.path(), LATE)?;
    asked.through_seq = Some(bound);
    let before = show(&asked, now()?)?;
    let later: Vec<&str> = LISTED.iter().copied().chain(["2026-11-12"]).collect();
    run(temp.path(), &listing_of(&later), NEXT_RUN)??;
    let after = show(&asked, now()?)?;
    let register = |report: &Value| -> Result<Vec<u8>, serde_json::Error> {
        let mut report = report.clone();
        report["seq_high_water"] = Value::Null;
        serde_json::to_vec(&report)
    };
    let unbound = shown(temp.path(), LATE, &[])?;
    assert_eq!(
        (
            register(&after.report)? == register(&before.report)?,
            before.exit,
            unbound.exit,
        ),
        (true, 8, 0)
    );
    Ok(())
}

/// Row FV5. A bound above the high water could change when an attempt below it closes.
/// Mutation: the high-water check dropped.
#[test]
fn a_through_seq_above_the_high_water_is_refused() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let top = high_water(temp.path())?;
    let read = |seq: i64| -> Result<Option<String>, Box<dyn std::error::Error>> {
        let mut asked = asked(temp.path(), LATE)?;
        asked.through_seq = Some(seq);
        Ok(show(&asked, now()?)
            .err()
            .map(|why| why.code().name().to_owned()))
    };
    assert_eq!(
        (read(top)?, read(top + 1)?, read(0)?),
        (
            None,
            Some("invalid_argument".to_owned()),
            Some("invalid_argument".to_owned())
        )
    );
    Ok(())
}

/// `sic` is what SEC's page said when we fetched it, so a read before the fetch withholds it;
/// the name is the filing's. Mutation: the fetch fields shown whatever `received_at` is.
#[test]
fn a_backfilled_filing_read_before_its_fetch_withholds_its_fetch_fields() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let early = record(
        &shown(temp.path(), "2026-11-12T00:00:00Z", &[SKYWORKS])?,
        SKYWORKS,
    );
    let late = record(&shown(temp.path(), LATE, &[SKYWORKS])?, SKYWORKS);
    assert_eq!(
        (
            early["state"].clone(),
            early["name"]["value"].clone(),
            early["sic"]["value"].clone(),
            early["sic"]["withheld"].clone(),
            early["former_names"]["value"].clone(),
            late["sic"]["value"].clone(),
            late["sic"]["withheld"].clone(),
        ),
        (
            json!("annual_report"),
            json!("Fastly, Inc."),
            Value::Null,
            json!(true),
            Value::Null,
            json!("7372"),
            json!(false)
        )
    );
    Ok(())
}

/// "Asked and failed" and "never asked" stay apart. Mutation: `last_attempt` read without the
/// seq bound.
#[test]
fn an_unheld_document_states_its_last_attempt_or_none() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::sec().replacing(&document_url(SKYWORKS, SKYWORKS_FILING), Reply::Transport);
    run(temp.path(), &stub, RUN)??;
    let indexes: i64 = log(temp.path())?.query_row(
        "SELECT max(seq) FROM attempts WHERE kind = 'index'",
        [],
        |row| row.get(0),
    )?;
    let failed = record(&shown(temp.path(), LATE, &[SKYWORKS])?, SKYWORKS);
    let mut asked = asked(temp.path(), LATE)?;
    asked.ciks = vec![SKYWORKS.to_owned()];
    asked.through_seq = Some(indexes);
    let unasked = record(&show(&asked, now()?)?, SKYWORKS);
    assert_eq!(
        (
            failed["state"].clone(),
            failed["listed"]["last_attempt"]["kind"].clone(),
            failed["listed"]["last_attempt"]["outcome"].clone(),
            unasked["state"].clone(),
            unasked["listed"]["last_attempt"].clone(),
        ),
        (
            json!("listed_not_held"),
            json!("document"),
            json!("failed"),
            json!("listed_not_held"),
            Value::Null
        )
    );
    Ok(())
}

/// Two 10-K/A of one filer: the same period and acceptance, so the greater accession; then the
/// first given a later period. Mutation: `latest` by accession alone.
#[test]
fn latest_is_the_greatest_period_then_publication_then_accession() -> TestResult {
    let (tie, later_period) = (TempDir::new()?, TempDir::new()?);
    run(tie.path(), &Stub::sec(), RUN)??;
    let page = String::from_utf8_lossy(&manifest_of(SOLESENCE_FIRST, SOLESENCE))
        .replace("<PERIOD>20251231", "<PERIOD>20260630");
    let stub = Stub::sec().replacing(
        &manifest_url(SOLESENCE, SOLESENCE_FIRST),
        Reply::Status(OK, page.into_bytes()),
    );
    run(later_period.path(), &stub, RUN)??;
    let latest = |store: &Path| -> Result<Value, Box<dyn std::error::Error>> {
        Ok(record(&shown(store, LATE, &[SOLESENCE])?, SOLESENCE)["latest"]["accession"].clone())
    };
    assert_eq!(
        (latest(tie.path())?, latest(later_period.path())?),
        (json!(SOLESENCE_SECOND), json!(SOLESENCE_FIRST))
    );
    Ok(())
}

/// `amends` is the one visible original of the same CIK, form family and period; with none the
/// count says 0 and the answer is not "ambiguous". Mutation: the period left out of the match.
#[test]
fn an_amendment_names_its_one_visible_original_and_none_reads_zero_candidates() -> TestResult {
    let (none, one) = (TempDir::new()?, TempDir::new()?);
    run(none.path(), &Stub::sec(), RUN)??;
    let stub = Stub::sec().replacing(
        &manifest_url(SOLESENCE, SOLESENCE_FIRST),
        Reply::Status(OK, original(SOLESENCE_FIRST, SOLESENCE)),
    );
    run(one.path(), &stub, RUN)??;
    let amends = |store: &Path| -> Result<Value, Box<dyn std::error::Error>> {
        let latest = record(&shown(store, LATE, &[SOLESENCE])?, SOLESENCE)["latest"].clone();
        Ok(json!([
            latest["accession"],
            latest["amends"],
            latest["amends_ambiguous"],
            latest["amends_candidates"]
        ]))
    };
    let period_moved = TempDir::new()?;
    let page = String::from_utf8_lossy(&original(SOLESENCE_FIRST, SOLESENCE))
        .replace("<PERIOD>20251231", "<PERIOD>20241231");
    let stub = Stub::sec().replacing(
        &manifest_url(SOLESENCE, SOLESENCE_FIRST),
        Reply::Status(OK, page.into_bytes()),
    );
    run(period_moved.path(), &stub, RUN)??;
    assert_eq!(
        (
            amends(none.path())?,
            amends(one.path())?,
            amends(period_moved.path())?
        ),
        (
            json!([SOLESENCE_SECOND, null, false, 0]),
            json!([SOLESENCE_SECOND, SOLESENCE_FIRST, false, 1]),
            json!([SOLESENCE_SECOND, null, false, 0])
        )
    );
    Ok(())
}

/// The index row of `accession` on 11-11 as SEC writes it, for `form` and `cik` and `name`
/// padded to the fixture's columns.
fn index_row(form: &str, name: &str, cik: &str, accession: &str) -> String {
    format!("{form:<17}{name:<62}{cik:<12}20261111    edgar/data/{cik}/{accession}.txt\n")
}

/// 11-11's index with `added` rows after the fixture's.
fn on_11_11(stub: Stub, added: &[String]) -> Stub {
    let body = [index_of("2026-11-11"), added.concat().into_bytes()].concat();
    stub.replacing(&index_url("2026-11-11"), Reply::Status(OK, body))
}

/// A filing listed under two CIKs whose manifest names both reads as one record per CIK, each
/// with its own filer's name and the one shared filing. Mutation: the filer read without its CIK.
#[test]
fn a_combined_filing_reads_as_one_record_per_cik() -> TestResult {
    let temp = TempDir::new()?;
    let (first, second, accession) = ("1889106", "7654321", "0001493152-26-050839");
    let page = String::from_utf8_lossy(&manifest_of(accession, first)).to_string();
    let block = page
        .find("<FILER>")
        .zip(page.find("</FILER>\n"))
        .map(|(from, to)| page[from..to + "</FILER>\n".len()].to_owned())
        .unwrap_or_default();
    let co_filer = block
        .replace(
            &format!("<CIK>{first:0>10}"),
            &format!("<CIK>{second:0>10}"),
        )
        .replace("Fastly, Inc.", "CO-FILER HOLDINGS INC");
    let combined = page.replacen(&block, &format!("{block}{co_filer}"), 1);
    let stub = on_11_11(
        Stub::sec(),
        &[index_row(
            "10-K",
            "CO-FILER HOLDINGS INC",
            second,
            accession,
        )],
    )
    .replacing(
        &manifest_url(first, accession),
        Reply::Status(OK, combined.into_bytes()),
    );
    run(temp.path(), &stub, RUN)??;
    let read = shown(temp.path(), LATE, &[])?;
    let of = |cik: &str| -> Vec<Value> {
        read.report["filers"]["records"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|record| record["cik"] == cik)
            .map(|record| {
                json!([
                    record["state"],
                    record["name"]["value"],
                    record["latest"]["accession"]
                ])
            })
            .collect()
    };
    assert_eq!(
        (of(first), of(second)),
        (
            vec![json!(["annual_report", "Fastly, Inc.", accession])],
            vec![json!(["annual_report", "CO-FILER HOLDINGS INC", accession])]
        )
    );
    Ok(())
}

/// Two visible originals of the amendment's CIK, form family and period: `amends` is null and
/// the answer is ambiguous, never the first of the two. Mutations, each red here: `amends` the
/// first candidate; `amends_ambiguous` from 3 candidates.
#[test]
fn an_amendment_with_two_visible_originals_names_none_and_is_ambiguous() -> TestResult {
    let temp = TempDir::new()?;
    let originals = ["0001999371-26-025001", "0001999371-26-025002"];
    let rows: Vec<String> = originals
        .iter()
        .map(|accession| index_row("10-K", "SOLESENCE, INC.", SOLESENCE, accession))
        .collect();
    let stub = originals
        .iter()
        .fold(on_11_11(Stub::sec(), &rows), |stub, accession| {
            stub.replacing(
                &manifest_url(SOLESENCE, accession),
                Reply::Status(OK, original(accession, SOLESENCE)),
            )
        });
    run(temp.path(), &stub, RUN)??;
    let latest = record(&shown(temp.path(), LATE, &[SOLESENCE])?, SOLESENCE)["latest"].clone();
    assert_eq!(
        json!([
            latest["accession"],
            latest["amends"],
            latest["amends_ambiguous"],
            latest["amends_candidates"]
        ]),
        json!([SOLESENCE_SECOND, null, true, 2])
    );
    Ok(())
}

/// 2026-11-11T03:01:42Z less 2026-11-10T22:28:01Z is 16,421 s; a document with no header reads
/// null. Mutation: the acceptance taken from `observed_at`.
#[test]
fn modified_after_acceptance_is_the_documents_last_modified_less_the_acceptance() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::sec().replacing(
        &document_url(SKYWORKS, SKYWORKS_FILING),
        Reply::Dated(OK, DOCUMENT.to_vec(), "Wed, 11 Nov 2026 03:01:42 GMT"),
    );
    run(temp.path(), &stub, RUN)??;
    let read = shown(temp.path(), LATE, &[SKYWORKS, SOLESENCE])?;
    let document = |cik: &str| record(&read, cik)["latest"]["documents"][0].clone();
    assert_eq!(
        (
            document(SKYWORKS)["modified_after_acceptance_seconds"].clone(),
            document(SOLESENCE)["last_modified"].clone(),
            document(SOLESENCE)["modified_after_acceptance_seconds"].clone(),
        ),
        (json!(16_421), Value::Null, Value::Null)
    );
    Ok(())
}

/// The window is complete only for the rules' forms, so "none" for another form would claim a
/// look never taken. Row FV4. Mutation: the subset check dropped.
#[test]
fn a_form_outside_the_rules_list_is_refused() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.forms = vec!["8-K".to_owned()];
    let argv: Vec<String> = ["filingvault", "filings", "show", "--form", "8-K"]
        .map(str::to_owned)
        .to_vec();
    let object = show(&asked, now()?).err().map(|why| why.object(&argv));
    assert_eq!(
        object.map(|object| (object["code"].clone(), object["suggestions"].clone())),
        Some((
            json!("invalid_argument"),
            json!([["filingvault", "filings", "show", "--form", "10-K"]])
        ))
    );
    Ok(())
}

/// Mutation: `--limit` applied before the count.
#[test]
fn limit_and_fields_cut_the_records_and_keep_cik_and_state() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.limit = 1;
    asked.fields = Some(vec!["name".to_owned()]);
    let read = show(&asked, now()?)?;
    let records = read.report["filers"]["records"].clone();
    let mut keys: Vec<String> = records[0]
        .as_object()
        .map(|record| record.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    assert_eq!(
        (
            records.as_array().map(Vec::len),
            read.report["filers"]["count"].clone(),
            keys,
            records[0]["cik"].clone(),
        ),
        (
            Some(1),
            json!(9),
            vec!["cik".to_owned(), "name".to_owned(), "state".to_owned()],
            json!(SKYWORKS)
        )
    );
    Ok(())
}

/// `--fields` may name `cik` and `state`, which every record keeps. Mutation: only the six
/// record fields accepted.
#[test]
fn fields_may_name_cik_and_state() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.ciks = vec![SKYWORKS.to_owned()];
    asked.fields = Some(vec!["cik".to_owned(), "state".to_owned()]);
    let read = show(&asked, now()?)?;
    assert_eq!(
        read.report["filers"]["records"][0]
            .as_object()
            .map(serde_json::Map::len),
        Some(2)
    );
    Ok(())
}

/// A `--fields` list naming no field gets no suggestion: any field put in its place would be
/// another request. Mutation: the first field suggested.
#[test]
fn a_fields_list_naming_no_field_suggests_nothing() -> TestResult {
    let temp = TempDir::new()?;
    let mut asked = asked(temp.path(), LATE)?;
    asked.fields = Some(vec!["bogus".to_owned()]);
    let instead = match show(&asked, now()?) {
        Err(filingvault::error::FilingsError::Refused { instead, .. }) => Some(instead),
        _ => None,
    };
    assert_eq!(instead, Some(None));
    Ok(())
}

/// A writer holding the database lock past SQLite's busy wait is `lease_held`, exit 7 and
/// retryable, never a permanent `io_failed`. Mutation: every SQLite error `io_failed`.
#[test]
fn a_store_a_writer_holds_locked_is_lease_held() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let writer = rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?;
    writer.execute_batch("BEGIN EXCLUSIVE")?;
    let code = show(&asked(temp.path(), LATE)?, now()?)
        .err()
        .map(|why| why.code().name());
    assert_eq!(code, Some("lease_held"));
    Ok(())
}

/// Mutations, each red here: exit 0 for a store with no `annual_report`; exit 1 for a record
/// `listed_not_held`.
#[test]
fn exit_is_0_with_one_annual_report_1_when_every_filer_is_none_in_window_and_8_otherwise(
) -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::sec().replacing(
        &manifest_url(SKYWORKS, SKYWORKS_FILING),
        Reply::Status(404, b"Not Found".to_vec()),
    );
    run(temp.path(), &stub, RUN)??;
    let exit = |ciks: &[&str]| -> Result<u8, Box<dyn std::error::Error>> {
        Ok(shown(temp.path(), LATE, ciks)?.exit)
    };
    assert_eq!(
        (
            exit(&[SKYWORKS, SOLESENCE])?,
            exit(&[ABSENT, "1"])?,
            exit(&[SKYWORKS, ABSENT])?,
        ),
        (0, 1, 8)
    );
    Ok(())
}

/// R6: with no `--cik` and nothing visible, `[]` is "none in a window we asked" (1) or "the
/// window was not asked" (8). Mutation: exit 1 for every empty answer.
#[test]
fn a_store_with_nothing_visible_says_whether_the_window_was_asked() -> TestResult {
    let temp = TempDir::new()?;
    let day = "2026-11-10";
    let body = String::from_utf8_lossy(&index_of(day)).to_string();
    let only_others: String = body
        .lines()
        .filter(|line| !line.starts_with("10-K"))
        .map(|line| format!("{line}\n"))
        .collect();
    let stub =
        listing_of(&[day]).replacing(&index_url(day), Reply::Status(OK, only_others.into_bytes()));
    run(temp.path(), &stub, RUN)??;
    let asked_window = shown(temp.path(), LATE, &[])?;
    let not_yet = shown(temp.path(), "2026-11-11T00:00:00Z", &[])?;
    assert_eq!(
        (
            asked_window.report["filers"]["records"].clone(),
            asked_window.report["window"]["complete_from"].clone(),
            asked_window.exit,
            not_yet.report["filers"]["records"].clone(),
            not_yet.report["window"]["complete_from"].clone(),
            not_yet.exit,
        ),
        (json!([]), json!(day), 1, json!([]), Value::Null, 8)
    );
    Ok(())
}

/// A run at 11-13 over 11-05 to 11-12, then one at 11-19 that finds a row SEC added to 11-12
/// (CIK 1112223), its manifest answered by `added_manifest`.
fn listed_later_store(store: &Path, added_manifest: Reply) -> TestResult {
    let first: Vec<&str> = LISTED.iter().copied().chain(["2026-11-12"]).collect();
    run(store, &listing_of(&first), NEXT_RUN)??;
    let later = [
        &first[..],
        &["2026-11-13", "2026-11-16", "2026-11-17", "2026-11-18"],
    ]
    .concat();
    let mut written: Vec<(&str, String)> = later
        .iter()
        .map(|text| {
            (
                *text,
                format!("{}/{}/2026 10:00:00 PM", &text[5..7], &text[8..]),
            )
        })
        .collect();
    written[5].1 = "11/18/2026 09:00:00 PM".to_owned();
    let added = "10-K             LATE ADDED CORP                                               \
                 1112223     20261112    edgar/data/1112223/0001112223-26-000001.txt\n";
    let rewritten = [index_of("2026-11-12"), added.as_bytes().to_vec()].concat();
    let stub = listing_of(&later)
        .replacing(
            &listing_url(LISTED[0]),
            Reply::Status(OK, listing_written(&written)),
        )
        .replacing(&index_url("2026-11-12"), Reply::Status(OK, rewritten))
        .replacing(
            &manifest_url("1112223", "0001112223-26-000001"),
            added_manifest,
        );
    run(store, &stub, "2026-11-19T06:10:00Z")??;
    Ok(())
}

/// A row SEC added to 11-12 after we first read it is not visible before the attempt that first
/// listed it. Mutation: the `listed_later` floor dropped.
#[test]
fn a_listed_later_row_is_not_visible_before_the_attempt_that_listed_it() -> TestResult {
    let temp = TempDir::new()?;
    listed_later_store(temp.path(), Reply::Transport)?;
    let state = |at: &str| -> Result<Value, Box<dyn std::error::Error>> {
        Ok(record(&shown(temp.path(), at, &["1112223"])?, "1112223")["state"].clone())
    };
    assert_eq!(
        (
            state("2026-11-18T00:00:00Z")? == "listed_not_held",
            state("2026-11-19T12:00:00Z")?
        ),
        (false, json!("listed_not_held"))
    );
    Ok(())
}

/// At 11-14 the row added to 11-12 is not visible and its open manifest does not break the
/// window: 11-05 to 11-12, as `ledger check --at` reads it. Mutation: every row counted.
#[test]
fn a_row_not_visible_at_at_does_not_open_its_day() -> TestResult {
    let temp = TempDir::new()?;
    listed_later_store(temp.path(), Reply::Transport)?;
    let read = shown(temp.path(), "2026-11-14T12:00:00Z", &[ABSENT])?;
    assert_eq!(
        (days(&read.report["window"]), read.exit),
        (
            json!({"complete_from": "2026-11-05", "complete_through": "2026-11-12"}),
            1
        )
    );
    Ok(())
}

/// A day whose only index read failed in transit is
/// `Failed`, not complete, so the window starts after it.
#[test]
fn a_day_whose_index_read_failed_is_not_in_the_window() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::sec().replacing(&index_url("2026-11-09"), Reply::Transport);
    run(temp.path(), &stub, RUN)??;
    let read = shown(temp.path(), LATE, &[ABSENT])?;
    assert_eq!(
        read.report["window"]["complete_from"].clone(),
        json!("2026-11-10")
    );
    Ok(())
}

/// `--cik` records come in CIK order whatever order
/// they were typed in, so `--limit` cuts the same filers.
#[test]
fn cik_records_come_in_cik_order() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let read = shown(temp.path(), LATE, &[SOLESENCE, "0000004127"])?;
    let ciks: Vec<Value> = read.report["filers"]["records"]
        .as_array()
        .map(|records| records.iter().map(|record| record["cik"].clone()).collect())
        .unwrap_or_default();
    assert_eq!(ciks, vec![json!(SKYWORKS), json!(SOLESENCE)]);
    Ok(())
}

/// The state is the newest listing's. Five filings of
/// one filer, the newest (11-11) with its manifest failing in transit: `listed_not_held` on
/// 11-11, not the oldest held one's `annual_report`.
#[test]
fn the_state_is_the_newest_listings() -> TestResult {
    let temp = TempDir::new()?;
    let newest = "0000004127-11-000055";
    let stub = distinct_filings().replacing(&manifest_url(SKYWORKS, newest), Reply::Transport);
    run(temp.path(), &stub, RUN)??;
    let filer = record(&shown(temp.path(), LATE, &[SKYWORKS])?, SKYWORKS);
    assert_eq!(
        (filer["state"].clone(), filer["listed"]["accession"].clone()),
        (json!("listed_not_held"), json!(newest))
    );
    Ok(())
}

/// A listing a later run stored names 11-12, which
/// no index attempt under the bound asked; the window under the bound stays 11-05 to 11-11.
#[test]
fn a_later_listing_does_not_move_the_window_under_the_bound() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let bound = high_water(temp.path())?;
    let later: Vec<&str> = LISTED.iter().copied().chain(["2026-11-12"]).collect();
    run(temp.path(), &listing_of(&later), NEXT_RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.through_seq = Some(bound);
    asked.ciks = vec![ABSENT.to_owned()];
    let read = show(&asked, now()?)?;
    assert_eq!(
        days(&read.report["window"]),
        json!({"complete_from": "2026-11-05", "complete_through": "2026-11-11"})
    );
    Ok(())
}

/// 11-11's index read failed under the bound and a
/// later run read it; under the bound 11-11 is not complete, so the window is null.
#[test]
fn a_later_index_read_does_not_complete_a_day_under_the_bound() -> TestResult {
    let temp = TempDir::new()?;
    let failing = Stub::sec().replacing(&index_url("2026-11-11"), Reply::Transport);
    run(temp.path(), &failing, RUN)??;
    let bound = high_water(temp.path())?;
    run(temp.path(), &Stub::sec(), NEXT_RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.through_seq = Some(bound);
    asked.ciks = vec![ABSENT.to_owned()];
    let read = show(&asked, now()?)?;
    assert_eq!(
        (read.report["window"]["complete_through"].clone(), read.exit),
        (Value::Null, 8)
    );
    Ok(())
}

/// A later run lists a new 10-K on 11-11 and its
/// manifest fails in transit; under the earlier bound that row does not exist, so 11-11 stays
/// complete.
#[test]
fn a_row_listed_after_the_bound_does_not_open_its_day() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let bound = high_water(temp.path())?;
    let added = "10-K             LATE FILER INC                                                \
                 7654321     20261111    edgar/data/7654321/0009999999-26-000001.txt\n";
    let relisted = Stub::sec()
        .replacing(
            &index_url("2026-11-11"),
            Reply::Status(
                OK,
                [index_of("2026-11-11"), added.as_bytes().to_vec()].concat(),
            ),
        )
        .replacing(
            &manifest_url("7654321", "0009999999-26-000001"),
            Reply::Transport,
        );
    run(temp.path(), &relisted, NEXT_RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.through_seq = Some(bound);
    asked.ciks = vec![ABSENT.to_owned()];
    let read = show(&asked, now()?)?;
    assert_eq!(
        read.report["window"]["complete_through"].clone(),
        json!("2026-11-11")
    );
    Ok(())
}

/// An attempt still open (a run died after it was
/// opened) caps the high water below it, since its close could still change what lies under.
#[test]
fn an_open_attempt_caps_the_high_water() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?
        .execute("UPDATE attempts SET closed_at = NULL WHERE seq = 3", [])?;
    let read = shown(temp.path(), LATE, &[ABSENT])?;
    assert_eq!(read.report["seq_high_water"].clone(), json!(2));
    Ok(())
}

/// One listed day, 11-10, whose rows are observable
/// only from 11-12T05:05:41Z, while the manifest is observable from 11-11T22:33:42Z; at
/// 11-12T00:00Z the filing is visible, so its listing is too.
#[test]
fn a_visible_filing_makes_its_listing_visible() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &listing_of(&["2026-11-10"]), RUN)??;
    let filer = record(
        &shown(temp.path(), "2026-11-12T00:00:00Z", &[SKYWORKS])?,
        SKYWORKS,
    );
    assert_eq!(
        (filer["state"].clone(), filer["latest"]["accession"].clone()),
        (json!("annual_report"), json!(SKYWORKS_FILING))
    );
    Ok(())
}

/// `--form 10-K` and a filer whose only filings are
/// 10-K/A reads `none_in_window` for that form.
#[test]
fn form_narrows_the_listings_read() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.forms = vec!["10-K".to_owned()];
    asked.ciks = vec![SOLESENCE.to_owned()];
    let read = show(&asked, now()?)?;
    assert_eq!(
        (record(&read, SOLESENCE)["state"].clone(), read.exit),
        (json!("none_in_window"), 1)
    );
    Ok(())
}

/// At the manifest fetch's own `received_at` the
/// fetch fields are known, so not withheld.
#[test]
fn fetch_fields_are_shown_at_the_fetch_instant() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let fetched: String = log(temp.path())?.query_row(
        "SELECT a.received_at FROM filings f JOIN attempts a ON a.seq = f.manifest_seq
          WHERE f.accession = ?1",
        [SKYWORKS_FILING],
        |row| row.get(0),
    )?;
    let filer = record(&shown(temp.path(), &fetched, &[SKYWORKS])?, SKYWORKS);
    assert_eq!(
        (
            filer["sic"]["withheld"].clone(),
            filer["sic"]["value"].clone()
        ),
        (json!(false), json!("7372"))
    );
    Ok(())
}

/// The later period wins over the later acceptance.
#[test]
fn latest_is_the_greater_period_before_the_later_acceptance() -> TestResult {
    let temp = TempDir::new()?;
    let first = String::from_utf8_lossy(&manifest_of(SOLESENCE_FIRST, SOLESENCE))
        .replace("<PERIOD>20251231", "<PERIOD>20260630");
    let second = String::from_utf8_lossy(&manifest_of(SOLESENCE_SECOND, SOLESENCE)).replace(
        "<ACCEPTANCE-DATETIME>20261110172801",
        "<ACCEPTANCE-DATETIME>20261110180000",
    );
    let stub = Stub::sec()
        .replacing(
            &manifest_url(SOLESENCE, SOLESENCE_FIRST),
            Reply::Status(OK, first.into_bytes()),
        )
        .replacing(
            &manifest_url(SOLESENCE, SOLESENCE_SECOND),
            Reply::Status(OK, second.into_bytes()),
        );
    run(temp.path(), &stub, RUN)??;
    let latest = record(&shown(temp.path(), LATE, &[SOLESENCE])?, SOLESENCE)["latest"].clone();
    assert_eq!(latest["accession"].clone(), json!(SOLESENCE_FIRST));
    Ok(())
}

/// A primary document closed by a 404 is not held,
/// so the filer is `listed_not_held`, not `annual_report`.
#[test]
fn a_primary_document_closed_by_404_is_not_an_annual_report() -> TestResult {
    let temp = TempDir::new()?;
    let stub = Stub::sec().replacing(
        &document_url(SKYWORKS, SKYWORKS_FILING),
        Reply::Status(404, b"Not Found".to_vec()),
    );
    run(temp.path(), &stub, RUN)??;
    let filer = record(&shown(temp.path(), LATE, &[SKYWORKS])?, SKYWORKS);
    assert_eq!(filer["state"].clone(), json!("listed_not_held"));
    Ok(())
}

/// An `--at` after now is refused, since rows a
/// future instant would see could still be written.
#[test]
fn an_at_after_now_is_refused() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let refused = show(&asked(temp.path(), "2026-12-01T00:00:00.000001Z")?, now()?)
        .err()
        .map(|why| why.code().name().to_owned());
    assert_eq!(refused, Some("invalid_argument".to_owned()));
    Ok(())
}

/// A manifest failing in transit under the bound and
/// answering 404 after it; under the bound the filing is open, so its days are not complete.
#[test]
fn a_manifest_404_after_the_bound_does_not_close_its_filing() -> TestResult {
    let temp = TempDir::new()?;
    let url = manifest_url(SKYWORKS, SKYWORKS_FILING);
    run(
        temp.path(),
        &Stub::sec().replacing(&url, Reply::Transport),
        RUN,
    )??;
    let bound = high_water(temp.path())?;
    let gone = Stub::sec().replacing(&url, Reply::Status(404, b"Not Found".to_vec()));
    run(temp.path(), &gone, NEXT_RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.through_seq = Some(bound);
    asked.ciks = vec![ABSENT.to_owned()];
    let read = show(&asked, now()?)?;
    assert_eq!(
        (read.report["window"]["complete_through"].clone(), read.exit),
        (Value::Null, 8)
    );
    Ok(())
}

/// A default read at T rests on attempts closed after T (section 12.6), and `window.known_at`
/// says so: run 1 at 11-12 with every document failing, run 2 at 11-13 holding them, read at
/// 11-12T12:00Z. Mutation: the filing closes left out of `known_at`.
#[test]
fn known_at_names_the_last_close_the_window_rests_on_even_after_at() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec().documents_failing(), RUN)??;
    run(temp.path(), &Stub::sec(), NEXT_RUN)??;
    let at = "2026-11-12T12:00:00Z";
    let read = shown(temp.path(), at, &[ABSENT])?;
    let closes = rows(
        temp.path(),
        "SELECT max(a.closed_at) FROM filings f JOIN attempts a ON a.seq = f.closed_seq",
    )?;
    let last_close = closes.first().cloned().unwrap_or_default();
    assert_eq!(
        (
            read.report["window"]["known_at"].clone(),
            read.exit,
            last_close.as_str() > at,
        ),
        (json!(last_close), 1, true)
    );
    Ok(())
}

/// Row FV5: `known_at` is read under `--through-seq`, as the window is, so a later run's
/// listing read does not move it. Mutation: the filing closes left out of `known_at`.
#[test]
fn known_at_is_read_under_the_through_seq_bound() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let bound = high_water(temp.path())?;
    let first = rows(temp.path(), "SELECT max(closed_at) FROM attempts")?;
    let later: Vec<&str> = LISTED.iter().copied().chain(["2026-11-12"]).collect();
    run(temp.path(), &listing_of(&later), NEXT_RUN)??;
    let mut asked = asked(temp.path(), LATE)?;
    asked.through_seq = Some(bound);
    let read = show(&asked, now()?)?;
    assert_eq!(
        read.report["window"]["known_at"].clone(),
        json!(first.first())
    );
    Ok(())
}

/// `known_at` is first sighting: a second run that reads the same listing and index days again
/// leaves it at the first run's, so a default read between the runs is not flagged as resting
/// on later knowledge. Review of PR #108, 2026-11-29: before, 11-13T06:10:20Z for a read at
/// 11-12T12:00Z, the window and every answer the same.
#[test]
fn a_re_read_that_changes_nothing_does_not_move_known_at() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let bound = high_water(temp.path())?;
    run(temp.path(), &Stub::sec(), NEXT_RUN)??;
    let at = "2026-11-12T12:00:00Z";
    let mut asked = asked(temp.path(), at)?;
    asked.through_seq = Some(bound);
    let first = show(&asked, now()?)?.report["window"].clone();
    let default = shown(temp.path(), at, &[])?.report["window"].clone();
    let known_at = default["known_at"].as_str().unwrap_or_default().to_owned();
    assert_eq!((default, known_at.as_str() < at), (first, true));
    Ok(())
}

/// The lag dates every listing no manifest dated, so a read under another lag than the one the
/// rows were written under answers for a store nobody wrote. Mutations, each red here: the
/// refusal dropped; the run row written with a lag of 0 s.
#[test]
fn a_lag_policy_other_than_the_writers_is_input_schema_mismatch() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let refused = |probe_id: &str, seconds: i64| -> Result<Value, Box<dyn std::error::Error>> {
        let mut asked = asked(temp.path(), LATE)?;
        asked.lag.probe_id = probe_id.to_owned();
        asked.lag.seconds = seconds;
        Ok(show(&asked, now()?)
            .err()
            .map_or(Value::Null, |why| why.object(&[])))
    };
    let seconds = refused(LAG_PROBE, 3_600)?;
    assert_eq!(
        (
            rows(temp.path(), "SELECT lag_probe_id, lag_seconds FROM runs")?,
            refused(LAG_PROBE, LAG_SECONDS)?,
            seconds["code"].clone(),
            seconds["details"].clone(),
            refused("another probe", LAG_SECONDS)?["code"].clone(),
        ),
        (
            vec![format!("{LAG_PROBE}|{LAG_SECONDS}")],
            Value::Null,
            json!("input_schema_mismatch"),
            json!({
                "through_seq": high_water(temp.path())?,
                "read": {"probe_id": LAG_PROBE, "seconds": 3_600},
                "written": [{"probe_id": LAG_PROBE, "seconds": LAG_SECONDS}],
            }),
            json!("input_schema_mismatch"),
        )
    );
    Ok(())
}

/// R6: an attempt whose run row is gone names no lag, and the read is refused, not read under
/// the reader's file. Only a store edited by hand gets here: `Writer::open` turns foreign keys
/// on. Review of PR #108, 2026-11-29: before, exit 1 over 11-05 to 11-11.
#[test]
fn an_attempt_whose_run_row_is_gone_is_refused() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let deleted = rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?
        .execute("DELETE FROM runs", [])?;
    let refused = show(&asked(temp.path(), LATE)?, now()?)
        .err()
        .map_or(Value::Null, |why| why.object(&[]));
    assert_eq!(
        (
            deleted,
            refused["code"].clone(),
            refused["details"]["written"].clone()
        ),
        (
            1,
            json!("input_schema_mismatch"),
            json!([{"probe_id": null, "seconds": null}])
        )
    );
    Ok(())
}

/// Only the runs that wrote an attempt under `--through-seq` name the lag a read must match.
/// Mutation: the bound dropped from the runs read. `filings collect` refuses a second lag since
/// 2026-11-29, so a hand edit dates the later run by one.
#[test]
fn a_later_run_under_another_lag_refuses_only_the_reads_that_include_it() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &Stub::sec(), RUN)??;
    let bound = high_water(temp.path())?;
    run(temp.path(), &Stub::sec(), NEXT_RUN)??;
    rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?.execute(
        "UPDATE runs SET lag_seconds = 3600 WHERE started_at = (SELECT max(started_at) FROM runs)",
        [],
    )?;
    let mut asked = asked(temp.path(), LATE)?;
    asked.through_seq = Some(bound);
    let under = show(&asked, now()?).is_ok();
    asked.through_seq = None;
    let over = show(&asked, now()?).err().map(|why| why.code().name());
    assert_eq!((under, over), (true, Some("input_schema_mismatch")));
    Ok(())
}
