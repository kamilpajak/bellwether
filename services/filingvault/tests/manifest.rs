//! The manifest level of `filings collect` over a stub `Exchange` (architecture.md sections 12.2
//! and 12.3): what a manifest's answer leaves in the store, how its filing is dated, and which
//! filings a run asks under the budget and the traffic 403 stop.

mod support;

use std::path::Path;

use support::*;
use tempfile::TempDir;

const FASTLY: &str = "0001517413-26-000357";
const FASTLY_CIK: &str = "1517413";
const TRAFFIC_403: &[u8] = b"<html><body>Request Rate Threshold Exceeded</body></html>";
/// A page accepted at 12:00 New York on 2026-11-05, before every index day the tests list.
const EARLY: (&str, &str) = (
    "<ACCEPTANCE-DATETIME>20261110172801",
    "<ACCEPTANCE-DATETIME>20261105120000",
);

fn fastly_url() -> String {
    manifest_url(FASTLY_CIK, FASTLY)
}

/// robots.txt, a listing naming 2026-11-10 alone, and that day's index.
fn one_day() -> Stub {
    listing_of(&["2026-11-10"])
}

/// The manifest urls a stub was asked, in order.
fn asked_manifests(stub: &Stub) -> Vec<String> {
    stub.asked()
        .into_iter()
        .filter(|url| url.ends_with("-index-headers.html"))
        .collect()
}

fn fastly_page(edit: impl Fn(&str) -> String) -> Reply {
    Reply::Status(OK, edit(MANIFEST).into_bytes())
}

fn version() -> String {
    filing_contract::manifest_version()
        .map(|version| version.hex().to_owned())
        .unwrap_or_default()
}

/// A usable manifest commits its filing, one `filers` row per filer and the primary document's
/// row, under the attempt that read it and the rules file it was asked under. Mutations
/// 2026-11-28, each red here: the filers insert dropped; the primary document taken as the
/// last entry; `rules_version` not written.
#[test]
fn a_usable_manifest_writes_its_filing_filers_and_primary_document() -> TestResult {
    let temp = TempDir::new()?;
    let report = run(temp.path(), &one_day(), RUN)??;
    let accession = format!("'{FASTLY}'");
    assert_eq!(
        (
            report.exit,
            rows(
                temp.path(),
                &format!(
                    "SELECT f.form, f.period, f.filed_day, f.acceptance_raw, f.lowest_cik,
                            f.provenance, f.manifest_version, a.kind, a.verdict, a.rules_version
                       FROM filings f JOIN attempts a ON a.seq = f.manifest_seq
                      WHERE f.accession = {accession}"
                )
            )?,
            rows(
                temp.path(),
                &format!(
                    "SELECT cik, name, sic, state_of_incorporation, former_names FROM filers
                      WHERE accession = {accession}"
                )
            )?,
            rows(
                temp.path(),
                &format!("SELECT file, type, sequence FROM documents WHERE accession = {accession}")
            )?,
            rows(temp.path(), "SELECT count(*) FROM filings")?,
        ),
        (
            0,
            vec![format!(
                "10-K/A|2025-12-31|2026-11-10|20261110172801|1517413|vendor_archive|{}|manifest|usable|{}",
                version(),
                support::rules(10).version
            )],
            vec![
                r#"1517413|Fastly, Inc.|7372|DE|[{"date_changed":"20110405","name":"Skycache, Inc.(DE)"}]"#
                    .to_owned()
            ],
            vec!["fsly-20251231.htm|10-K/A|1".to_owned()],
            vec!["10".to_owned()],
        )
    );
    Ok(())
}

