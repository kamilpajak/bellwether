//! `sections extract`, the cut in `filings show`, and `sections check` (architecture.md section
//! 12.4), over stores the collector wrote through a stub. Every document is synthetic: no filing
//! text enters the repository.

mod support;

use std::path::Path;

use filing_contract::section::{Method, Methods, Rules, Span};
use filingvault::sections::{self, check, check_pool, extract, in_pool, Check, Extract};
use filingvault::show::{show, Asked, Shown};
use filingvault::trust::Trust;
use serde_json::{json, Value};
use support::*;
use tempfile::TempDir;

const NOW: &str = "2026-12-01T00:00:00Z";
const EXTRACTED: &str = "2026-11-13T00:00:00Z";
const LATE: &str = "2026-11-20T00:00:00Z";
/// After the run that stored every filing, before [`EXTRACTED`].
const BEFORE_EXTRACT: &str = "2026-11-12T23:59:59Z";
const BITMINE: &str = "1829311";
const SKYWORKS: &str = "4127";
const SECTION_WORDS: usize = 300;
/// Each filing's primary document, the business section linked from a contents table.
const ITEMS: [(&str, &str, &str); 9] = [
    ("i1", "1.", "Business"),
    ("i1a", "1A.", "Risk Factors"),
    ("i1b", "1B.", "Unresolved Staff Comments"),
    ("i1c", "1C.", "Cybersecurity"),
    ("i2", "2.", "Properties"),
    ("i3", "3.", "Legal Proceedings"),
    ("i5", "5.", "Market for Equity"),
    ("i7", "7.", "Management's Discussion"),
    ("i8", "8.", "Financial Statements"),
];

fn prose(prefix: &str, count: usize) -> String {
    let words: Vec<String> = (0..count).map(|at| format!("{prefix}{at}")).collect();
    words
        .chunks(50)
        .map(|chunk| format!("<p>{}</p>\n", chunk.join(" ")))
        .collect()
}

/// A 10-K: a linked contents table, then each item's heading in an anchored `div`. `marker`
/// makes each filing's bytes, so its blob, its own.
fn ten_k(marker: &str) -> String {
    let rows: String = ITEMS
        .iter()
        .map(|(id, number, title)| {
            format!(
                "<tr><td><a href=\"#{id}\">Item {number}</a></td><td>{title}</td><td>4</td></tr>\n"
            )
        })
        .collect();
    let body: String = ITEMS
        .iter()
        .map(|(id, number, title)| {
            let words = if *id == "i1" { SECTION_WORDS } else { 150 };
            format!(
                "<div id=\"{id}\"><p>Item {number} {title}</p></div>\n{}",
                prose(id, words)
            )
        })
        .collect();
    format!("<html><body><p>{marker}</p><table>{rows}</table><p>PART I</p>{body}</body></html>")
}

/// [`manifest_of`] with every `10-K/A` written `10-K`, so each filing is an original.
fn original(accession: &str, cik: &str) -> Vec<u8> {
    String::from_utf8_lossy(&manifest_of(accession, cik))
        .replace("10-K/A", "10-K")
        .into_bytes()
}

/// [`Stub::sec`] with every annual filing's manifest an original's.
fn manifests() -> Stub {
    annual_filings()
        .iter()
        .fold(Stub::sec(), |stub, (cik, accession)| {
            stub.replacing(
                &manifest_url(cik, accession),
                Reply::Status(OK, original(accession, cik)),
            )
        })
}

/// [`manifests`] with every annual filing's primary document `document(accession)`.
fn documents(document: impl Fn(&str) -> Vec<u8>) -> Stub {
    annual_filings()
        .iter()
        .fold(manifests(), |stub, (cik, accession)| {
            stub.replacing(
                &document_url(cik, accession),
                Reply::Status(OK, document(accession)),
            )
        })
}

/// A store whose every annual filing holds `document(accession)` as its primary document.
fn store_with(store: &Path, document: impl Fn(&str) -> Vec<u8>) -> TestResult {
    run(store, &documents(document), RUN)??;
    Ok(())
}

/// Every filing cut but Skyworks', whose document holds no item heading.
fn mixed(store: &Path) -> TestResult {
    store_with(store, |accession| {
        if accession.starts_with("0000004127") {
            format!("<html><body>{}</body></html>", prose("none", 500)).into_bytes()
        } else {
            ten_k(accession).into_bytes()
        }
    })
}

fn extracted(
    store: &Path,
    limit: Option<usize>,
    dry_run: bool,
) -> Result<Value, Box<dyn std::error::Error>> {
    let ask = Extract {
        store: store.to_path_buf(),
        limit,
        deadline: None,
        dry_run,
    };
    Ok(extract(&ask, &Tick::at(EXTRACTED)?)?.0)
}

fn asked(store: &Path, at: &str) -> Result<Asked, Box<dyn std::error::Error>> {
    Ok(Asked {
        at: at.parse()?,
        store: store.to_path_buf(),
        rules: rules(10),
        lag: lag(),
        lag_version: "the test lag".to_owned(),
        through_seq: None,
        ciks: vec![
            SKYWORKS.to_owned(),
            "883107".to_owned(),
            "1829311".to_owned(),
        ],
        forms: Vec::new(),
        limit: filingvault::cli::DEFAULT_LIMIT,
        fields: None,
        extract_version: None,
        section_text: false,
        accept_unmeasured_cut: false,
        trust: Trust::committed()?,
    })
}

fn shown(asked: &Asked) -> Result<Shown, Box<dyn std::error::Error>> {
    Ok(show(asked, NOW.parse()?)?)
}

fn record(shown: &Shown, cik: &str) -> Value {
    shown.report["filers"]["records"]
        .as_array()
        .and_then(|records| records.iter().find(|record| record["cik"] == cik))
        .cloned()
        .unwrap_or_default()
}

fn count(store: &Path, sql: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    rows(store, sql)
}

fn version() -> Result<String, Box<dyn std::error::Error>> {
    Ok(sections::version_and_rules()?.0)
}

#[test]
fn extract_writes_one_row_per_held_primary_and_a_second_run_changes_nothing() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    let first = extracted(temp.path(), None, false)?;
    let second = extracted(temp.path(), None, false)?;
    let stored = count(
        temp.path(),
        "SELECT verdict, coalesce(refusal, method), count(*) FROM sections GROUP BY 1, 2 ORDER BY 1, 2",
    )?;
    assert_eq!(
        (
            first["planned"].clone(),
            first["verdicts"].clone(),
            first["changed"].clone(),
            second["planned"].clone(),
            second["changed"].clone(),
            stored,
        ),
        (
            json!(10),
            json!({"cut": 9, "heading_not_found": 1}),
            json!(true),
            json!(0),
            json!(false),
            vec![
                "cut|contents_anchor|9".to_owned(),
                "refused|heading_not_found|1".to_owned()
            ],
        )
    );
    Ok(())
}

