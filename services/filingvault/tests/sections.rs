//! `sections extract`, the cut in `filings show`, and `sections check` (architecture.md section
//! 12.4), over stores the collector wrote through a stub. Every document is synthetic: no filing
//! text enters the repository.

mod support;

use std::path::Path;

use filing_contract::section::{Method, Methods, Rules, Span};
use filingvault::error::FilingsError;
use filingvault::label;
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

/// Every annual accession of the stub's index as a sample file, and its sorted-list sha256.
fn trial_sample(dir: &Path) -> Result<(std::path::PathBuf, String), Box<dyn std::error::Error>> {
    let listed: String = annual_filings()
        .iter()
        .map(|(_, accession)| format!("{accession}\n"))
        .collect();
    let path = dir.join("sample.txt");
    std::fs::write(&path, &listed)?;
    let (_, sha256) = label::sample(listed.as_bytes())?;
    Ok((path, sha256))
}

const MODELS: [&str; 2] = ["a/one-20260101", "b/two-20260101"];
const LABEL_VERSION: &str = "v1";

/// A test's registration: its own sample, this binary's version and two test models.
fn registration(sample_sha256: &str) -> label::Registration {
    label::Registration {
        sample_sha256: sample_sha256.to_owned(),
        extract_version: sections::version_and_rules()
            .map(|(version, _)| version)
            .unwrap_or_default(),
        label_version: LABEL_VERSION.to_owned(),
        models: MODELS.map(str::to_owned),
    }
}

fn states_ask(store: &Path, sample: &Path, out: &Path, sha256: &str) -> label::States {
    label::States {
        store: store.to_path_buf(),
        sample: sample.to_path_buf(),
        out: out.to_path_buf(),
        registration: registration(sha256),
    }
}

fn score_ask(answers: &Path, maps: &Path, sha256: &str) -> label::Score {
    label::Score {
        answers: answers.to_path_buf(),
        maps: maps.to_path_buf(),
        registration: registration(sha256),
    }
}

fn map_of(out: &Path, accession: &str) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(serde_json::from_slice(&std::fs::read(
        out.join(format!("{accession}.map.json")),
    )?)?)
}

/// The state's text of one line id.
fn line_text(out: &Path, accession: &str, id: &str) -> Result<String, Box<dyn std::error::Error>> {
    let state = std::fs::read_to_string(out.join(format!("{accession}.state.txt")))?;
    Ok(state
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{id}\t")).map(str::to_owned))
        .unwrap_or_default())
}

