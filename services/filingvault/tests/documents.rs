//! The document level of `filings collect` over a stub `Exchange` (architecture.md sections 12.2
//! and 12.3): the primary document's attempt, its blob, and the close of its row and its filing.

mod support;

use std::path::Path;

use support::*;
use tempfile::TempDir;

const FASTLY: &str = "0001517413-26-000357";
const FASTLY_CIK: &str = "1517413";
const TRAFFIC_403: &[u8] = b"<html><body>Request Rate Threshold Exceeded</body></html>";
const ACCESS_DENIED: &[u8] = b"<Error><Code>AccessDenied</Code></Error>";
/// A compressible body, so its stored size differs from its length.
const BODY: &[u8] =
    b"<html><body>10-K/A 10-K/A 10-K/A 10-K/A 10-K/A 10-K/A 10-K/A 10-K/A</body></html>";

fn fastly_document() -> String {
    document_url(FASTLY_CIK, FASTLY)
}

fn one_day() -> Stub {
    listing_of(&["2026-11-10"])
}

/// Fastly's `documents.seq`, its filing's `closed_seq` and its document attempts' verdicts.
fn fastly_close(store: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    rows(
        store,
        &format!(
            "SELECT d.seq IS NOT NULL, f.closed_seq IS NOT NULL, f.closed_seq = d.seq,
                    (SELECT group_concat(verdict) FROM attempts
                      WHERE kind = 'document' AND target = '{FASTLY}/{PRIMARY}')
               FROM documents d JOIN filings f ON f.accession = d.accession
              WHERE d.accession = '{FASTLY}'"
        ),
    )
}

fn fastly_row(report: &serde_json::Value) -> serde_json::Value {
    report["documents"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["accession"] == FASTLY))
        .cloned()
        .unwrap_or_default()
}

/// A usable primary document is stored as a blob whose row records the size on disk, and it
/// closes its row and its filing in the attempt's transaction. Mutations 2026-11-28, each red
/// here: `closed_seq` not written; the payload's length written as the stored size; the phase
/// `Index` for a document.
#[test]
fn a_usable_primary_document_is_stored_and_closes_its_filing() -> TestResult {
    let temp = TempDir::new()?;
    let stub = one_day().replacing(&fastly_document(), Reply::Status(OK, BODY.to_vec()));
    let report = run(temp.path(), &stub, RUN)??;
    let digest = canon::FileDigest::of(BODY).hex().to_owned();
    let stored = rows(
        temp.path(),
        &format!(
            "SELECT a.kind, a.target, a.verdict, a.rules_version, a.forms, b.bytes, b.stored_bytes
               FROM attempts a JOIN blobs b ON b.digest = a.raw_blob
              WHERE a.raw_blob = '{digest}'"
        ),
    )?;
    let on_disk = std::fs::metadata(
        temp.path()
            .join("blobs/sha256")
            .join(&digest[..2])
            .join(&digest[2..4])
            .join(format!("{digest}.zst")),
    )?
    .len();
    let phases: Vec<&str> = stub
        .asked()
        .iter()
        .zip(stub.phases.borrow().iter())
        .filter(|(url, _)| **url == fastly_document())
        .map(|(_, phase)| *phase)
        .collect();
    assert_eq!(
        (
            report.exit,
            fastly_row(&report.value)["verdict"].clone(),
            stored,
            fastly_close(temp.path())?,
            phases,
        ),
        (
            0,
            serde_json::json!("usable"),
            vec![format!(
                "document|{FASTLY}/{PRIMARY}|usable|null|null|{}|{on_disk}",
                BODY.len()
            )],
            vec!["1|1|1|usable".to_owned()],
            vec!["document"],
        )
    );
    Ok(())
}

/// The document is asked in the folder its manifest was read under, the lowest listed CIK.
/// Mutation 2026-11-28, the highest CIK taken: red here.
#[test]
fn a_primary_document_is_asked_in_its_manifests_folder_under_the_lowest_cik() -> TestResult {
    let temp = TempDir::new()?;
    let mut index = String::from_utf8_lossy(&index_of("2026-11-10")).into_owned();
    index.push_str(&format!(
        "FASTLY CO-FILER                                               10-K/A           883107      20261110    edgar/data/883107/{FASTLY}.txt\n"
    ));
    let stub = one_day().replacing(
        &index_url("2026-11-10"),
        Reply::Status(OK, index.into_bytes()),
    );
    run(temp.path(), &stub, RUN)??;
    let fastly: Vec<String> = asked_documents(&stub)
        .into_iter()
        .filter(|url| url.contains(&FASTLY.replace('-', "")))
        .collect();
    assert_eq!(fastly, vec![document_url("883107", FASTLY)]);
    Ok(())
}