#[test]
fn a_dry_run_counts_and_writes_nothing_and_a_limit_leaves_the_rest() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    let dry = extracted(temp.path(), None, true)?;
    let none = count(temp.path(), "SELECT count(*) FROM sections")?;
    let limited = extracted(temp.path(), Some(3), false)?;
    assert_eq!(
        (
            dry["planned"].clone(),
            none,
            limited["written"].clone(),
            limited["left"].clone()
        ),
        (json!(10), vec!["0".to_owned()], json!(3), json!(7))
    );
    Ok(())
}

/// `ledger check`'s `sections_waiting`, the gauge `FilingvaultSectionsWaiting` reads: every held
/// primary with no row under this extract version, so 10, then the 7 a limit of 3 left, then 0.
/// Mutation 2026-12-02, the count read under another extract version: red here.
#[test]
fn ledger_check_counts_the_primaries_waiting_for_this_versions_cut() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    let waiting = || -> Result<Value, Box<dyn std::error::Error>> {
        let asked = filingvault::ledger::Asked {
            at: NOW.parse()?,
            store: temp.path().to_path_buf(),
            rules: rules(10),
            holidays: holidays()?,
            limit: 0,
        };
        Ok(filingvault::ledger::check(&asked, NOW.parse()?)?.report["sections_waiting"].clone())
    };
    let before = waiting()?;
    extracted(temp.path(), Some(3), false)?;
    let limited = waiting()?;
    extracted(temp.path(), None, false)?;
    assert_eq!(
        (before, limited, waiting()?),
        (json!(10), json!(7), json!(0))
    );
    Ok(())
}

/// `ledger check`'s `sections_cut_through_timestamp_seconds`, the gauge `FilingvaultSectionsWaiting`
/// reads: before an extract the first primary's `closed_at`, whole seconds; after it the read's
/// instant, since nothing closed earlier waits.
#[test]
fn ledger_check_cuts_through_the_first_waiting_primary_or_its_own_instant() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    let through = || -> Result<Value, Box<dyn std::error::Error>> {
        let asked = filingvault::ledger::Asked {
            at: NOW.parse()?,
            store: temp.path().to_path_buf(),
            rules: rules(10),
            holidays: holidays()?,
            limit: 0,
        };
        Ok(filingvault::ledger::check(&asked, NOW.parse()?)?.report
            ["sections_cut_through_timestamp_seconds"]
            .clone())
    };
    let first: String = rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?
        .query_row(
            "SELECT min(a.closed_at) FROM documents d
               JOIN filings f ON f.accession = d.accession AND d.type = f.form
               JOIN attempts a ON a.seq = d.seq WHERE a.verdict = 'usable'",
            [],
            |row| row.get(0),
        )?;
    let before = through()?;
    extracted(temp.path(), None, false)?;
    assert_eq!(
        (before, through()?),
        (
            json!(chrono::DateTime::parse_from_rfc3339(&first)?.timestamp()),
            json!(chrono::DateTime::parse_from_rfc3339(NOW)?.timestamp()),
        )
    );
    Ok(())
}

/// The unit's bound: no document is cut at or after the deadline, the rest is `left` and the
/// exit is 8; the next run cuts them. The clock ticks 1 s per read: the start, then one read
/// before each document. Mutation 2026-12-01, the deadline check dropped: red here.
#[test]
fn a_deadline_stops_the_extract_with_exit_8_and_the_next_run_cuts_the_rest() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    let ask = Extract {
        store: temp.path().to_path_buf(),
        limit: None,
        deadline: Some("2026-11-13T00:00:04Z".parse()?),
        dry_run: false,
    };
    let (stopped, exit) = extract(&ask, &Tick::at(EXTRACTED)?)?;
    let rest = extracted(temp.path(), None, false)?;
    assert_eq!(
        (
            exit,
            stopped["stopped_by"].clone(),
            stopped["written"].clone(),
            stopped["left"].clone(),
            rest["written"].clone(),
            rest["stopped_by"].clone(),
        ),
        (
            8,
            json!("deadline"),
            json!(3),
            json!(7),
            json!(7),
            Value::Null
        )
    );
    Ok(())
}

/// Exit 8 means a document left, which `FilingvaultExtractBacklog` reads: the clock reads the
/// deadline before the tenth and last document, which is left, and with one second more, after
/// the run has cut all ten, which exits 0.
#[test]
fn the_extract_exits_8_only_with_a_document_left() -> TestResult {
    let mut seen = Vec::new();
    for deadline in ["2026-11-13T00:00:10Z", "2026-11-13T00:00:11Z"] {
        let temp = TempDir::new()?;
        mixed(temp.path())?;
        let ask = Extract {
            store: temp.path().to_path_buf(),
            limit: None,
            deadline: Some(deadline.parse()?),
            dry_run: false,
        };
        let (report, exit) = extract(&ask, &Tick::at(EXTRACTED)?)?;
        seen.push((exit, report["left"].clone(), report["stopped_by"].clone()));
    }
    assert_eq!(
        seen,
        vec![(8, json!(1), json!("deadline")), (0, json!(0), Value::Null),]
    );
    Ok(())
}

/// The record's cut, the filing it describes and its trust: `unmeasured`, with no structural row
/// in the committed file.
#[test]
fn a_cut_is_shown_with_its_span_and_reads_unmeasured() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    extracted(temp.path(), None, false)?;
    let read = shown(&asked(temp.path(), LATE)?)?;
    let bitmine = record(&read, "1829311");
    let skyworks = record(&read, SKYWORKS);
    assert_eq!(
        (
            bitmine["latest"]["business"]["verdict"].clone(),
            bitmine["latest"]["business"]["method"].clone(),
            bitmine["latest"]["business"]["words"].clone(),
            bitmine["description_from"]["accession"].clone(),
            bitmine["cut_trust"]["status"].clone(),
            bitmine["cut_trust"]["structural"].clone(),
            skyworks["latest"]["business"]["refusal"].clone(),
            skyworks["description_from"].clone(),
            read.report["extract_version"].clone(),
        ),
        (
            json!("cut"),
            json!("contents_anchor"),
            json!(SECTION_WORDS + 3),
            bitmine["latest"]["accession"].clone(),
            json!("unmeasured"),
            Value::Null,
            json!("heading_not_found"),
            Value::Null,
            json!(version()?),
        )
    );
    Ok(())
}

/// §8 row FV5's `extract_version` clause: a row of another version is read only when named.
/// Mutation 2026-12-01, the version left out of `store::section_of`: red here.
#[test]
fn a_row_of_another_extract_version_is_never_shown() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    extracted(temp.path(), None, false)?;
    let other = "a".repeat(64);
    rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?.execute(
        "UPDATE sections SET extract_version = ?1
          WHERE raw_blob IN (SELECT raw_blob FROM sections WHERE verdict = 'cut' LIMIT 1)",
        [&other],
    )?;
    let moved: Vec<String> = count(
        temp.path(),
        "SELECT f.lowest_cik FROM sections s JOIN attempts a ON a.raw_blob = s.raw_blob
           JOIN documents d ON d.seq = a.seq JOIN filings f ON f.accession = d.accession
          WHERE s.extract_version = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'",
    )?;
    let cik = moved.first().cloned().unwrap_or_default();
    let mut named = asked(temp.path(), LATE)?;
    named.ciks = vec![cik.clone()];
    let own = record(&shown(&named)?, &cik)["latest"]["business"]["verdict"].clone();
    named.extract_version = Some(other);
    let other_read = record(&shown(&named)?, &cik)["latest"]["business"]["verdict"].clone();
    assert_eq!((own, other_read), (json!("not_extracted"), json!("cut")));
    Ok(())
}