/// Section 8 row FV11: each line's first raw byte is in the map, and the cut's start and end
/// map to the first lines at or after its bytes: the heading and the next item's heading.
/// Mutation 2026-12-03, `line_at_or_after` taking the last line before the byte: red.
#[test]
fn label_states_writes_numbered_lines_and_a_map_that_round_trips_the_cut() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    mixed(&store)?;
    extracted(&store, None, false)?;
    let (sample, sha256) = trial_sample(temp.path())?;
    let out = temp.path().join("states");
    let index = label::label_states(&states_ask(&store, &sample, &out, &sha256))?;
    let documents = index["documents"].as_array().cloned().unwrap_or_default();
    let order: Vec<String> = documents
        .iter()
        .map(|document| {
            document["accession"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    let filed: Vec<String> = annual_filings().into_iter().map(|(_, a)| a).collect();
    assert_eq!(order, filed);
    let mut cuts = 0;
    for accession in &filed {
        let map = map_of(&out, accession)?;
        let starts: Vec<u64> = map["line_starts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        let state = std::fs::read_to_string(out.join(format!("{accession}.state.txt")))?;
        assert!(state.starts_with("Form: 10-K\nL000001\t"), "{accession}");
        assert_eq!(state.lines().count(), starts.len() + 1, "{accession}");
        let cut = &map["cut"];
        let Some(start_byte) = cut["start_byte"].as_u64() else {
            assert_eq!(cut["start_line"], Value::Null, "{accession}");
            continue;
        };
        cuts += 1;
        assert!(!map["contents_lines"].as_array().is_none_or(Vec::is_empty));
        let start_id = cut["start_line"].as_str().unwrap_or_default();
        let index: usize = start_id[1..].parse::<usize>()? - 1;
        assert!(starts[index] >= start_byte, "{accession}");
        assert!(index == 0 || starts[index - 1] < start_byte, "{accession}");
        assert_eq!(line_text(&out, accession, start_id)?, "Item 1. Business");
        let end_id = cut["end_line"].as_str().unwrap_or_default();
        assert_eq!(line_text(&out, accession, end_id)?, "Item 1A. Risk Factors");
    }
    assert_eq!(cuts, 9);
    let again = label::label_states(&states_ask(&store, &sample, &out, &sha256));
    assert!(matches!(again, Err(FilingsError::Usage(_))), "{again:?}");
    Ok(())
}

/// The frozen sample is the only one the command takes. Mutation 2026-12-03, the hash compare
/// removed from `label_states`: red.
#[test]
fn label_states_refuses_a_sample_that_is_not_the_frozen_one_before_the_store() -> TestResult {
    let temp = TempDir::new()?;
    let (sample, _) = trial_sample(temp.path())?;
    let out = temp.path().join("states");
    let refused = label::label_states(&states_ask(
        &temp.path().join("no-store"),
        &sample,
        &out,
        label::FROZEN_SAMPLE_SHA256,
    ));
    assert!(
        matches!(&refused, Err(error) if error.code().name() == "invalid_argument"),
        "{refused:?}"
    );
    assert!(!out.exists());
    Ok(())
}

/// An export in `modelgate label export`'s shape: each document answered by two models.
fn export_of(
    out: &Path,
    answer: impl Fn(usize, usize, &Value) -> Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let index_bytes = std::fs::read(out.join(label::INDEX_FILE))?;
    let index: Value = serde_json::from_slice(&index_bytes)?;
    let mut pairs = Vec::new();
    for (position, document) in index["documents"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let accession = document["accession"].as_str().unwrap_or_default();
        let map = map_of(out, accession)?;
        for (model_at, model) in MODELS.iter().enumerate() {
            pairs.push(json!({
                "accession": accession, "form": document["form"], "model": model,
                "label_version": LABEL_VERSION, "attempts": 1, "outcome": "ok",
                "refusal": null, "closed": true, "usable": true,
                "answer": answer(position, model_at, &map),
                "cost_micro_usd": 1_000, "costless_attempts": 0,
                "latency_ms": 2_000 + model_at * 1_000,
            }));
        }
    }
    Ok(json!({
        "schema": label::EXPORT_SCHEMA,
        "runs": [{"run_id": "r", "ended": true, "stopped_by": null, "label_version": LABEL_VERSION,
                  "states_index_sha256": canon::FileDigest::of(&index_bytes).hex()}],
        "pairs": pairs,
    }))
}

/// The answer the cut would give, or none where the cut refused.
fn as_cut(map: &Value) -> Value {
    let cut = &map["cut"];
    if cut["start_line"].is_null() {
        return json!({"section_present": false, "start_line": null, "start_words": null,
                      "end_line": null, "pointer_only": false});
    }
    json!({"section_present": true, "start_line": cut["start_line"],
           "start_words": "Item 1.", "end_line": cut["end_line"], "pointer_only": false})
}

/// The first line of the contents cluster: a start there is a contents-list start.
fn in_contents(map: &Value) -> Value {
    let mut answer = as_cut(map);
    answer["start_line"] = map["contents_lines"][0].clone();
    answer
}

/// Section 8 row FV11 and section 12.4's metrics. Documents 0 to 9 of the stub, Skyworks the
/// one the cut refuses: document 2 both models start in the contents list, document 3 only the
/// second. Mutations 2026-12-03, each red: the contents test dropped from the consensus;
/// `line_at_or_after` taking the last line before the byte.
#[test]
fn score_labels_maps_both_answers_to_bytes_and_applies_the_registered_rules() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    mixed(&store)?;
    extracted(&store, None, false)?;
    let (sample, sha256) = trial_sample(temp.path())?;
    let out = temp.path().join("states");
    label::label_states(&states_ask(&store, &sample, &out, &sha256))?;
    let export = export_of(&out, |position, model, map| match (position, model) {
        (2, _) | (3, 1) => in_contents(map),
        _ => as_cut(map),
    })?;
    let answers = temp.path().join("export.json");
    std::fs::write(&answers, export.to_string())?;
    let score = label::score_labels(&score_ask(&answers, &out, &sha256))?;
    let skyworks = annual_filings()
        .iter()
        .position(|(cik, _)| cik == SKYWORKS)
        .unwrap_or_default();
    assert!(![2, 3].contains(&skyworks));
    assert_eq!(score["consensus"]["documents"], 9);
    assert_eq!(score["consensus"]["start_in_contents"], 1);
    assert_eq!(
        score["consensus"]["against_cut"],
        json!({"agrees": 7, "differs": 1, "both_absent": 1})
    );
    assert_eq!(score["consensus"]["disagreement_permille"], 100);
    assert_eq!(score["requests_closed"], 20);
    assert_eq!(score["requests_answered"], 20);
    assert_eq!(score["label_version"], LABEL_VERSION);
    assert_eq!(score["rules"]["R1_complete"], true);
    assert_eq!(score["rules"]["R2_usable"], false);
    assert_eq!(score["verdict"], "option_b");
    assert_eq!(score["cost_micro_usd"]["total"], 20_000);
    assert_eq!(score["cost_micro_usd"]["per_consensus_document"], 2_223);
    assert_eq!(score["models"][1]["latency_ms"]["p50"], 3_000);
    assert_eq!(
        score["agreement_per_element"]["10-K"]["start"],
        json!({"agree": 8, "of": 9})
    );
    let printed = score.to_string();
    for accession in annual_filings().iter().map(|(_, accession)| accession) {
        assert!(!printed.contains(accession.as_str()), "{accession}");
    }
    assert!(!printed.contains("Item 1"), "no filing text");
    Ok(())
}

/// An export made from other states, or a run that stopped or never ended, is never scored as
/// complete; a closed-hours pause is not a stop. Mutations 2026-12-03, each red: the states check
/// removed; the stop ignored; `run["ended"] != true` removed; `window_closed` back in `STOPS`.
#[test]
fn score_labels_refuses_another_states_export_and_reads_a_stopped_run_as_incomplete() -> TestResult
{
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    mixed(&store)?;
    extracted(&store, None, false)?;
    let (sample, sha256) = trial_sample(temp.path())?;
    let out = temp.path().join("states");
    label::label_states(&states_ask(&store, &sample, &out, &sha256))?;
    let mut export = export_of(&out, |_, _, map| as_cut(map))?;
    let answers = temp.path().join("export.json");
    let score = |export: &Value| -> Result<Value, Box<dyn std::error::Error>> {
        std::fs::write(&answers, export.to_string())?;
        Ok(label::score_labels(&score_ask(&answers, &out, &sha256))?)
    };
    export["runs"][0]["stopped_by"] = json!("cost_cap_reached");
    let stopped = score(&export)?;
    assert_eq!(
        (
            stopped["rules"]["R1_complete"].clone(),
            stopped["verdict"].clone()
        ),
        (json!(false), json!("inconclusive"))
    );
    export["runs"][0]["stopped_by"] = json!("window_closed");
    assert_eq!(score(&export)?["rules"]["R1_complete"], true, "a pause");
    export["runs"][0]["stopped_by"] = Value::Null;
    export["runs"][0]["ended"] = json!(false);
    assert_eq!(
        score(&export)?["rules"]["R1_complete"],
        false,
        "a run with no ended event may have met a stop"
    );
    export["runs"][0]["ended"] = json!(true);
    if let Some(pair) = export["pairs"][0].as_object_mut() {
        pair.remove("cost_micro_usd");
    }
    assert!(
        score(&export).is_err(),
        "a pair with no cost is not a cost of 0"
    );
    export["runs"][0]["states_index_sha256"] = json!("0".repeat(64));
    assert!(score(&export).is_err());
    Ok(())
}

/// R1 reads answered, not closed (section 12.4, amended 2026-12-03): a failed pair is a vendor
/// error, never the model's unusable answer, and two unusable answers are never consensus.
/// Mutations 2026-12-03, each red: `[Some(left), Some(right)] =>` without the usable guard;
/// R1 counting `closed` in place of `answered`.
#[test]
fn a_failed_or_unusable_pair_is_never_consensus_and_a_failed_send_is_not_an_answer() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    mixed(&store)?;
    extracted(&store, None, false)?;
    let (sample, sha256) = trial_sample(temp.path())?;
    let out = temp.path().join("states");
    label::label_states(&states_ask(&store, &sample, &out, &sha256))?;
    let mut export = export_of(&out, |_, _, map| as_cut(map))?;
    let answers = temp.path().join("export.json");
    let score = |export: &Value| -> Result<Value, Box<dyn std::error::Error>> {
        std::fs::write(&answers, export.to_string())?;
        Ok(label::score_labels(&score_ask(&answers, &out, &sha256))?)
    };
    let clean = score(&export)?;
    for at in [0, 1] {
        export["pairs"][at]["usable"] = json!(false);
        export["pairs"][at]["answer"] = Value::Null;
        export["pairs"][at]["outcome"] = json!("unparseable");
    }
    let unusable = score(&export)?;
    assert_eq!(
        unusable["consensus"]["documents"].as_u64(),
        clean["consensus"]["documents"]
            .as_u64()
            .map(|count| count - 1)
    );
    assert_eq!(unusable["rules"]["R1_complete"], true);
    assert_eq!(unusable["per_document"][0]["consensus"], false);
    for at in [0, 1] {
        export["pairs"][at]["outcome"] = json!("failed");
        export["pairs"][at]["costless_attempts"] = json!(2);
    }
    let failed = score(&export)?;
    assert_eq!(failed["requests_answered"], 18);
    assert_eq!(failed["requests_closed"], 20);
    assert_eq!(failed["models"][0]["failed"], 1);
    assert_eq!(
        (
            failed["rules"]["R1_complete"].clone(),
            failed["verdict"].clone()
        ),
        (json!(false), json!("inconclusive"))
    );
    assert_eq!(
        failed["cost_micro_usd"]["total"],
        Value::Null,
        "a send with no cost"
    );
    Ok(())
}

/// Section 12.4's registration binds the score: another sample or extract_version in the
/// states, another label_version in a run or a pair, another model, or one pair twice is
/// refused. Mutations 2026-12-03, each red: the index check removed; the label_version check
/// removed; the model check removed; the duplicate check removed.
#[test]
fn score_labels_refuses_what_the_registration_does_not_name() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    mixed(&store)?;
    extracted(&store, None, false)?;
    let (sample, sha256) = trial_sample(temp.path())?;
    let out = temp.path().join("states");
    label::label_states(&states_ask(&store, &sample, &out, &sha256))?;
    let export = export_of(&out, |_, _, map| as_cut(map))?;
    let answers = temp.path().join("export.json");
    let score = |export: &Value, ask: &label::Score| -> Result<Value, FilingsError> {
        std::fs::write(&answers, export.to_string()).map_err(FilingsError::Io)?;
        label::score_labels(ask)
    };
    let ask = score_ask(&answers, &out, &sha256);
    assert!(score(&export, &ask).is_ok());
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 4] = [
        ("run label_version", |export| {
            export["runs"][0]["label_version"] = json!("v2");
        }),
        ("pair label_version", |export| {
            export["pairs"][3]["label_version"] = json!("v2");
        }),
        ("model", |export| {
            export["pairs"][1]["model"] = json!("c/three-20260101");
        }),
        ("twice", |export| {
            export["pairs"][1]["model"] = export["pairs"][0]["model"].clone();
        }),
    ];
    for (name, edit) in edits {
        let mut edited = export.clone();
        edit(&mut edited);
        let refused = score(&edited, &ask);
        assert!(
            matches!(&refused, Err(error) if error.code().name() == "input_unparseable"),
            "{name}: {refused:?}"
        );
    }
    for other in [
        label::Registration {
            sample_sha256: "0".repeat(64),
            ..ask.registration.clone()
        },
        label::Registration {
            extract_version: "0".repeat(64),
            ..ask.registration.clone()
        },
    ] {
        let refused = score(
            &export,
            &label::Score {
                registration: other,
                ..ask.clone()
            },
        );
        assert!(refused.is_err(), "{refused:?}");
    }
    Ok(())
}

/// The states are cut under the registered extract_version only. Mutation 2026-12-03, the
/// version compare removed from `label_states`: red.
#[test]
fn label_states_refuses_a_binary_whose_extract_version_is_not_the_registered_one() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    mixed(&store)?;
    extracted(&store, None, false)?;
    let (sample, sha256) = trial_sample(temp.path())?;
    let out = temp.path().join("states");
    let mut ask = states_ask(&store, &sample, &out, &sha256);
    ask.registration.extract_version = "0".repeat(64);
    let refused = label::label_states(&ask);
    assert!(
        matches!(&refused, Err(error) if error.code().name() == "invalid_argument"),
        "{refused:?}"
    );
    assert!(!out.exists());
    Ok(())
}
