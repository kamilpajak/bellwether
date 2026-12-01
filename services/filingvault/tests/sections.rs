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

/// A store whose every annual filing holds `document(accession)` as its primary document.
fn store_with(store: &Path, document: impl Fn(&str) -> Vec<u8>) -> TestResult {
    let stub = annual_filings()
        .iter()
        .fold(Stub::sec(), |stub, (cik, accession)| {
            stub.replacing(
                &manifest_url(cik, accession),
                Reply::Status(OK, original(accession, cik)),
            )
            .replacing(
                &document_url(cik, accession),
                Reply::Status(OK, document(accession)),
            )
        });
    run(store, &stub, RUN)??;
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
        dry_run,
    };
    Ok(extract(&ask, &Tick::at(EXTRACTED)?)?)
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

/// §8 row FV5's `extract_version` clause: a row of another version is read only when named, and
/// a row written after `--at` is not read. Mutation 2026-12-01, the version left out of
/// `store::section_of`: red here.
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
    named.extract_version = None;
    named.at = "2026-11-12T23:59:59Z".parse()?;
    let before = record(&shown(&named)?, &cik)["latest"]["business"].clone();
    assert_eq!(
        (own, other_read, before["verdict"].clone()),
        (json!("not_extracted"), json!("cut"), json!("not_extracted"))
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