/// §8 row FV5's form clause: the cut depends on the form, so a row cut under another form is not
/// this filing's. Mutation 2026-12-02, the form left out of `store::section_of`: survived every
/// other test of the crate, red here.
#[test]
fn a_row_of_another_form_is_never_shown() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    extracted(temp.path(), None, false)?;
    let verdict = || -> Result<Value, Box<dyn std::error::Error>> {
        Ok(
            record(&shown(&asked(temp.path(), LATE)?)?, BITMINE)["latest"]["business"]["verdict"]
                .clone(),
        )
    };
    let own = verdict()?;
    rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?
        .execute("UPDATE sections SET form = 'X-' || form", [])?;
    assert_eq!((own, verdict()?), (json!("cut"), json!("not_extracted")));
    Ok(())
}

/// One blob stored by two usable attempts, one of them truncated, is one row cut as truncated:
/// the same bytes are a prefix of a longer body. Mutation 2026-12-02, `primaries_to_cut` back to
/// one candidate per (blob, form, truncated): the second insert fails on the key, red here.
#[test]
fn one_blob_stored_truncated_once_is_one_row_cut_as_truncated() -> TestResult {
    let temp = TempDir::new()?;
    store_with(temp.path(), |accession| match accession {
        "0001193125-26-455474" | "0001260221-26-000077" => ten_k("same").into_bytes(),
        _ => ten_k(accession).into_bytes(),
    })?;
    rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?.execute(
        "UPDATE attempts SET truncated = 1
          WHERE seq = (SELECT d.seq FROM documents d
                        WHERE d.accession = '0001260221-26-000077' AND d.type LIKE '10-K%')",
        [],
    )?;
    let report = extracted(temp.path(), None, false)?;
    let shared = count(
        temp.path(),
        "SELECT s.verdict, s.refusal, count(*) FROM sections s
          WHERE s.raw_blob IN (SELECT a.raw_blob FROM attempts a WHERE a.truncated = 1)
          GROUP BY 1, 2",
    )?;
    assert_eq!(
        (report["planned"].clone(), shared),
        (json!(9), vec!["refused|document_truncated|1".to_owned()])
    );
    Ok(())
}

/// Owner decision 2026-12-01: a row is read by its document, never by when it was cut, as the
/// cut is a function of the document's stored bytes and the version read. A read at an `--at`
/// before the extract, made after it, shows what the later read shows. Red on 2026-12-01 at
/// `98ceb62`, whose `store::section_of` read a row only when its `extracted_at` was by `--at`.
#[test]
fn a_backward_read_after_a_later_extract_shows_the_section() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    let business = |at: &str| -> Result<Value, Box<dyn std::error::Error>> {
        Ok(record(&shown(&asked(temp.path(), at)?)?, BITMINE)["latest"]["business"].clone())
    };
    let unextracted = business(BEFORE_EXTRACT)?;
    extracted(temp.path(), None, false)?;
    let backward = business(BEFORE_EXTRACT)?;
    let later = business(LATE)?;
    assert_eq!(
        (
            unextracted["verdict"].clone(),
            backward["verdict"].clone(),
            backward == later
        ),
        (json!("not_extracted"), json!("cut"), true)
    );
    Ok(())
}

/// Owner decision 2026-12-01: the row of a document the read does not know is not read. The
/// document is closed by a later run, above `--through-seq`, and cut; under the bound the filing
/// shows no business and no description, without it the cut. Mutation 2026-12-01, the
/// document looked up under the high water in `show::Reading::business`: red here.
#[test]
fn a_section_whose_document_is_not_known_under_the_bound_is_not_shown() -> TestResult {
    let temp = TempDir::new()?;
    run(temp.path(), &manifests().documents_failing(), RUN)??;
    let bound: i64 = count(temp.path(), "SELECT max(seq) FROM attempts")?
        .first()
        .and_then(|seq| seq.parse().ok())
        .unwrap_or_default();
    run(
        temp.path(),
        &documents(|accession| ten_k(accession).into_bytes()),
        NEXT_RUN,
    )??;
    extracted(temp.path(), None, false)?;
    let mut bounded = asked(temp.path(), LATE)?;
    bounded.through_seq = Some(bound);
    let under = record(&shown(&bounded)?, BITMINE);
    let unbound = record(&shown(&asked(temp.path(), LATE)?)?, BITMINE);
    assert_eq!(
        (
            under["latest"]["accession"] == unbound["latest"]["accession"],
            under["latest"]["business"].clone(),
            under["description_from"].clone(),
            unbound["latest"]["business"]["verdict"].clone(),
        ),
        (true, Value::Null, Value::Null, json!("cut"))
    );
    Ok(())
}

/// `FV-Q9`, unmeasured cuts: the text is refused by name with an argv adding the flag, and printed
/// with it, rendered from the blob to the recorded digest.
#[test]
fn section_text_is_refused_without_accept_unmeasured_cut_and_printed_with_it() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    extracted(temp.path(), None, false)?;
    let mut text = asked(temp.path(), LATE)?;
    text.section_text = true;
    let refused = show(&text, NOW.parse()?).err();
    let argv = vec!["filingvault".to_owned(), "--section-text".to_owned()];
    let object = refused.as_ref().map(|why| why.object(&argv));
    text.accept_unmeasured_cut = true;
    let business = record(&shown(&text)?, "1829311")["latest"]["business"].clone();
    let printed = business["text"].as_str().unwrap_or_default();
    assert_eq!(
        (
            object.as_ref().map(|object| object["code"].clone()),
            object.map(|object| object["suggestions"].clone()),
            json!(canon::FileDigest::of(printed.as_bytes()).hex()),
            printed.starts_with("Item 1. Business\ni10"),
        ),
        (
            Some(json!("invalid_argument")),
            Some(json!([[
                "filingvault",
                "--section-text",
                "--accept-unmeasured-cut"
            ]])),
            business["text_sha256"].clone(),
            true,
        )
    );
    Ok(())
}

/// §8 row FV6 on the reader's side: a span whose text is not its digest is refused, never shown.
#[test]
fn a_section_whose_text_is_not_its_digest_is_refused() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    extracted(temp.path(), None, false)?;
    rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?.execute(
        "UPDATE sections SET text_sha256 = ?1 WHERE verdict = 'cut'",
        ["0".repeat(64)],
    )?;
    let mut text = asked(temp.path(), LATE)?;
    text.section_text = true;
    text.accept_unmeasured_cut = true;
    let refused = show(&text, NOW.parse()?).err().map(|why| why.code().name());
    assert_eq!(refused, Some("input_unparseable"));
    Ok(())
}