/// Each 200 that is not this filing's whole manifest, and a 404, closes it `permanent_failure`
/// with no filing row and its refusal named; `runs.closed` counts it, and the next run does not
/// ask it again. Mutations 2026-11-28, each red here: the accession check dropped; the first
/// typed entry taken when two are. A header form whose family the rules list no exhibits for
/// since 2026-11-30; mutation that day, it read as an empty list: red here.
#[test]
fn a_manifest_that_is_not_the_filings_is_a_permanent_failure_and_writes_no_filing() -> TestResult {
    let cases = [
        Reply::Status(OK, manifest_of("0001517413-26-000358", FASTLY_CIK)),
        fastly_page(|page| page.replacen("&lt;TYPE&gt;10-K/A\n", "&lt;TYPE&gt;10-K\n", 1)),
        fastly_page(|page| page.replace("&lt;TYPE&gt;EX-31.1\n", "&lt;TYPE&gt;10-K/A\n")),
        fastly_page(|page| page.replace("<PRE>", "<DIV>")),
        fastly_page(|page| page.replace("10-K/A", "10-Q")),
        Reply::Status(404, b"Not Found".to_vec()),
    ];
    let mut found = Vec::new();
    for reply in cases {
        let temp = TempDir::new()?;
        let report = run(temp.path(), &one_day().replacing(&fastly_url(), reply), RUN)??;
        let row = report.value["manifests"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["accession"] == FASTLY))
            .cloned()
            .unwrap_or_default();
        let next = one_day();
        run(temp.path(), &next, NEXT_RUN)??;
        found.push((
            (report.exit, row["verdict"].clone(), row["refusal"].clone()),
            rows(
                temp.path(),
                &format!("SELECT count(*) FROM filings WHERE accession = '{FASTLY}'"),
            )?,
            rows(temp.path(), "SELECT closed FROM runs ORDER BY started_at")?,
            asked_manifests(&next),
        ));
    }
    let expected: Vec<_> = [
        "manifest_accession_mismatch",
        "no_primary_document",
        "primary_document_ambiguous",
        "no_document_list",
        "form_without_exhibit_list",
    ]
    .iter()
    .map(|name| serde_json::json!(name))
    .chain([serde_json::Value::Null])
    .map(|refusal| {
        (
            (8, serde_json::json!("permanent_failure"), refusal),
            vec!["0".to_owned()],
            vec!["10".to_owned(), "0".to_owned()],
            Vec::<String>::new(),
        )
    })
    .collect();
    assert_eq!(found, expected);
    Ok(())
}

/// SEC's traffic page served 200 to a manifest is no answer: `transient_failure` with no refusal,
/// its row marked, the run's `traffic_pages` counted, the filing left open and asked the next
/// night (owner decision 2026-11-29). Before it, refused `not_a_manifest`, closing the filing for
/// good. Mutation 2026-11-29, the check dropped from `discover::manifest_read`: red here.
#[test]
fn a_200_traffic_page_manifest_is_transient_counted_and_asked_next_run() -> TestResult {
    let temp = TempDir::new()?;
    let page = format!(
        "<html><head><title>SEC.gov | {}</title></head></html>",
        sec_edgar::TRAFFIC_PAGE_PHRASES[1]
    );
    let stub = one_day().replacing(&fastly_url(), Reply::Status(OK, page.into_bytes()));
    let report = run(temp.path(), &stub, RUN)??;
    let row = report.value["manifests"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["accession"] == FASTLY))
        .cloned()
        .unwrap_or_default();
    let next = one_day();
    drop(run(temp.path(), &next, NEXT_RUN)?);
    assert_eq!(
        (
            report.exit,
            row["verdict"].clone(),
            row["refusal"].clone(),
            row["traffic_page"].clone(),
            report.value["traffic_pages"].clone(),
            asked_manifests(&next).contains(&fastly_url()),
        ),
        (
            8,
            serde_json::json!("transient_failure"),
            serde_json::Value::Null,
            serde_json::json!(true),
            serde_json::json!(1),
            true,
        )
    );
    Ok(())
}

/// The manifest is asked until one copy is usable and never again: a transient answer is asked
/// the next night, a usable one is not. Mutations 2026-11-28, each red here: a usable manifest
/// planned again; a transient failure read as closing the filing; `left_open` counting a filing
/// this run asked.
#[test]
fn a_usable_manifest_is_not_asked_again_and_a_transient_one_is() -> TestResult {
    let temp = TempDir::new()?;
    let first = run(
        temp.path(),
        &one_day().replacing(&fastly_url(), Reply::Transport),
        RUN,
    )??;
    let next = one_day();
    let second = run(temp.path(), &next, NEXT_RUN)??;
    assert_eq!(
        (
            first.exit,
            first.value["filings"]["left_open"].clone(),
            second.exit,
            asked_manifests(&next),
            rows(temp.path(), "SELECT count(*) FROM filings")?,
        ),
        (
            8,
            serde_json::json!(0),
            0,
            vec![fastly_url()],
            vec!["10".to_owned()]
        )
    );
    Ok(())
}