/// A 404 and a 403 with `AccessDenied` close the row and the filing `permanent_failure`, and the
/// next run asks nothing of it. Mutation 2026-11-28, `closed_seq` set on `usable` only: red here.
#[test]
fn a_document_answering_access_denied_or_404_closes_its_filing_not_held() -> TestResult {
    let mut found = Vec::new();
    for reply in [
        Reply::Status(403, ACCESS_DENIED.to_vec()),
        Reply::Status(404, b"<Error><Code>NoSuchKey</Code></Error>".to_vec()),
    ] {
        let temp = TempDir::new()?;
        let report = run(
            temp.path(),
            &one_day().replacing(&fastly_document(), reply),
            RUN,
        )??;
        let next = one_day();
        run(temp.path(), &next, NEXT_RUN)??;
        found.push((
            report.exit,
            fastly_close(temp.path())?,
            asked_documents(&next),
        ));
    }
    let closed = (
        8,
        vec!["1|1|1|permanent_failure".to_owned()],
        Vec::<String>::new(),
    );
    assert_eq!(found, vec![closed.clone(), closed]);
    Ok(())
}

/// A transient answer leaves the row and the filing open, and the next run asks the document
/// alone and closes it, counting no traffic page. Mutations, each red here: a transient answer
/// setting `seq` (2026-11-28); every transient document answer counted a traffic page (2026-11-29).
#[test]
fn a_transient_document_leaves_its_filing_open_and_is_asked_next_run() -> TestResult {
    let temp = TempDir::new()?;
    let first = run(
        temp.path(),
        &one_day().replacing(&fastly_document(), Reply::Transport),
        RUN,
    )??;
    let open = fastly_close(temp.path())?;
    let next = one_day();
    run(temp.path(), &next, NEXT_RUN)??;
    assert_eq!(
        (
            first.exit,
            open,
            asked_documents(&next),
            fastly_close(temp.path())?,
            first.value["filings"]["traffic_pages"].clone(),
        ),
        (
            8,
            vec!["0|0|null|transient_failure".to_owned()],
            vec![fastly_document()],
            vec!["1|1|1|transient_failure,usable".to_owned()],
            serde_json::json!(0),
        )
    );
    Ok(())
}

/// First sighting wins: a held document is not asked again, its first blob stays, and a closed
/// filing is not planned. Mutation 2026-11-28, `filings_to_ask` planning a closed filing: red
/// here.
#[test]
fn a_held_document_is_not_asked_again() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &one_day(), RUN)??;
    let blobs = rows(
        temp.path(),
        "SELECT raw_blob FROM attempts WHERE kind = 'document' ORDER BY seq",
    )?;
    let next = one_day();
    let second = run(temp.path(), &next, NEXT_RUN)??;
    assert_eq!(
        (
            asked_documents(&next),
            second.value["filings"]["to_ask"].clone(),
            second.value["filings"]["asked"].clone(),
            rows(
                temp.path(),
                "SELECT raw_blob FROM attempts WHERE kind = 'document' ORDER BY seq",
            )?,
        ),
        (
            Vec::<String>::new(),
            serde_json::json!(0),
            serde_json::json!(0),
            blobs
        )
    );
    Ok(())
}