/// §8 row FV7: a trust row is read only for its own version, form and method. Mutation
/// 2026-12-01, the lookup by form only: red here.
#[test]
fn a_cut_under_a_version_the_trust_file_does_not_name_reads_unmeasured() -> TestResult {
    let row = |version: &str, form: &str, method: &str| json!({"extract_version": version, "form": form, "method": method, "structural": {"documents": 1}});
    let trust = Trust::parse(
        &json!({
            "schema": "filing-contract.cut-trust/1",
            "rows": [row("old", "10-K", "heading"), row("new", "20-F", "heading"), row("new", "10-K", "contents_anchor")],
        })
        .to_string(),
    )?;
    let read = |version: &str, form: &str, method: &str| {
        trust.cut_trust(version, form, Some(method))["structural"].clone()
    };
    assert_eq!(
        (
            read("new", "10-K", "heading"),
            read("old", "20-F", "heading"),
            read("new", "10-K", "contents_anchor"),
            trust.cut_trust("new", "10-K", Some("heading"))["status"].clone(),
        ),
        (
            Value::Null,
            Value::Null,
            json!({"documents": 1}),
            json!("unmeasured")
        )
    );
    Ok(())
}

#[test]
fn a_trust_file_with_two_rows_of_one_key_or_another_schema_is_refused() {
    let row = json!({"extract_version": "v", "form": "10-K", "method": null, "structural": {}});
    let twice = json!({"schema": "filing-contract.cut-trust/1", "rows": [row, row]}).to_string();
    let other = json!({"schema": "filing-contract.cut-trust/2", "rows": []}).to_string();
    let refused = [twice, other].map(|text| Trust::parse(&text).err().map(|why| why.code().name()));
    assert_eq!(
        refused,
        [Some("input_unparseable"), Some("input_unparseable")]
    );
}

/// The registered pool: sha256 of the CIK's digits, as one big-endian number, modulo 10 is 0
/// or 1. The residues were computed apart, 2026-12-01, with Python's `hashlib` (4127: 1,
/// 883107: 0, 789019: 1, 1829311: 7, 320193: 5, 1: 5).
#[test]
fn the_working_pool_is_the_ciks_whose_sha256_is_0_or_1_modulo_10() {
    assert_eq!(
        ["4127", "883107", "789019", "1829311", "320193", "1"].map(in_pool),
        [true, true, true, false, false, false]
    );
}

/// The pool's cuts counted per (form, method), every other row of the file kept. Of the index's
/// ten filings, five are in the pool: 1734713, 1260221 and 883107 twice cut, 4127 refused (CIK
/// residues by Python's `hashlib`, 2026-12-01).
#[test]
fn the_check_counts_the_pools_cuts_per_form_and_method() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    extracted(temp.path(), None, false)?;
    let kept = json!({"extract_version": "old", "form": "10-K", "method": null, "structural": {}});
    let trust = Trust::parse(
        &json!({"schema": "filing-contract.cut-trust/1", "rows": [kept]}).to_string(),
    )?;
    let ask = Check {
        store: temp.path().to_path_buf(),
        trust,
        preregistration: "the registration".to_owned(),
    };
    let (file, exit) = check_pool(&ask, &Tick::at(NOW)?)?;
    let rows = file["rows"].as_array().cloned().unwrap_or_default();
    let counted = |method: Value| {
        rows.iter()
            .find(|row| row["extract_version"] != "old" && row["method"] == method)
            .map(|row| row["structural"].clone())
            .unwrap_or_default()
    };
    let anchored = counted(json!("contents_anchor"));
    let refused = counted(Value::Null);
    let pass = |check: &str| anchored[check]["pass"].clone();
    assert_eq!(
        (
            exit,
            rows.len(),
            anchored["documents"].clone(),
            [pass("c1"), pass("c2"), pass("c3"), pass("c4"), pass("c5")],
            anchored["c7"].clone(),
            refused["refused"].clone(),
        ),
        (
            0,
            3,
            json!(4),
            [json!(4), json!(4), json!(4), json!(4), json!(4)],
            json!({"pairs": 1, "flagged": 0}),
            json!({"heading_not_found": 1}),
        )
    );
    Ok(())
}

fn rule() -> Result<filing_contract::section::Rule, Box<dyn std::error::Error>> {
    let rules = Rules::committed().map_err(|why| why.to_string())?;
    Ok(rules.rule_for("10-K").cloned().ok_or("no 10-K rule")?)
}

/// A document of contents lines, then each item's heading and prose.
fn plain(lines: &str, body: &str) -> String {
    format!("<html><body>{lines}<p>PART I</p>{body}</body></html>")
}

fn contents_lines() -> String {
    ITEMS
        .iter()
        .map(|(_, number, title)| format!("<p>Item {number} {title} 4</p>\n"))
        .collect()
}

fn headed(number: &str, title: &str, words: usize) -> String {
    format!("<p>Item {number} {title}</p>\n{}", prose(number, words))
}

fn both(start: usize, end: usize) -> Methods {
    let span = |method| Span { method, start, end };
    Methods {
        contents_anchor: Some(span(Method::ContentsAnchor)),
        heading: Some(span(Method::Heading)),
    }
}

/// Each check against a span that breaks it alone, and the span that breaks none. Mutations
/// 2026-12-01, each check made to pass always: red here in its own column.
#[test]
fn each_structural_check_fails_the_span_that_breaks_it() -> TestResult {
    let rule = rule()?;
    let body = [
        headed("1.", "Business", 300),
        headed("1A.", "Risk Factors", 150),
        headed("7.", "Management's Discussion", 150),
    ]
    .concat();
    let document = plain(&contents_lines(), &body);
    let at = |needle: &str| document.find(needle).unwrap_or_default();
    let last = |needle: &str| document.rfind(needle).unwrap_or_default();
    let good = (last("Item 1. Business"), last("Item 1A."));
    let on_contents = (at("Item 1. Business"), last("Item 1A."));
    let short_end = (last("Item 1. Business"), at("1.50"));
    let overrun = (last("Item 1. Business"), last("Item 7."));
    let checked = |(start, end): (usize, usize), methods: &Methods| {
        let found = check(document.as_bytes(), start, end, &rule, methods);
        [
            found.c1,
            found.c2,
            found.c3,
            found.c4,
            found.c5.unwrap_or(true),
        ]
    };
    let far = Methods {
        contents_anchor: Some(Span {
            method: Method::ContentsAnchor,
            start: good.0 + 201,
            end: good.1,
        }),
        heading: both(good.0, good.1).heading,
    };
    assert_eq!(
        [
            checked(good, &both(good.0, good.1)),
            checked(on_contents, &both(on_contents.0, on_contents.1)),
            checked(short_end, &both(short_end.0, short_end.1)),
            checked(overrun, &both(overrun.0, overrun.1)),
            checked(good, &far),
        ],
        [
            [true, true, true, true, true],
            [false, false, true, false, true],
            [true, true, false, true, true],
            [true, true, false, false, true],
            [true, true, true, true, false],
        ]
    );
    Ok(())
}