/// A filing listed under two CIKs is asked once, under the lowest by number: `883107` is below
/// `1517413` and above it as text. Mutations 2026-11-28, each red here: the CIKs ordered as
/// text; the highest CIK taken.
#[test]
fn a_manifest_is_asked_under_the_lowest_cik_that_listed_it() -> TestResult {
    let temp = TempDir::new()?;
    let mut index = String::from_utf8_lossy(&index_of("2026-11-10")).into_owned();
    index.push_str(&format!(
        "10-K/A           FASTLY CO-FILER                                               883107      20261110    edgar/data/883107/{FASTLY}.txt\n"
    ));
    let stub = one_day().replacing(
        &index_url("2026-11-10"),
        Reply::Status(OK, index.into_bytes()),
    );
    run(temp.path(), &stub, RUN)??;
    let fastly: Vec<String> = asked_manifests(&stub)
        .into_iter()
        .filter(|url| url.contains(FASTLY))
        .collect();
    assert_eq!(
        (
            fastly,
            rows(
                temp.path(),
                &format!("SELECT lowest_cik FROM filings WHERE accession = '{FASTLY}'")
            )?
        ),
        (
            vec![manifest_url("883107", FASTLY)],
            vec!["883107".to_owned()]
        )
    );
    Ok(())
}

fn dated(store: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    rows(
        store,
        &format!(
            "SELECT acceptance_raw, valid_at, valid_day, valid_tz, observed_at FROM filings
              WHERE accession = '{FASTLY}'"
        ),
    )
}

/// Section 8 row FV2: `ValidTime` is the manifest's acceptance read in New York (17:28:01 EST is
/// 22:28:01Z), and the observation is the archive bound plus the lag (86,741 s). Mutation
/// 2026-11-28, the zone read as UTC: red here.
#[test]
fn a_filing_is_dated_by_its_manifests_acceptance_read_in_new_york() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &one_day(), RUN)??;
    assert_eq!(
        dated(temp.path())?,
        vec![
            "20261110172801|2026-11-10T22:28:01.000000Z|null|null|2026-11-11T22:33:42.000000Z"
                .to_owned()
        ]
    );
    Ok(())
}

/// Section 8 row FV2: no acceptance, or one that does not parse, dates the filing by its filed
/// day in New York, never a midnight instant, and the observation by that day's end; a stated
/// acceptance that does not parse is counted in `filings.acceptance_unread`, an absent one not.
/// Mutation 2026-11-28, the fallback stored as the day's first instant in `valid_at`: red here.
#[test]
fn a_manifest_with_no_acceptance_dates_the_filing_by_the_filed_day_and_never_a_midnight(
) -> TestResult {
    let mut found = Vec::new();
    for page in [
        MANIFEST.replace("<ACCEPTANCE-DATETIME>20261110172801\n", ""),
        MANIFEST.replace(
            "<ACCEPTANCE-DATETIME>20261110172801",
            "<ACCEPTANCE-DATETIME>2026111017",
        ),
        MANIFEST.replace(
            "<ACCEPTANCE-DATETIME>20261110172801",
            "<ACCEPTANCE-DATETIME>20261110250000",
        ),
    ] {
        let temp = TempDir::new()?;
        let stub = one_day().replacing(&fastly_url(), Reply::Status(OK, page.into_bytes()));
        let report = run(temp.path(), &stub, RUN)??;
        found.push((
            dated(temp.path())?,
            report.value["filings"]["acceptance_unread"].clone(),
        ));
    }
    let day = |raw: &str| {
        vec![format!(
            "{raw}|null|2026-11-10|America/New_York|2026-11-12T05:05:40.999999Z"
        )]
    };
    assert_eq!(
        found,
        vec![
            (day("null"), serde_json::json!(0)),
            (day("2026111017"), serde_json::json!(1)),
            (day("20261110250000"), serde_json::json!(1)),
        ]
    );
    Ok(())
}