/// A body over the limit is stored cut, `truncated` 1, and closes its row `permanent_failure`
/// (section 12.3). Mutation 2026-11-28, a permanent failure of a document read `usable`: red here.
#[test]
fn a_document_over_the_limit_is_stored_cut_and_closes_its_filing() -> TestResult {
    let temp = TempDir::new()?;
    let cut = b"<html><body>cut at the limit".to_vec();
    let stub = one_day().replacing(&fastly_document(), Reply::OverLimit(cut.clone()));
    let report = run(temp.path(), &stub, RUN)??;
    let digest = canon::FileDigest::of(&cut).hex().to_owned();
    assert_eq!(
        (
            report.exit,
            fastly_row(&report.value)["truncated"].clone(),
            rows(
                temp.path(),
                &format!(
                    "SELECT truncated, raw_blob = '{digest}' FROM attempts WHERE kind = 'document'
                        AND target = '{FASTLY}/{PRIMARY}'"
                )
            )?,
            fastly_close(temp.path())?,
        ),
        (
            8,
            serde_json::json!(true),
            vec!["1|1".to_owned()],
            vec!["1|1|1|permanent_failure".to_owned()],
        )
    );
    Ok(())
}

/// A 200 with an empty body is refused `document_empty`, never read `usable`, and counts no
/// traffic page (row R6). Mutations, each red here: the empty check dropped (2026-11-28); every
/// refusal counted a traffic page (2026-11-29).
#[test]
fn an_empty_200_document_is_refused_by_name_and_never_held() -> TestResult {
    let temp = TempDir::new()?;
    let stub = one_day().replacing(&fastly_document(), Reply::Status(OK, Vec::new()));
    let report = run(temp.path(), &stub, RUN)??;
    let row = fastly_row(&report.value);
    assert_eq!(
        (
            report.exit,
            row["verdict"].clone(),
            row["refusal"].clone(),
            fastly_close(temp.path())?,
            report.value["filings"]["traffic_pages"].clone(),
        ),
        (
            8,
            serde_json::json!("permanent_failure"),
            serde_json::json!("document_empty"),
            vec!["1|1|1|permanent_failure".to_owned()],
            serde_json::json!(0),
        )
    );
    Ok(())
}

/// A filing whose manifest an earlier run held asks only its document. Mutation 2026-11-28,
/// `held` ignored so the manifest is asked again: red here (the second insert fails the close).
#[test]
fn a_filing_held_by_an_earlier_run_asks_only_its_document() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &one_day().documents_failing(), RUN)??;
    let next = one_day();
    let second = run(temp.path(), &next, NEXT_RUN)??;
    let manifests = next
        .asked()
        .into_iter()
        .filter(|url| url.ends_with("-index-headers.html"))
        .count();
    assert_eq!(
        (
            second.exit,
            manifests,
            asked_documents(&next).len(),
            second.value["filings"]["closed"].clone()
        ),
        (0, 0, 10, serde_json::json!(10))
    );
    Ok(())
}

/// Each filing's manifest is followed by its document, newest index day first, then accession
/// (section 12.2, "One run, in order"). Mutation 2026-11-28, every manifest asked before any
/// document: red here.
#[test]
fn each_manifest_is_followed_by_its_document_newest_index_day_first() -> TestResult {
    let temp = TempDir::new()?;
    let stub = listing_of(&["2026-11-09", "2026-11-10"]).replacing(
        &index_url("2026-11-10"),
        Reply::Status(OK, distinct_index("2026-11-10")),
    );
    run(temp.path(), &stub, RUN)??;
    let filings: Vec<String> = stub
        .asked()
        .into_iter()
        .filter(|url| url.starts_with("https://www.sec.gov/Archives/edgar/data/"))
        .collect();
    let mut expected = Vec::new();
    for text in ["2026-11-10", "2026-11-09"] {
        let mut day: Vec<(String, String)> = annual_filings()
            .into_iter()
            .map(|(cik, accession)| {
                let accession = if text == "2026-11-10" {
                    accession.replace("-26-", "-10-")
                } else {
                    accession
                };
                (accession, cik)
            })
            .collect();
        day.sort();
        day.dedup_by(|left, right| left.0 == right.0);
        for (accession, cik) in day {
            expected.push(manifest_url(&cik, &accession));
            expected.push(document_url(&cik, &accession));
        }
    }
    assert_eq!(filings, expected);
    Ok(())
}