/// The renderer is the checks' own: a heading split by markup, a quoted line and a long line.
#[test]
fn the_renderer_reads_a_heading_through_markup_and_entities_and_no_quoted_or_long_line() {
    let lines = filingvault::render::lines(
        b"<div><b>ITEM&nbsp;1A.</b><span> Risk</span></div><p>\xe2\x80\x9cItem 1. Business\xe2\x80\x9d</p><p>Item 7 of a sentence that runs on for far more than fifteen words in all, which no heading does</p><script>Item 2</script>",
    );
    let items: Vec<Option<String>> = lines
        .iter()
        .map(|line| filingvault::render::heading_item(&line.text))
        .collect();
    assert_eq!(items, vec![Some("1a".to_owned()), None, None]);
}

// ---- review s15-rev-1: one killing test per surviving mutation of the checks ----

/// [`ten_k`] with `business` words of prose in the business section.
fn ten_k_of(marker: &str, business: usize) -> String {
    ten_k(marker).replace(&prose("i1", SECTION_WORDS), &prose("i1", business))
}

const FIRST_883107: &str = "0001999371-26-025091";
const SECOND_883107: &str = "0001999371-26-025093";

/// A store whose pool filings hold `words(accession)` words of business prose; `amended` is
/// filed as a `10-K/A`.
fn store_sized(store: &Path, words: impl Fn(&str) -> usize, amended: Option<&str>) -> TestResult {
    let stub = annual_filings()
        .iter()
        .fold(Stub::sec(), |stub, (cik, accession)| {
            let manifest = if Some(accession.as_str()) == amended {
                manifest_of(accession, cik)
            } else {
                original(accession, cik)
            };
            stub.replacing(&manifest_url(cik, accession), Reply::Status(OK, manifest))
                .replacing(
                    &document_url(cik, accession),
                    Reply::Status(
                        OK,
                        match words(accession) {
                            0 => format!("<html><body>{}</body></html>", prose("none", 500)),
                            business => ten_k_of(accession, business),
                        }
                        .into_bytes(),
                    ),
                )
        });
    run(store, &stub, RUN)??;
    Ok(())
}

fn checked_pool(store: &Path) -> Result<(Value, u8), Box<dyn std::error::Error>> {
    let ask = Check {
        store: store.to_path_buf(),
        trust: Trust::parse(
            &json!({"schema": "filing-contract.cut-trust/1", "rows": []}).to_string(),
        )?,
        preregistration: "the registration".to_owned(),
    };
    Ok(check_pool(&ask, &Tick::at(NOW)?)?)
}

fn anchored_row(file: &Value, form: &str) -> Value {
    file["rows"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["form"] == form && row["method"] == "contents_anchor")
        })
        .map(|row| row["structural"].clone())
        .unwrap_or_default()
}

fn c7_of(
    first: usize,
    second: usize,
    amended: Option<&str>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    store_sized(
        temp.path(),
        |accession| match accession {
            FIRST_883107 => first,
            SECOND_883107 => second,
            _ => SECTION_WORDS,
        },
        amended,
    )?;
    extracted(temp.path(), None, false)?;
    let file = checked_pool(temp.path())?.0;
    Ok(json!([
        anchored_row(&file, "10-K")["c7"],
        anchored_row(&file, "10-K/A")["c7"]
    ]))
}

// kills c7-strict, c7-factor-3, c7-never-flag: twice the words is inside, 2.5 times is flagged
#[test]
fn review_c7_holds_twice_the_words_and_flags_two_and_a_half_times() -> TestResult {
    assert_eq!(
        [c7_of(300, 603, None)?, c7_of(300, 755, None)?],
        [
            json!([{"pairs": 1, "flagged": 0}, null]),
            json!([{"pairs": 1, "flagged": 1}, null])
        ]
    );
    Ok(())
}

// kills c7-amendments-counted: an amendment is never half of a pair
#[test]
fn review_c7_pairs_no_amendment() -> TestResult {
    assert_eq!(
        c7_of(300, 755, Some(SECOND_883107))?,
        json!([{"pairs": 0, "flagged": 0}, {"pairs": 0, "flagged": 0}])
    );
    Ok(())
}

// kills quantile-rank-floor and share-words-only: nearest rank over four distinct cuts, and the
// share is words per mille of the document's words, read apart from the stored row
#[test]
fn review_c6_is_the_nearest_rank_of_words_and_of_their_share() -> TestResult {
    let temp = TempDir::new()?;
    store_sized(
        temp.path(),
        |accession| match accession {
            "0001260221-26-000077" => 200,
            "0001193125-26-455474" => 300,
            FIRST_883107 => 400,
            "0000004127-26-000055" => 0,
            _ => 500,
        },
        None,
    )?;
    extracted(temp.path(), None, false)?;
    let shares = count(
        temp.path(),
        "SELECT words * 1000 / document_words FROM sections s JOIN attempts a ON a.raw_blob = s.raw_blob JOIN documents d ON d.seq = a.seq JOIN filings f ON f.accession = d.accession WHERE f.lowest_cik IN ('1260221', '1734713', '883107') ORDER BY words",
    )?;
    let share: Vec<Value> = [0, 0, 1, 3, 3]
        .iter()
        .map(|at: &usize| {
            shares
                .get(*at)
                .and_then(|text| text.parse::<u64>().ok())
                .map_or(Value::Null, |value| json!(value))
        })
        .collect();
    let c6 = anchored_row(&checked_pool(temp.path())?.0, "10-K")["c6"].clone();
    assert_eq!(
        (c6["words"].clone(), c6["share_permille"].clone()),
        (json!([203, 203, 303, 503, 503]), json!(share))
    );
    Ok(())
}

// kills dedupe-off: two filings holding the same bytes are one sections row, counted once
#[test]
fn review_one_blob_under_two_filings_is_counted_once() -> TestResult {
    let temp = TempDir::new()?;
    store_with(temp.path(), |accession| match accession {
        "0001193125-26-455474" | "0001260221-26-000077" => ten_k("same").into_bytes(),
        "0000004127-26-000055" => {
            format!("<html><body>{}</body></html>", prose("none", 500)).into_bytes()
        }
        _ => ten_k(accession).into_bytes(),
    })?;
    extracted(temp.path(), None, false)?;
    let file = checked_pool(temp.path())?.0;
    assert_eq!(anchored_row(&file, "10-K")["documents"], json!(3));
    Ok(())
}

// kills empty-exit-zero: a pool with no row of the version answers no
#[test]
fn review_a_pool_with_no_row_of_the_version_exits_1() -> TestResult {
    let temp = TempDir::new()?;
    mixed(temp.path())?;
    assert_eq!(checked_pool(temp.path())?.1, 1);
    Ok(())
}

fn ten_items(items: &[(&str, &str, usize)]) -> String {
    items
        .iter()
        .map(|(number, title, words)| headed(number, title, *words))
        .collect()
}

// kills c1-any-item and inside-from-first: a span opening on item 1A fails C1 alone
#[test]
fn review_a_span_opening_on_another_item_fails_c1_and_only_c1() -> TestResult {
    let rule = rule()?;
    let document = plain(
        "",
        &ten_items(&[
            ("1.", "Business", 300),
            ("1A.", "Risk Factors", 150),
            ("2.", "Properties", 150),
        ]),
    );
    let start = document.find("Item 1A.").unwrap_or_default();
    let end = document.find("Item 2.").unwrap_or_default();
    let found = check(document.as_bytes(), start, end, &rule, &both(start, end));
    assert_eq!(
        (found.c1, found.c2, found.c3, found.c4),
        (false, true, true, true)
    );
    Ok(())
}