/// An on-time row (its `Date Filed` is its index day) is observed from that day's start, a late
/// row from its end, each plus the lag (section 12.3). Mutation 2026-11-28, the row's `Date
/// Filed` not handed to the bound: red here.
#[test]
fn an_on_time_row_is_observed_from_its_index_days_start_and_a_late_row_from_its_end() -> TestResult
{
    let early = fastly_page(|page| page.replace(EARLY.0, EARLY.1));
    let late = String::from_utf8_lossy(&index_of("2026-11-10")).replace("20261110 ", "20261109 ");
    let mut found = Vec::new();
    for stub in [
        one_day().replacing(&fastly_url(), early.clone()),
        one_day().replacing(&fastly_url(), early.clone()).replacing(
            &index_url("2026-11-10"),
            Reply::Status(OK, late.clone().into_bytes()),
        ),
    ] {
        let temp = TempDir::new()?;
        run(temp.path(), &stub, RUN)??;
        found.extend(rows(
            temp.path(),
            &format!("SELECT observed_at FROM filings WHERE accession = '{FASTLY}'"),
        )?);
    }
    assert_eq!(
        found,
        ["2026-11-11T05:05:41.000000Z", "2026-11-12T05:05:40.999999Z"]
            .map(str::to_owned)
            .to_vec()
    );
    Ok(())
}

/// A filing two index days list is dated by the earliest, and `filings.filed_day` keeps the
/// manifest's own `FILING-DATE`; a manifest whose date is not its row's is counted, not refused
/// (owner decision 2026-11-28, step 11's plan Q7). Mutation 2026-11-28, the latest index day
/// used: red here.
#[test]
fn a_filing_listed_on_two_days_is_dated_by_the_earliest_and_a_differing_filed_day_is_counted(
) -> TestResult {
    let temp = TempDir::new()?;
    let stub = listing_of(&["2026-11-09", "2026-11-10"]).replacing(
        &fastly_url(),
        fastly_page(|page| page.replace(EARLY.0, EARLY.1)),
    );
    let report = run(temp.path(), &stub, RUN)??;
    assert_eq!(
        (
            report.exit,
            rows(
                temp.path(),
                &format!("SELECT filed_day, observed_at FROM filings WHERE accession = '{FASTLY}'")
            )?,
            report.value["filings"]["filed_day_differs"].clone(),
        ),
        (
            0,
            vec!["2026-11-10|2026-11-10T05:05:41.000000Z".to_owned()],
            serde_json::json!(10)
        )
    );
    Ok(())
}

/// Manifests go newest index day first, then by accession (owner decision 2026-11-28, step 11's
/// plan Q6). Mutation 2026-11-28, oldest index day first: red here.
#[test]
fn manifests_are_asked_newest_index_day_first_then_by_accession() -> TestResult {
    let temp = TempDir::new()?;
    let stub = distinct_filings();
    run(temp.path(), &stub, RUN)??;
    let asked: Vec<String> = asked_manifests(&stub)
        .iter()
        .filter_map(|url| url.rsplit('/').next())
        .filter_map(|page| page.strip_suffix("-index-headers.html"))
        .map(str::to_owned)
        .collect();
    let mut expected = Vec::new();
    for text in LISTED.iter().rev() {
        let mut day: Vec<String> = annual_filings()
            .into_iter()
            .map(|(_, accession)| accession.replace("-26-", &format!("-{}-", &text[8..])))
            .collect();
        day.sort();
        day.dedup();
        expected.extend(day);
    }
    assert_eq!(asked, expected);
    Ok(())
}