/// Three consecutive traffic 403 documents, or 200 traffic pages (owner decision 2026-11-29),
/// stop the run with no fourth attempt, exit 7. Mutations, each red here: the stop's check
/// before an attempt dropped (2026-11-28); a document traffic page resetting the count (11-29).
#[test]
fn three_traffic_403_or_page_documents_open_no_fourth_attempt_and_exit_7() -> TestResult {
    let page = format!(
        "<html><head><title>SEC.gov | {}</title></head></html>",
        sec_edgar::TRAFFIC_PAGE_PHRASES[0]
    );
    let mut found = Vec::new();
    for reply in [
        Reply::Status(403, TRAFFIC_403.to_vec()),
        Reply::Status(OK, page.into_bytes()),
    ] {
        let temp = TempDir::new()?;
        run(temp.path(), &one_day().documents_failing(), RUN)??;
        let stub = documents_answering(one_day(), &reply);
        let refused = run(temp.path(), &stub, NEXT_RUN)?;
        found.push((
            refused.err().map(|why| why.code().name()),
            asked_documents(&stub).len(),
            rows(
                temp.path(),
                "SELECT stopped_by, exit FROM runs ORDER BY started_at DESC LIMIT 1",
            )?,
        ));
    }
    let stopped = (Some("traffic_stopped"), 3, vec!["traffic_403|7".to_owned()]);
    assert_eq!(found, vec![stopped.clone(), stopped]);
    Ok(())
}

/// A document path robots.txt disallows opens no attempt and stops the run `robots`, as a day
/// and a manifest do (Q5 of step 12's plan). Mutation 2026-11-28, the check dropped: red here.
#[test]
fn robots_disallowing_a_document_path_opens_no_document_attempt() -> TestResult {
    let temp = TempDir::new()?;
    let folder = format!(
        "/Archives/edgar/data/{FASTLY_CIK}/{}/fsly",
        FASTLY.replace('-', "")
    );
    let stub = one_day().replacing(
        ROBOTS_URL,
        Reply::Status(
            OK,
            format!("User-agent: *\nDisallow: {folder}\n").into_bytes(),
        ),
    );
    let refused = run(temp.path(), &stub, RUN)?;
    assert_eq!(
        (
            refused.err().map(|why| why.code().name()),
            asked_documents(&stub).contains(&fastly_document()),
            rows(
                temp.path(),
                &format!(
                    "SELECT count(*) FROM attempts WHERE kind = 'document'
                        AND target = '{FASTLY}/{PRIMARY}'"
                )
            )?,
        ),
        (Some("robots_stopped"), false, vec!["0".to_owned()])
    );
    Ok(())
}

/// The budget counts filings this run asked, a manifest and its document once. Mutation
/// 2026-11-28, each attempt counted: red here.
#[test]
fn the_budget_counts_a_filing_once_for_its_manifest_and_its_document() -> TestResult {
    let temp = TempDir::new()?;
    let mut asked = support::ask(temp.path());
    asked.rules.filing_budget = 31;
    let stub = distinct_filings();
    let report = run_ask(&asked, &stub, RUN)??;
    let manifests = stub
        .asked()
        .into_iter()
        .filter(|url| url.ends_with("-index-headers.html"))
        .count();
    assert_eq!(
        (
            manifests,
            asked_documents(&stub).len(),
            report.value["filings"]["asked"].clone()
        ),
        (31, 31, serde_json::json!(31))
    );
    Ok(())
}

/// A filing closed by its document leaves the count the budget reads, so the next run asks an
/// older day. Mutation 2026-11-28, `OPEN` as at `8267d26` (a closed document ignored): red here.
#[test]
fn a_closed_filing_leaves_the_budget_count_and_the_older_days_go_on() -> TestResult {
    let temp = TempDir::new()?;
    let mut asked = support::ask(temp.path());
    asked.rules.filing_budget = 10;
    run_ask(&asked, &distinct_filings(), RUN)??;
    let next = distinct_filings();
    run_ask(&asked, &next, NEXT_RUN)??;
    assert_eq!(
        asked_days(&next),
        ["2026-11-11", "2026-11-10", "2026-11-09", "2026-11-06"]
            .map(str::to_owned)
            .to_vec()
    );
    Ok(())
}