// kills other-includes-own: a running header of the section's own item is no other item
#[test]
fn review_a_continued_header_of_the_same_item_breaks_no_check() -> TestResult {
    let rule = rule()?;
    let document = plain(
        "",
        &ten_items(&[
            ("1.", "Business", 100),
            ("1.", "Business (continued)", 200),
            ("1A.", "Risk Factors", 150),
        ]),
    );
    let start = document.find("Item 1. Business").unwrap_or_default();
    let end = document.find("Item 1A.").unwrap_or_default();
    let found = check(document.as_bytes(), start, end, &rule, &both(start, end));
    assert_eq!(
        (found.c1, found.c2, found.c3, found.c4),
        (true, true, true, true)
    );
    Ok(())
}

// kills c2-le and c2-words-20: another item after exactly 200 words passes C2, after 199 fails
#[test]
fn review_c2_reads_the_first_200_words_exactly() -> TestResult {
    let rule = rule()?;
    let c2 = |before: usize| -> Result<bool, Box<dyn std::error::Error>> {
        let document = plain(
            "",
            &ten_items(&[
                ("1.", "Business", before),
                ("7.", "Management", 100),
                ("1A.", "Risk Factors", 150),
            ]),
        );
        let start = document.find("Item 1. Business").unwrap_or_default();
        let end = document.find("Item 1A.").unwrap_or_default();
        Ok(check(document.as_bytes(), start, end, &rule, &both(start, end)).c2)
    };
    assert_eq!((c2(200)?, c2(199)?), (true, false));
    Ok(())
}

// kills c5-start-only, c5-lt, c5-one-missing-fails
#[test]
fn review_c5_compares_both_ends_within_200_bytes_and_skips_a_missing_method() -> TestResult {
    let rule = rule()?;
    let document = plain(
        "",
        &ten_items(&[("1.", "Business", 300), ("1A.", "Risk Factors", 150)]),
    );
    let start = document.find("Item 1. Business").unwrap_or_default();
    let end = document.find("Item 1A.").unwrap_or_default();
    let with_anchor = |anchor_start: usize, anchor_end: usize, heading: bool| {
        let methods = Methods {
            contents_anchor: Some(Span {
                method: Method::ContentsAnchor,
                start: anchor_start,
                end: anchor_end,
            }),
            heading: heading.then_some(Span {
                method: Method::Heading,
                start,
                end,
            }),
        };
        check(document.as_bytes(), start, end, &rule, &methods).c5
    };
    assert_eq!(
        [
            with_anchor(start + 200, end - 200, true),
            with_anchor(start, end + 201, true),
            with_anchor(start, end, false),
        ],
        [Some(true), Some(false), None]
    );
    Ok(())
}

// kills cluster-gt and cluster-3: 8 distinct items are a contents cluster, 7 are not
#[test]
fn review_a_run_of_8_distinct_items_is_a_cluster_and_of_7_is_not() -> TestResult {
    let rule = rule()?;
    let all = ["1.", "1A.", "1B.", "1C.", "2.", "3.", "4.", "5."];
    let c1 = |count: usize| {
        let lines: String = all[..count]
            .iter()
            .map(|number| format!("<p>Item {number} Title</p>\n"))
            .collect();
        let document = plain(
            &lines,
            &ten_items(&[("1.", "Business", 300), ("1A.", "Risk Factors", 150)]),
        );
        let start = document.find("Item 1. Title").unwrap_or_default();
        let end = document.find("Item 1A. Risk").unwrap_or_default();
        check(document.as_bytes(), start, end, &rule, &both(start, end)).c1
    };
    assert_eq!((c1(8), c1(7)), (false, true));
    Ok(())
}

// kills ren-digits-3, ren-ends-off, ren-items-plural-off, ren-heading-words-14
#[test]
fn review_the_renderer_names_items_as_registered() {
    let heading =
        "Item 1A. Risk Factors Relating to Our Business Operations and the Markets We Serve Today";
    assert_eq!(
        [
            "Item 101 of Regulation S-K",
            "Item 1Business",
            "Items 1 and 2. Business and Properties",
            heading,
        ]
        .map(filingvault::render::heading_item),
        [None, None, Some("1".to_owned()), Some("1a".to_owned())]
    );
}

// kills ren-byte-of-text-offset: a Windows-1252 byte before a line does not move its start
#[test]
fn review_a_line_after_an_undecodable_byte_starts_at_its_raw_byte() {
    let bytes = b"<p>It\x92s</p><p>Item 1. Business</p>";
    let starts: Vec<usize> = filingvault::render::lines(bytes)
        .iter()
        .map(|line| line.start)
        .collect();
    assert_eq!(starts, vec![3, 14]);
}

// review s15-rev-0 finding 1: a row lacking a key field is refused by name, never a panic
#[test]
fn a_trust_row_lacking_its_method_or_version_is_refused_by_name() {
    let lacking = |key: &str| {
        let mut row =
            json!({"extract_version": "v", "form": "10-K", "method": null, "structural": {}});
        if let Some(fields) = row.as_object_mut() {
            fields.remove(key);
        }
        let text = json!({"schema": "filing-contract.cut-trust/1", "rows": [row]}).to_string();
        Trust::parse(&text).err().map(|why| why.code().name())
    };
    assert_eq!(
        ["method", "extract_version", "form"].map(lacking),
        [Some("input_unparseable"); 3]
    );
}

// review s15-rev-0 findings 4 and 5: a comment's markup is no line, and a `<` before no letter
// is text, as in the cut's tokenizer
#[test]
fn the_renderer_skips_a_comment_and_reads_a_lone_less_than_sign_as_text() {
    let bytes =
        b"<p>Margins < 5% of revenue</p><!-- <p>Item 7. Old</p> --><p>Item 1A. Risk Factors</p>";
    let texts: Vec<String> = filingvault::render::lines(bytes)
        .into_iter()
        .map(|line| line.text)
        .collect();
    assert_eq!(
        texts,
        vec![
            "Margins < 5% of revenue".to_owned(),
            "Item 1A. Risk Factors".to_owned()
        ]
    );
}

/// A real 40-F manifest page: the primary at `SEQUENCE` 1, `EX-97`, then `EX-99.1` to `EX-99.13`.
const AGNICO_PAGE: &str = include_str!("../../../filing-contract/tests/fixtures/40-f_agnico.html");
const AGNICO: &str = "0001104659-26-032153";
const AGNICO_CIK: &str = "2809";
const AGNICO_PRIMARY: &str = "aem-20251231x40f.htm";
const AGNICO_AIF: &str = "aem-20251231xex99d1.htm";
const AGNICO_MDA: &str = "aem-20251231xex99d2.htm";
const INDEX_DAY: &str = "2026-11-10";
const BITMINE_ACCESSION: &str = "0001628280-26-072846";
const FORTY_F: [&str; 3] = ["10-K", "10-K/A", "40-F"];