/// Filings of the trailing days are asked whatever the budget; older days' filings while the
/// manifests this run asked are under it, and a filing past it opens no attempt and is counted
/// `left_open`; the run ends `budget`, exit 8. The template page states `FILING-DATE`
/// 20261110, so every asked filing of another index day counts in `filed_day_differs`. Mutations 2026-11-28, each red here: the budget
/// not compared; `>` for `>=`; the trailing days' filings counted against it.
#[test]
fn older_days_filings_are_asked_up_to_the_budget_and_one_past_it_opens_no_attempt() -> TestResult {
    let mut found = Vec::new();
    for budget in [10, 31] {
        let temp = TempDir::new()?;
        let mut asked = support::ask(temp.path());
        asked.rules.filing_budget = budget;
        let stub = distinct_filings();
        let report = run_ask(&asked, &stub, RUN)??;
        found.push((
            report.exit,
            asked_manifests(&stub).len(),
            rows(
                temp.path(),
                "SELECT budget, planned, closed, left_open, stopped_by, exit FROM runs",
            )?,
            report.value["filings"].clone(),
        ));
    }
    assert_eq!(
        found,
        vec![
            (
                8,
                30,
                vec!["10|0|30|0|budget|8".to_owned()],
                serde_json::json!({"to_ask": 30, "asked": 30, "closed": 30, "left_open": 0, "filed_day_differs": 20, "acceptance_unread": 0, "traffic_pages": 0}),
            ),
            (
                8,
                31,
                vec!["31|9|31|9|budget|8".to_owned()],
                serde_json::json!({"to_ask": 40, "asked": 31, "closed": 31, "left_open": 9, "filed_day_differs": 21, "acceptance_unread": 0, "traffic_pages": 0}),
            ),
        ]
    );
    Ok(())
}

/// Three consecutive traffic 403 answers at the manifest level stop the run as at any other:
/// no fourth manifest attempt, exit 7 (section 12.2). Mutation 2026-11-28, the stop's check
/// before an attempt dropped: red here.
#[test]
fn three_traffic_403_manifests_open_no_fourth_attempt_and_exit_7() -> TestResult {
    let temp = TempDir::new()?;
    let stub = manifests_answering(one_day(), &Reply::Status(403, TRAFFIC_403.to_vec()));
    let refused = run(temp.path(), &stub, RUN)?;
    assert_eq!(
        (
            refused.err().map(|why| why.code().name()),
            asked_manifests(&stub).len(),
            rows(
                temp.path(),
                "SELECT count(*) FROM attempts WHERE kind = 'manifest'"
            )?,
            rows(temp.path(), "SELECT stopped_by, exit FROM runs")?,
        ),
        (
            Some("traffic_stopped"),
            3,
            vec!["3".to_owned()],
            vec!["traffic_403|7".to_owned()]
        )
    );
    Ok(())
}

/// The dry run plans the manifests of the filings the store lists, under the budget, and sends
/// nothing (owner decision 2026-11-28, step 11's plan Q5). Mutation 2026-11-28, the budget not
/// applied to the dry run's manifests: red here.
#[test]
fn a_dry_run_plans_manifests_under_the_budget_and_sends_nothing() -> TestResult {
    let temp = TempDir::new()?;
    run(
        temp.path(),
        &manifests_answering(Stub::sec(), &Reply::Transport),
        RUN,
    )??;
    let mut planned = Vec::new();
    for budget in [3, FILING_BUDGET] {
        let mut dry = support::ask(temp.path());
        dry.dry_run = true;
        dry.rules.filing_budget = budget;
        let stub = Stub::sec();
        let report = run_ask(&dry, &stub, NEXT_RUN)??.value;
        planned.push((
            report["planned"]["manifests"].as_array().map(Vec::len),
            stub.asked().len(),
        ));
    }
    let mut accessions: Vec<String> = annual_filings().into_iter().map(|(_, a)| a).collect();
    accessions.sort();
    accessions.dedup();
    let mut dry = support::ask(temp.path());
    dry.dry_run = true;
    dry.rules.filing_budget = 3;
    let first = run_ask(&dry, &Stub::sec(), NEXT_RUN)??.value["planned"]["manifests"].clone();
    assert_eq!(
        (planned, first),
        (
            vec![(Some(3), 0), (Some(10), 0)],
            serde_json::json!(accessions[..3])
        )
    );
    Ok(())
}