/// A primary document name no url can carry refuses the manifest by name, so no document is
/// asked and the run goes on (Q4 of step 12's plan). Mutation 2026-11-28, the refusal dropped:
/// red here (the run ends `input_unparseable`).
#[test]
fn a_primary_document_name_no_url_can_carry_refuses_the_manifest() -> TestResult {
    let temp = TempDir::new()?;
    let page = MANIFEST.replace(
        "&lt;FILENAME&gt;fsly-20251231.htm\n",
        "&lt;FILENAME&gt;fsly?20251231.htm\n",
    );
    let stub = one_day().replacing(
        &manifest_url(FASTLY_CIK, FASTLY),
        Reply::Status(OK, page.into_bytes()),
    );
    let report = run(temp.path(), &stub, RUN)??;
    let refusal = report.value["manifests"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["accession"] == FASTLY))
        .map(|row| row["refusal"].clone())
        .unwrap_or_default();
    assert_eq!(
        (
            report.exit,
            refusal,
            asked_documents(&stub).len(),
            rows(
                temp.path(),
                &format!("SELECT count(*) FROM filings WHERE accession = '{FASTLY}'")
            )?,
        ),
        (
            8,
            serde_json::json!("primary_document_unaddressable"),
            9,
            vec!["0".to_owned()]
        )
    );
    Ok(())
}

/// The dry run plans the open documents of held manifests and sends nothing. Mutation
/// 2026-11-28, the documents left out of the plan: red here.
#[test]
fn a_dry_run_plans_the_documents_of_held_manifests_and_sends_nothing() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &one_day().documents_failing(), RUN)??;
    let mut dry = support::ask(temp.path());
    dry.dry_run = true;
    let stub = Stub::default();
    let report = run_ask(&dry, &stub, NEXT_RUN)??.value;
    let mut expected: Vec<String> = annual_filings()
        .into_iter()
        .map(|(_, accession)| format!("{accession}/{PRIMARY}"))
        .collect();
    expected.sort();
    expected.dedup();
    assert_eq!(
        (
            report["planned"]["manifests"].clone(),
            report["planned"]["documents"].clone(),
            stub.asked().len()
        ),
        (serde_json::json!([]), serde_json::json!(expected), 0)
    );
    Ok(())
}

/// `runs.closed` counts the filings a run closed by either level, and `left_open` no filing
/// whose document the run asked. Mutations 2026-11-28, each red here: `closed` counting manifests
/// only; `left_open` counting a filing whose document this run asked.
#[test]
fn a_run_reports_its_documents_closed_and_left_open() -> TestResult {
    let temp = TempDir::new()?;
    let failing = || one_day().replacing(&fastly_document(), Reply::Transport);
    run(temp.path(), &failing(), RUN)??;
    run(temp.path(), &failing(), NEXT_RUN)??;
    run(temp.path(), &one_day(), "2026-11-14T06:10:00Z")??;
    assert_eq!(
        rows(
            temp.path(),
            "SELECT closed, left_open FROM runs ORDER BY started_at"
        )?,
        ["9|0", "0|0", "1|0"].map(str::to_owned).to_vec()
    );
    Ok(())
}

/// One traffic 403 on a document is transient: the row and its filing stay open, and its body,
/// holding a traffic phrase, counts no 200 traffic page. Mutation 2026-11-29, every transient
/// document answer counted a traffic page: red here.
#[test]
fn a_traffic_403_document_leaves_its_filing_open() -> TestResult {
    let temp = TempDir::new()?;
    let stub = one_day().replacing(&fastly_document(), Reply::Status(403, TRAFFIC_403.to_vec()));
    let report = run(temp.path(), &stub, RUN)??;
    assert_eq!(
        (
            fastly_close(temp.path())?,
            report.value["filings"]["traffic_pages"].clone(),
        ),
        (
            vec!["0|0|null|transient_failure".to_owned()],
            serde_json::json!(0),
        )
    );
    Ok(())
}

/// A filing an earlier run held counts against the budget for its document: at budget 21, the
/// 50 held filings ask the 30 exempt days' documents and hold back the 20 older ones.
#[test]
fn held_filings_count_against_the_budget() -> TestResult {
    let temp = TempDir::new()?;
    let mut asked = support::ask(temp.path());
    asked.rules.filing_budget = 50;
    run_ask(&asked, &distinct_filings().documents_failing(), RUN)??;
    asked.rules.filing_budget = 21;
    let next = distinct_filings();
    let report = run_ask(&asked, &next, NEXT_RUN)??;
    assert_eq!(
        (
            asked_documents(&next).len(),
            report.value["filings"]["asked"].clone()
        ),
        (30, serde_json::json!(30))
    );
    Ok(())
}