/// A synthetic Annual Information Form: its business section holds [`SECTION_WORDS`] words and
/// 4 of heading. `marker` makes its bytes its own.
fn aif(marker: &str) -> String {
    format!(
        "<html><body><p>{marker}</p><p>CORPORATE STRUCTURE</p>{}<p>DESCRIPTION OF THE BUSINESS</p>{}<p>RISK FACTORS</p>{}</body></html>",
        prose("c", 200),
        prose("d", SECTION_WORDS),
        prose("r", 300)
    )
}

/// The fill's rules with the 40-F and its `EX-99` list, as the committed rules file has them.
fn forty_f_rules() -> filingvault::rules::Rules {
    let mut read = rules(10);
    read.forms = FORTY_F.map(str::to_owned).to_vec();
    read.exhibits
        .by_family
        .insert("40-F".to_owned(), vec!["EX-99".to_owned()]);
    read
}

/// The index row of Agnico Eagle's 40-F, in [`INDEX`]'s columns, Bitmine's row its template.
fn with_agnico_row(index: &str) -> String {
    let template = index
        .lines()
        .find(|line| line.contains(BITMINE))
        .unwrap_or_default();
    let row = template
        .replace(
            "BITMINE IMMERSION TECHNOLOGIES, INC.",
            "AGNICO EAGLE MINES LTD              ",
        )
        .replace("10-K ", "40-F ")
        .replace("1829311     ", "2809        ")
        .replace(
            &format!("1829311/{BITMINE_ACCESSION}"),
            &format!("2809/{AGNICO}"),
        );
    format!("{index}{row}\n")
}

/// A store holding the 10-K filings of [`mixed`], Bitmine's with its real page and so its
/// `EX-21`, and Agnico Eagle's 40-F, whose primary is a wrapper, `EX-99.1` the form `aif`,
/// `EX-99.2` `mda` and every other `EX-99` file [`DOCUMENT`].
fn forty_f_store(store: &Path, mda: &str) -> TestResult {
    let index = with_agnico_row(&String::from_utf8_lossy(&index_of(INDEX_DAY)));
    let url = |file: &str| sec_edgar::document_url(AGNICO_CIK, AGNICO, file).unwrap_or_default();
    let stub = annual_filings()
        .iter()
        .fold(manifests(), |stub, (cik, accession)| {
            let primary = if accession.starts_with("0000004127") {
                format!("<html><body>{}</body></html>", prose("none", 500))
            } else {
                ten_k(accession)
            };
            stub.replacing(
                &document_url(cik, accession),
                Reply::Status(OK, primary.into_bytes()),
            )
        })
        .replacing(&index_url(INDEX_DAY), Reply::Status(OK, index.into_bytes()))
        .replacing(
            &manifest_url(AGNICO_CIK, AGNICO),
            Reply::Status(OK, AGNICO_PAGE.as_bytes().to_vec()),
        )
        .replacing(
            &url(AGNICO_PRIMARY),
            Reply::Status(OK, b"<html><body><p>FORM 40-F</p></body></html>".to_vec()),
        )
        .replacing(&url(AGNICO_AIF), Reply::Status(OK, aif("aif").into_bytes()))
        .replacing(&url(AGNICO_MDA), Reply::Status(OK, mda.as_bytes().to_vec()))
        .replacing(
            &manifest_url(BITMINE_CIK, BITMINE_ACCESSION),
            Reply::Status(OK, BITMINE_PAGE.as_bytes().to_vec()),
        )
        .replacing(
            &bitmine_url(BITMINE_PRIMARY),
            Reply::Status(OK, ten_k("bitmine").into_bytes()),
        )
        .replacing(
            &bitmine_url(BITMINE_EX21),
            Reply::Status(
                OK,
                b"<html><body><p>Subsidiaries</p></body></html>".to_vec(),
            ),
        );
    let ask = filingvault::collect::Ask {
        rules: forty_f_rules(),
        ..ask(store)
    };
    run_ask(&ask, &stub, RUN)??;
    Ok(())
}

fn agnico_business(
    store: &Path,
    version: Option<String>,
) -> Result<Value, Box<dyn std::error::Error>> {
    let mut read = asked(store, LATE)?;
    read.rules = forty_f_rules();
    read.ciks = vec![AGNICO_CIK.to_owned()];
    read.extract_version = version;
    read.section_text = true;
    read.accept_unmeasured_cut = true;
    Ok(record(&shown(&read)?, AGNICO_CIK)["latest"]["business"].clone())
}

const MDA: &str = "<html><body><p>MANAGEMENT'S DISCUSSION AND ANALYSIS</p></body></html>";

/// A 40-F is cut from the Annual Information Form in its `EX-99.1` (section 12.4, version 4): the
/// extract reads its primary and each `EX-99` file, and the reader names the one cut file. Its
/// `EX-97` is never fetched, so never read; a 10-K's held `EX-21` is not read.
#[test]
fn a_40_f_is_cut_from_its_annual_information_form_exhibit() -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), MDA)?;
    let report = extracted(temp.path(), None, false)?;
    let read = count(
        temp.path(),
        "SELECT d.type, s.verdict, coalesce(s.refusal, s.method)
           FROM documents d JOIN attempts a ON a.seq = d.seq
           JOIN sections s ON s.raw_blob = a.raw_blob AND s.form = '40-F'
          WHERE d.accession = '0001104659-26-032153' AND d.type IN ('40-F', 'EX-99.1', 'EX-99.2')
          ORDER BY d.sequence",
    )?;
    let exhibit_21 = count(
        temp.path(),
        "SELECT count(*) FROM documents d JOIN attempts a ON a.seq = d.seq
           JOIN sections s ON s.raw_blob = a.raw_blob WHERE d.type = 'EX-21'",
    )?;
    let held_21 = count(
        temp.path(),
        "SELECT count(*) FROM documents WHERE type = 'EX-21' AND seq IS NOT NULL",
    )?;
    let business = agnico_business(temp.path(), None)?;
    let text = business["text"].as_str().unwrap_or_default();
    assert_eq!(
        (
            report["planned"].clone(),
            read,
            (held_21, exhibit_21),
            business["verdict"].clone(),
            business["file"].clone(),
            business["words"].clone(),
            text.starts_with("DESCRIPTION OF THE BUSINESS\nd0 "),
            text.ends_with(&format!("d{}", SECTION_WORDS - 1)),
        ),
        (
            json!(10 + 4),
            vec![
                "40-F|refused|heading_not_found".to_owned(),
                "EX-99.1|cut|heading".to_owned(),
                "EX-99.2|refused|heading_not_found".to_owned(),
            ],
            (vec!["1".to_owned()], vec!["0".to_owned()]),
            json!("cut"),
            json!(AGNICO_AIF),
            json!(SECTION_WORDS + 4),
            true,
            true,
        )
    );
    Ok(())
}