/// A filing `pit` cannot date (a negative lag) closes its attempt failed and ends the run
/// `input_unparseable`, exit 2, with no filing row: never a default instant (row R6).
#[test]
fn a_filing_the_lag_cannot_date_closes_its_attempt_and_ends_the_run_2() -> TestResult {
    let temp = TempDir::new()?;
    let mut asked = support::ask(temp.path());
    asked.lag.seconds = -1;
    let refused = run_ask(&asked, &one_day(), RUN)?;
    assert_eq!(
        (
            refused.err().map(|why| why.code().name()),
            rows(
                temp.path(),
                "SELECT outcome, verdict FROM attempts WHERE kind = 'manifest'"
            )?,
            rows(temp.path(), "SELECT count(*) FROM filings")?,
            rows(temp.path(), "SELECT stopped_by, exit FROM runs")?,
        ),
        (
            Some("input_unparseable"),
            vec!["failed|transient_failure".to_owned()],
            vec!["0".to_owned()],
            vec!["error|2".to_owned()]
        )
    );
    Ok(())
}

/// The committed lag file holds the measured entry (86,741 s, 2026-11-25, section 12.3); a policy
/// without a filings entry is refused, never read as a lag of 0 (row R6), and an absent one is
/// `input_absent`. A negative lag is refused here, before the store, where `pit` would refuse it
/// only after the first manifest was asked. Mutation 2026-11-28, the missing entry read as a lag
/// of 0 s: red here.
#[test]
fn the_committed_lag_policy_holds_the_measured_entry_and_one_without_it_is_refused() -> TestResult {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let temp = TempDir::new()?;
    let negative = temp.path().join("observation-lag.json");
    std::fs::write(
        &negative,
        r#"{"schema": "observation_lag_policy/1", "lags": [{"source": "edgar_filings",
            "provenance": "vendor_archive", "probe_id": "p", "probes": 1, "leaks": 0,
            "seconds": -1}]}"#,
    )?;
    let read = |path: &Path| filingvault::lag::read(path).map_err(|why| why.code().name());
    assert_eq!(
        (
            read(&manifest.join("policy/observation-lag.json")),
            read(&manifest.join("../../news-provider/policy/observation-lag.json")),
            read(&manifest.join("policy/absent.json")),
            read(&negative),
        ),
        (
            Ok(lag()),
            Err("input_unparseable"),
            Err("input_absent"),
            Err("input_unparseable")
        )
    );
    Ok(())
}

/// A `FILING-DATE`, `PERIOD` or `DATE-CHANGED` of 8 digits that is no calendar day refuses the
/// page by name, permanent with its body kept: the run asks every other filing and the next
/// asks none. Before 2026-11-28 each closed transient and ended every run `input_unparseable`
/// at the same filing, the first one asked.
#[test]
fn a_manifest_day_that_is_no_calendar_day_is_refused_and_every_other_filing_is_asked() -> TestResult
{
    let mut found = Vec::new();
    for (from, to) in [
        ("<FILING-DATE>20261110", "<FILING-DATE>20261399"),
        ("<PERIOD>20251231", "<PERIOD>20250231"),
        ("<DATE-CHANGED>20110405", "<DATE-CHANGED>20110431"),
    ] {
        let temp = TempDir::new()?;
        let stub = one_day().replacing(&fastly_url(), fastly_page(|page| page.replace(from, to)));
        let report = run(temp.path(), &stub, RUN)?;
        let refusal = report.as_ref().ok().and_then(|report| {
            report.value["manifests"]
                .as_array()
                .and_then(|rows| rows.iter().find(|row| row["accession"] == FASTLY))
                .map(|row| row["refusal"].clone())
        });
        let next = one_day();
        let again = run(temp.path(), &next, NEXT_RUN)?;
        found.push((
            report
                .map(|report| report.exit)
                .map_err(|why| why.code().name()),
            refusal,
            rows(temp.path(), "SELECT count(*) FROM filings")?,
            again
                .map(|report| report.exit)
                .map_err(|why| why.code().name()),
            asked_manifests(&next).len(),
        ));
    }
    let refused = (
        Ok(8),
        Some(serde_json::json!("manifest_day_unreadable")),
        vec!["9".to_owned()],
        Ok(0),
        0,
    );
    assert_eq!(found, vec![refused.clone(), refused.clone(), refused]);
    Ok(())
}