/// The dry run plans what the run asks: at budget 21, 30 of 50 held filings' documents.
#[test]
fn a_dry_run_counts_held_filings_against_the_budget() -> TestResult {
    let temp = TempDir::new()?;
    let mut asked = support::ask(temp.path());
    asked.rules.filing_budget = 50;
    run_ask(&asked, &distinct_filings().documents_failing(), RUN)??;
    asked.rules.filing_budget = 21;
    asked.dry_run = true;
    let report = run_ask(&asked, &Stub::default(), NEXT_RUN)??.value;
    assert_eq!(
        report["planned"]["documents"].as_array().map(Vec::len),
        Some(30)
    );
    Ok(())
}

/// `filings.asked` counts a filing at its first finished turn: a deadline before a manifest's
/// turn, or before a held filing's document turn, leaves that filing uncounted (review of PR
/// #103: it counted one filing more than `manifests[]` held).
#[test]
fn a_filing_the_run_stopped_before_is_not_counted_asked() -> TestResult {
    let unasked = TempDir::new()?;
    let manifest = one_day().past_deadline(&manifest_url(FASTLY_CIK, FASTLY));
    let first = run(unasked.path(), &manifest, RUN)??.value;
    let held = TempDir::new()?;
    run(held.path(), &one_day().documents_failing(), RUN)??;
    let document = one_day().past_deadline(&fastly_document());
    let next = run(held.path(), &document, NEXT_RUN)??.value;
    let length = |report: &serde_json::Value, rows: &str| {
        serde_json::json!(report[rows].as_array().map_or(0, Vec::len))
    };
    assert_eq!(
        (
            first["filings"]["asked"].clone(),
            next["filings"]["asked"].clone()
        ),
        (length(&first, "manifests"), length(&next, "documents"))
    );
    Ok(())
}

/// A 200 holding either phrase of SEC's traffic pages is not the file: a transient failure named
/// `document_traffic_page`, counted, never held, and the next run asks the document again and
/// closes it (owner decision 2026-11-28). Mutations 2026-11-28, each red here: the page read
/// `permanent_failure`; the page not counted.
#[test]
fn a_200_traffic_page_document_is_transient_counted_and_asked_next_run() -> TestResult {
    let mut found = Vec::new();
    for phrase in sec_edgar::TRAFFIC_PAGE_PHRASES {
        let temp = TempDir::new()?;
        let page = format!("<html><head><title>SEC.gov | {phrase}</title></head></html>");
        let stub = one_day().replacing(&fastly_document(), Reply::Status(OK, page.into_bytes()));
        let report = run(temp.path(), &stub, RUN)??;
        let open = fastly_close(temp.path())?;
        let next = one_day();
        run(temp.path(), &next, NEXT_RUN)??;
        let row = fastly_row(&report.value);
        found.push((
            report.exit,
            row["verdict"].clone(),
            row["refusal"].clone(),
            report.value["filings"]["traffic_pages"].clone(),
            open,
            asked_documents(&next),
            fastly_close(temp.path())?,
        ));
    }
    let transient = (
        8,
        serde_json::json!("transient_failure"),
        serde_json::json!("document_traffic_page"),
        serde_json::json!(1),
        vec!["0|0|null|transient_failure".to_owned()],
        vec![fastly_document()],
        vec!["1|1|1|transient_failure,usable".to_owned()],
    );
    assert_eq!(found, vec![transient.clone(), transient]);
    Ok(())
}

/// A document that only reads like a traffic page, holding neither whole phrase, is the file: it
/// closes its filing and counts no traffic page. Mutation 2026-11-28, every non-empty 200 read
/// as a traffic page: red here.
#[test]
fn a_200_document_without_a_traffic_phrase_closes_its_filing() -> TestResult {
    let temp = TempDir::new()?;
    let body = b"<html><body><p>Our edge platform rate-limits automated tools whose request \
        rate exceeds a threshold.</p></body></html>";
    let stub = one_day().replacing(&fastly_document(), Reply::Status(OK, body.to_vec()));
    let report = run(temp.path(), &stub, RUN)??;
    assert_eq!(
        (
            report.exit,
            report.value["filings"]["traffic_pages"].clone(),
            fastly_close(temp.path())?,
        ),
        (0, serde_json::json!(0), vec!["1|1|1|usable".to_owned()])
    );
    Ok(())
}