/// A read file with no row under the binary's version is `not_extracted`, never the primary's
/// refusal: "not cut yet" and "refused" stay apart. Another version's rules are unknown, so
/// there only files holding a row are read.
#[test]
fn a_40_f_whose_exhibit_has_no_row_reads_not_extracted_under_the_binarys_version() -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), MDA)?;
    extracted(temp.path(), None, false)?;
    let before = agnico_business(temp.path(), None)?["verdict"].clone();
    let db = rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?;
    db.execute(
        "DELETE FROM sections WHERE verdict = 'cut' AND form = '40-F'",
        [],
    )?;
    let own = agnico_business(temp.path(), None)?;
    let other = "a".repeat(64);
    db.execute("UPDATE sections SET extract_version = ?1", [&other])?;
    let other_read = agnico_business(temp.path(), Some(other))?;
    assert_eq!(
        (
            before,
            own["verdict"].clone(),
            other_read["refusal"].clone(),
            other_read["file"].clone(),
        ),
        (
            json!("cut"),
            json!("not_extracted"),
            json!("heading_not_found"),
            json!(AGNICO_PRIMARY),
        )
    );
    Ok(())
}

/// Two cut files of one filing are an `ambiguous_document`, and the filer then has no
/// description: no file is chosen over the other. Measured 2026-12-19: 1 of 150 40-F filings.
#[test]
fn two_cut_files_of_one_filing_are_an_ambiguous_document() -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), &aif("a second form"))?;
    extracted(temp.path(), None, false)?;
    let business = agnico_business(temp.path(), None)?;
    let mut read = asked(temp.path(), LATE)?;
    read.rules = forty_f_rules();
    read.ciks = vec![AGNICO_CIK.to_owned()];
    let description = record(&shown(&read)?, AGNICO_CIK)["description_from"].clone();
    assert_eq!(
        (
            business["verdict"].clone(),
            business["refusal"].clone(),
            business["file"].clone(),
            description,
        ),
        (
            json!("refused"),
            json!("ambiguous_document"),
            Value::Null,
            Value::Null
        )
    );
    Ok(())
}

/// `ledger check` waits for every file the rules read, the 40-F's exhibits among them: 10 10-K
/// primaries and 4 distinct 40-F blobs, the wrapper, the form, the analysis and [`DOCUMENT`].
#[test]
fn ledger_check_waits_for_a_40_fs_exhibits_too() -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), MDA)?;
    let waiting = || -> Result<Value, Box<dyn std::error::Error>> {
        let asked = filingvault::ledger::Asked {
            at: NOW.parse()?,
            store: temp.path().to_path_buf(),
            rules: forty_f_rules(),
            holidays: holidays()?,
            limit: 0,
        };
        Ok(filingvault::ledger::check(&asked, NOW.parse()?)?.report["sections_waiting"].clone())
    };
    let before = waiting()?;
    extracted(temp.path(), None, false)?;
    assert_eq!((before, waiting()?), (json!(14), json!(0)));
    Ok(())
}

/// The structural checks read item headings, so a 40-F row, here its primary's refusal, is never
/// counted, though the filer is in the working pool (sha256 of `2809` is 1 modulo 10).
#[test]
fn the_structural_check_counts_no_40_f_row() -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), MDA)?;
    extracted(temp.path(), None, false)?;
    let (file, _) = checked_pool(temp.path())?;
    let forms: Vec<Value> = file["rows"]
        .as_array()
        .map(|rows| rows.iter().map(|row| row["form"].clone()).collect())
        .unwrap_or_default();
    assert_eq!(
        (in_pool(AGNICO_CIK), forms.contains(&json!("40-F"))),
        (true, false)
    );
    Ok(())
}

/// One blob held by two read files of a filing is one document: the same bytes cut twice are
/// no second candidate.
#[test]
fn the_same_bytes_in_two_read_files_are_one_document() -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), &aif("aif"))?;
    extracted(temp.path(), None, false)?;
    let business = agnico_business(temp.path(), None)?;
    assert_eq!(
        (business["verdict"].clone(), business["file"].clone()),
        (json!("cut"), json!(AGNICO_AIF))
    );
    Ok(())
}

/// A blob held by several read files (`EX-99.3` to `EX-99.13` hold [`DOCUMENT`]) is planned once:
/// truncated when any of its attempts is, and waiting since the earliest of them closed.
#[test]
fn a_blob_of_several_read_files_is_planned_once_with_their_truncation_and_earliest_close(
) -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), MDA)?;
    let db = rusqlite::Connection::open(temp.path().join(filingvault::store::LOG))?;
    let shared = "(SELECT a.raw_blob FROM documents d JOIN attempts a ON a.seq = d.seq
                    WHERE d.accession = '0001104659-26-032153' AND d.type = 'EX-99.13')";
    db.execute(
        "UPDATE attempts SET truncated = 1
          WHERE seq = (SELECT seq FROM documents WHERE accession = '0001104659-26-032153'
                                                AND type = 'EX-99.13')",
        [],
    )?;
    extracted(temp.path(), None, false)?;
    db.execute(
        &format!("DELETE FROM sections WHERE raw_blob = {shared}"),
        [],
    )?;
    let earliest: String = db.query_row(
        &format!("SELECT min(closed_at) FROM attempts WHERE raw_blob = {shared}"),
        [],
        |row| row.get(0),
    )?;
    let asked = filingvault::ledger::Asked {
        at: NOW.parse()?,
        store: temp.path().to_path_buf(),
        rules: forty_f_rules(),
        holidays: holidays()?,
        limit: 0,
    };
    let ledger = filingvault::ledger::check(&asked, NOW.parse()?)?.report;
    let again = extracted(temp.path(), None, false)?;
    assert_eq!(
        (
            ledger["sections_waiting"].clone(),
            ledger["sections_cut_through_timestamp_seconds"].clone(),
            again["verdicts"].clone(),
        ),
        (
            json!(1),
            json!(chrono::DateTime::parse_from_rfc3339(&earliest)?.timestamp()),
            json!({"document_truncated": 1}),
        )
    );
    Ok(())
}

/// Under a bound that holds the form's file and not yet the filing's last read file, the
/// filing reads `not_extracted`, never a refusal or a cut that could still change: "not fetched
/// yet" and "refused" stay apart. At the last file's own attempt it reads the cut.
#[test]
fn a_40_f_read_before_its_last_read_file_closes_reads_not_extracted() -> TestResult {
    let temp = TempDir::new()?;
    forty_f_store(temp.path(), MDA)?;
    extracted(temp.path(), None, false)?;
    let last: Vec<String> = count(
        temp.path(),
        "SELECT max(seq) FROM documents WHERE accession = '0001104659-26-032153'",
    )?;
    let last: i64 = last.first().map_or(Ok(0), |seq| seq.parse())?;
    let bound = |through: i64| -> Result<Value, Box<dyn std::error::Error>> {
        let mut read = asked(temp.path(), LATE)?;
        read.rules = forty_f_rules();
        read.ciks = vec![AGNICO_CIK.to_owned()];
        read.through_seq = Some(through);
        Ok(record(&shown(&read)?, AGNICO_CIK)["latest"]["business"]["verdict"].clone())
    };
    assert_eq!(
        (bound(last - 1)?, bound(last)?),
        (json!("not_extracted"), json!("cut"))
    );
    Ok(())
}