/// robots.txt is read on the manifest path as on every other: a rule disallowing the filing
/// folders opens no manifest attempt (section 12.2). Mutation 2026-11-28, the manifest's
/// robots check dropped: red here.
#[test]
fn robots_disallowing_the_filing_folders_opens_no_manifest_attempt() -> TestResult {
    let temp = TempDir::new()?;
    let stub = one_day().replacing(
        ROBOTS_URL,
        Reply::Status(
            OK,
            b"User-agent: *\nDisallow: /Archives/edgar/data/\n".to_vec(),
        ),
    );
    let report = run(temp.path(), &stub, RUN)?;
    assert_eq!(
        (
            report.err().map(|why| why.code().name()),
            rows(
                temp.path(),
                "SELECT count(*) FROM attempts WHERE kind = 'manifest'"
            )?,
            asked_manifests(&stub),
        ),
        (
            Some("robots_stopped"),
            vec!["0".to_owned()],
            Vec::<String>::new()
        )
    );
    Ok(())
}

/// A filing whose manifest closed `permanent_failure` leaves the open filings the budget counts:
/// 10 listed, 9 planned. Mutation 2026-11-28, `OPEN` read as every listing: red here.
#[test]
fn a_filing_whose_manifest_failed_for_good_leaves_the_budget_count() -> TestResult {
    let temp = TempDir::new()?;
    let stub = one_day()
        .documents_failing()
        .replacing(&fastly_url(), Reply::Status(404, b"Not Found".to_vec()));
    run(temp.path(), &stub, RUN)??;
    assert_eq!(
        rows(temp.path(), "SELECT planned FROM runs")?,
        vec!["9".to_owned()]
    );
    Ok(())
}

/// Two rows of one filing on its earliest index day: the lowest CIK's row, whose CIK names the
/// url, is the one whose `Date Filed` dates it (step 11's plan Q7 and Q13). Its 20261109 is a
/// late row, so the observation runs from the day's end and the filed day differs. Mutation
/// 2026-11-28, the planner keeping an accession's last row: red here.
#[test]
fn the_lowest_ciks_row_of_the_earliest_day_dates_a_filing_two_ciks_list() -> TestResult {
    let temp = TempDir::new()?;
    let mut index = String::from_utf8_lossy(&index_of("2026-11-10")).into_owned();
    index.push_str(&format!(
        "10-K/A           FASTLY CO-FILER                                               883107      20261109    edgar/data/883107/{FASTLY}.txt\n"
    ));
    let stub = one_day()
        .replacing(
            &index_url("2026-11-10"),
            Reply::Status(OK, index.into_bytes()),
        )
        .replacing(
            &manifest_url("883107", FASTLY),
            fastly_page(|page| page.replace(EARLY.0, EARLY.1)),
        );
    let report = run(temp.path(), &stub, RUN)??;
    assert_eq!(
        (
            rows(
                temp.path(),
                &format!("SELECT observed_at FROM filings WHERE accession = '{FASTLY}'")
            )?,
            report.value["filings"]["filed_day_differs"].clone(),
        ),
        (
            vec!["2026-11-12T05:05:40.999999Z".to_owned()],
            serde_json::json!(1)
        )
    );
    Ok(())
}

/// `attempts.rules_version` is the sha256 of the rules file's bytes (section 12.4); the stub
/// runs' rules carry a fixed digest, so only this reads the committed file. Mutation 2026-11-28,
/// the version a constant: red here.
#[test]
fn the_rules_version_is_the_sha256_of_the_files_bytes() -> TestResult {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("rules/filingvault.rules.json");
    let read = filingvault::rules::read(&path)?;
    assert_eq!(
        read.version,
        canon::FileDigest::of(&std::fs::read(&path)?).hex()
    );
    Ok(())
}