/// Bitmine's `documents` rows in page order: file, type, sequence, held or closed, and whether the
/// row's close is the filing's `closed_seq`.
fn bitmine_rows(store: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    rows(
        store,
        &format!(
            "SELECT d.file, d.type, d.sequence, d.seq IS NOT NULL, coalesce(d.seq = f.closed_seq, 0)
               FROM documents d JOIN filings f ON f.accession = d.accession
              WHERE d.accession = '{BITMINE}' ORDER BY d.sequence"
        ),
    )
}

/// The urls of Bitmine's folder a stub was asked, its manifest included, in order.
fn asked_bitmine(stub: &Stub) -> Vec<String> {
    let folder = BITMINE.replace('-', "");
    stub.asked()
        .into_iter()
        .filter(|url| url.contains(&folder))
        .collect()
}

/// A 10-K's manifest holds one `documents` row for its primary document and one for its EX-21,
/// asked in `SEQUENCE` order, and the filing closes at the second close (owner decision
/// 2026-11-30, the ask order). Mutation 2026-11-30, the exhibit loop of `insert_filed` cut to the
/// primary: red here.
#[test]
fn a_10k_manifest_holds_its_primary_and_its_ex21_and_closes_after_both() -> TestResult {
    let temp = TempDir::new()?;
    let stub = with_bitmine(one_day(), str::to_owned);
    run(temp.path(), &stub, RUN)??;
    assert_eq!(
        (bitmine_rows(temp.path())?, asked_bitmine(&stub)),
        (
            vec![
                format!("{BITMINE_PRIMARY}|10-K|1|1|0"),
                format!("{BITMINE_EX21}|EX-21|3|1|1"),
            ],
            vec![
                manifest_url(BITMINE_CIK, BITMINE),
                bitmine_url(BITMINE_PRIMARY),
                bitmine_url(BITMINE_EX21),
            ]
        )
    );
    Ok(())
}

/// A filing whose primary document is held and whose EX-21 failed in transit stays open, and the
/// next run asks the EX-21 alone: no manifest, no primary document. Mutation 2026-11-30,
/// `OPEN_DOCUMENTS`' `d.seq IS NULL` dropped: red here.
#[test]
fn a_filing_whose_exhibit_failed_asks_only_its_exhibit_next_run() -> TestResult {
    let temp = TempDir::new()?;
    let first = with_bitmine(one_day(), str::to_owned)
        .replacing(&bitmine_url(BITMINE_EX21), Reply::Transport);
    run(temp.path(), &first, RUN)??;
    let open = bitmine_rows(temp.path())?;
    let next = with_bitmine(one_day(), str::to_owned);
    run(temp.path(), &next, NEXT_RUN)??;
    assert_eq!(
        (open, asked_bitmine(&next), bitmine_rows(temp.path())?),
        (
            vec![
                format!("{BITMINE_PRIMARY}|10-K|1|1|0"),
                format!("{BITMINE_EX21}|EX-21|3|0|0"),
            ],
            vec![bitmine_url(BITMINE_EX21)],
            vec![
                format!("{BITMINE_PRIMARY}|10-K|1|1|0"),
                format!("{BITMINE_EX21}|EX-21|3|1|1"),
            ]
        )
    );
    Ok(())
}

/// A selected exhibit whose name no url can carry refuses the manifest `exhibit_unaddressable`,
/// as an unaddressable primary does (owner decision 2026-11-30): no filing row, nothing asked in
/// its folder after the manifest, and every other filing still asked. Mutation 2026-11-30, the
/// check dropped (the run then ends `input_unparseable`): red here.
#[test]
fn an_exhibit_name_no_url_can_carry_refuses_its_manifest() -> TestResult {
    let temp = TempDir::new()?;
    let stub = with_bitmine(one_day(), |page| {
        page.replace(BITMINE_EX21, "bmnr-ex21+subsidiaries.htm")
    });
    let report = run(temp.path(), &stub, RUN)??;
    let refusal = report.value["manifests"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["accession"] == BITMINE))
        .map(|row| (row["verdict"].clone(), row["refusal"].clone()));
    assert_eq!(
        (
            report.exit,
            refusal,
            rows(
                temp.path(),
                &format!("SELECT count(*) FROM filings WHERE accession = '{BITMINE}'")
            )?,
            asked_bitmine(&stub),
            asked_documents(&stub).len(),
        ),
        (
            8,
            Some((
                serde_json::json!("permanent_failure"),
                serde_json::json!("exhibit_unaddressable")
            )),
            vec!["0".to_owned()],
            vec![manifest_url(BITMINE_CIK, BITMINE)],
            9,
        )
    );
    Ok(())
}

/// A wider exhibit list adds no row and no request to a filing whose manifest is held: rows are
/// written once, at the manifest's commit (owner decision 2026-11-30). The two runs carry two
/// rules versions. No mutation of the step's code turns it red: it pins the decision.
#[test]
fn a_wider_exhibit_list_adds_no_row_and_no_request_to_a_held_filing() -> TestResult {
    let temp = TempDir::new()?;
    let stub = || with_bitmine(one_day(), str::to_owned);
    let mut narrow = ask(temp.path());
    narrow.rules.exhibits = exhibits(&[]);
    narrow.rules.version = canon::FileDigest::of(b"the narrow rules").hex().to_owned();
    run_ask(&narrow, &stub(), RUN)??;
    let closed = bitmine_rows(temp.path())?;
    let mut wide = ask(temp.path());
    wide.rules.version = canon::FileDigest::of(b"the wide rules").hex().to_owned();
    let later = stub();
    run_ask(&wide, &later, NEXT_RUN)??;
    let manifest_versions = format!(
        "SELECT rules_version FROM attempts WHERE kind = 'manifest' AND target = '{BITMINE}'"
    );
    assert_eq!(
        (
            closed.clone(),
            asked_bitmine(&later),
            bitmine_rows(temp.path())?,
            rows(temp.path(), &manifest_versions)?,
        ),
        (
            vec![format!("{BITMINE_PRIMARY}|10-K|1|1|1")],
            Vec::<String>::new(),
            closed,
            vec![narrow.rules.version.clone()],
        )
    );
    Ok(())
}

/// The dry run plans every open file of a filing, in `SEQUENCE` order: both of Bitmine's files
/// after both failed in transit (review of PR #117, 2026-11-30). Mutation 2026-11-30,
/// `filing_plan` taking the first open file only: red here.
#[test]
fn a_dry_run_plans_every_open_file_of_a_filing_in_sequence_order() -> TestResult {
    let temp = TempDir::new()?;
    run(
        temp.path(),
        &with_bitmine(one_day(), str::to_owned).documents_failing(),
        RUN,
    )??;
    let mut dry = support::ask(temp.path());
    dry.dry_run = true;
    let report = run_ask(&dry, &Stub::default(), NEXT_RUN)??.value;
    let planned: Vec<String> = report["planned"]["documents"]
        .as_array()
        .map(|all| {
            all.iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|path| path.starts_with(BITMINE))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        planned,
        vec![
            format!("{BITMINE}/{BITMINE_PRIMARY}"),
            format!("{BITMINE}/{BITMINE_EX21}"),
        ]
    );
    Ok(())
}

/// The primary is asked first even when its name sorts after its exhibit's, as on
/// `10-k_alphatime.html` and `10-ka_solesence.html` (review of PR #117, 2026-11-30). Mutation
/// 2026-11-30, `OPEN_DOCUMENTS` ordered by file alone: red here.
#[test]
fn the_primary_is_asked_first_when_its_name_sorts_after_an_exhibits() -> TestResult {
    let temp = TempDir::new()?;
    let renamed = "zz-bmnr-20260831.htm";
    let stub = with_bitmine(one_day(), |page| page.replace(BITMINE_PRIMARY, renamed));
    run(temp.path(), &stub, RUN)??;
    assert_eq!(
        asked_bitmine(&stub),
        vec![
            manifest_url(BITMINE_CIK, BITMINE),
            bitmine_url(renamed),
            bitmine_url(BITMINE_EX21),
        ]
    );
    Ok(())
}
