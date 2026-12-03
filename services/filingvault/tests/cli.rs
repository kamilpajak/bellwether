//! The binary: one JSON value on stdout for 0, 1 and 8, one error object on stderr otherwise, and
//! a `schema` generated from the parser. Nothing here reaches the network: each command below
//! stops before the first request, and `filings show` makes none.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use filingvault::error::ErrorCode;
use filingvault::store::LOCK;
use serde_json::Value;
use tempfile::TempDir;
use vault_core::lease::Lease;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CONTACT: &str = "bellwether collector contact@example.test";
const RULES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/filingvault.rules.json");
const LAG_POLICY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/policy/observation-lag.json");

fn filingvault(args: &[&str]) -> Result<Output, std::io::Error> {
    Command::new(env!("CARGO_BIN_EXE_filingvault"))
        .args(args)
        .env("BELLWETHER_FEED_CONTACT", CONTACT)
        .env_remove("BELLWETHER_FEED_CONTACT_FILE")
        .output()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap_or_default()
}

/// Row N1: the binary every test here spawns refuses any host but the loopback, so a test whose
/// lease, flag or gate is mutated away still sends nothing to SEC. Only the guard holds the text.
/// Mutation 2026-11-27, `loopback-only` dropped from this crate's dev-dependency: red.
#[test]
fn the_binary_the_tests_spawn_sends_to_loopback_only() -> TestResult {
    let binary = std::fs::read(env!("CARGO_BIN_EXE_filingvault"))?;
    let guard = news_provider::LOOPBACK_ONLY_REFUSAL.as_bytes();
    assert!(binary.windows(guard.len()).any(|bytes| bytes == guard));
    Ok(())
}

/// Mutations 2026-11-27, each red here: `lease_held` left out of `ErrorCode::ALL`; no code
/// retryable.
#[test]
fn the_schema_names_every_command_option_exit_and_error_code() -> TestResult {
    let out = filingvault(&["schema"])?;
    let schema: Value = serde_json::from_slice(&out.stdout)?;
    let commands = schema["commands"].as_array().cloned().unwrap_or_default();
    let paths: Vec<Value> = commands
        .iter()
        .map(|command| command["path"].clone())
        .collect();
    let collect = commands
        .iter()
        .find(|command| command["path"] == serde_json::json!(["filings", "collect"]))
        .cloned()
        .unwrap_or_default();
    let pace_root = collect["options"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["name"] == "pace-root"))
        .map(|option| option["required"].clone());
    let codes: Vec<(String, u64, bool)> = schema["error_codes"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|code| {
            (
                code["code"].as_str().unwrap_or_default().to_owned(),
                code["exit"].as_u64().unwrap_or_default(),
                code["retryable"].as_bool().unwrap_or_default(),
            )
        })
        .collect();
    let expected: Vec<(String, u64, bool)> = [
        ("invalid_argument", 2, false),
        ("input_absent", 4, false),
        ("input_unparseable", 2, false),
        ("input_schema_mismatch", 2, false),
        ("holidays_uncovered", 2, false),
        ("credential_contact_missing", 2, false),
        ("io_failed", 2, false),
        ("pace_root_split", 2, false),
        ("lease_held", 7, true),
        ("robots_stopped", 7, true),
        ("traffic_stopped", 7, true),
        ("gate_refused", 7, true),
        ("partial_collect", 8, false),
    ]
    .map(|(code, exit, retryable)| (code.to_owned(), exit, retryable))
    .to_vec();
    assert_eq!(
        (
            out.status.code(),
            paths,
            pace_root,
            collect["exits"]
                .as_object()
                .map(|exits| exits.keys().cloned().collect::<Vec<String>>()),
            codes.len(),
            codes,
        ),
        (
            Some(0),
            vec![
                serde_json::json!(["filings", "collect"]),
                serde_json::json!(["filings", "show"]),
                serde_json::json!(["ledger", "check"]),
                serde_json::json!(["sections", "extract"]),
                serde_json::json!(["sections", "check"]),
                serde_json::json!(["sections", "label-states"]),
                serde_json::json!(["sections", "score-labels"]),
                serde_json::json!(["snapshot"]),
                serde_json::json!(["blobs", "verify"]),
                serde_json::json!(["blobs", "pack"]),
                serde_json::json!(["schema"]),
            ],
            Some(serde_json::json!(true)),
            Some(
                vec!["0", "2", "4", "7", "8"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            ),
            ErrorCode::ALL.len(),
            expected,
        )
    );
    Ok(())
}

/// Section 5.1's iff rule. Mutation 2026-11-27, the error object written to stdout: red.
#[test]
fn an_error_writes_one_object_to_stderr_and_nothing_to_stdout() -> TestResult {
    let store = TempDir::new()?;
    let root = TempDir::new()?;
    let absent = store.path().join("no-rules.json");
    let missing = filingvault(&[
        "filings",
        "collect",
        "--store",
        text(store.path()),
        "--pace-root",
        text(root.path()),
        "--rules",
        text(&absent),
        "--lag-policy",
        LAG_POLICY,
        "--format",
        "json",
    ])?;
    let held = Lease::take(&store.path().join(LOCK))?;
    let leased = filingvault(&[
        "filings",
        "collect",
        "--store",
        text(store.path()),
        "--pace-root",
        text(root.path()),
        "--rules",
        RULES,
        "--lag-policy",
        LAG_POLICY,
        "--format",
        "json",
    ])?;
    drop(held);
    let object = |out: &Output| -> Result<(Option<i32>, usize, Value), serde_json::Error> {
        Ok((
            out.status.code(),
            out.stdout.len(),
            serde_json::from_slice::<Value>(&out.stderr)?["code"].clone(),
        ))
    };
    assert_eq!(
        (object(&missing)?, object(&leased)?),
        (
            (Some(4), 0, serde_json::json!("input_absent")),
            (Some(7), 0, serde_json::json!("lease_held"))
        )
    );
    Ok(())
}

/// Everything but the mutation: the plan comes back, says the store is absent, and no store,
/// lease or log is made; the lag the run would date filings by is the committed file's 86,741 s.
/// Mutations 2026-11-27, each red here: the dry run opening the writer; `store` left out of the
/// report (review EF4). Mutation 2026-11-28, `filings collect` handing the run a lag of 0 s
/// after reading the file: red here.
#[test]
fn a_dry_run_plans_from_the_store_and_creates_nothing() -> TestResult {
    let temp = TempDir::new()?;
    let root = TempDir::new()?;
    let store = temp.path().join("store");
    let out = filingvault(&[
        "filings",
        "collect",
        "--store",
        text(&store),
        "--pace-root",
        text(root.path()),
        "--rules",
        RULES,
        "--lag-policy",
        LAG_POLICY,
        "--dry-run",
        "--format",
        "json",
    ])?;
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(
        (
            out.status.code(),
            report["dry_run"].clone(),
            report["store"].clone(),
            report["planned"]["listings"]
                .as_array()
                .map(Vec::len)
                .unwrap_or_default()
                > 4,
            store.exists(),
            std::fs::read_dir(root.path())?.count(),
            report["lag"]["seconds"].clone(),
        ),
        (
            Some(0),
            serde_json::json!(true),
            serde_json::json!("absent"),
            true,
            false,
            0,
            serde_json::json!(86_741)
        )
    );
    Ok(())
}

/// Owner decision 2026-11-29: a `--lag-policy` other than the store's previous run's is exit 2,
/// `input_schema_mismatch`, stdout empty, and `schema` names it under the exit.
#[test]
fn a_dry_run_under_a_lag_policy_other_than_the_previous_runs_exits_2() -> TestResult {
    let temp = TempDir::new()?;
    let root = TempDir::new()?;
    let store = temp.path().join("store");
    support::run(&store, &support::Stub::sec(), support::RUN)??;
    let policy = temp.path().join("lag.json");
    std::fs::write(
        &policy,
        std::fs::read_to_string(LAG_POLICY)?.replace("86741", "3600"),
    )?;
    let out = filingvault(&[
        "filings",
        "collect",
        "--store",
        text(&store),
        "--pace-root",
        text(root.path()),
        "--rules",
        RULES,
        "--lag-policy",
        text(&policy),
        "--dry-run",
        "--format",
        "json",
    ])?;
    let schema: Value = serde_json::from_slice(&filingvault(&["schema"])?.stdout)?;
    let exit_2 = schema["commands"]
        .as_array()
        .and_then(|commands| {
            commands
                .iter()
                .find(|command| command["path"] == serde_json::json!(["filings", "collect"]))
        })
        .map(|collect| {
            collect["exits"]["2"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .unwrap_or_default();
    assert_eq!(
        (
            out.status.code(),
            out.stdout.len(),
            serde_json::from_slice::<Value>(&out.stderr)?["details"]["read"]["seconds"].clone(),
            exit_2.contains("a --lag-policy other than the store's previous run's"),
        ),
        (Some(2), 0, serde_json::json!(3_600), true)
    );
    Ok(())
}

/// A rules file the plan cannot use is refused before any store or request: a form holding a
/// space (the index's form is its first word, so it never matches) and a `fill_days` past the
/// calendar's start. Before 2026-11-27 the first planned no row and the second panicked, exit 101.
#[test]
fn a_dry_run_refuses_a_spaced_form_and_a_fill_window_past_the_calendar() -> TestResult {
    let temp = TempDir::new()?;
    let root = TempDir::new()?;
    let mut refused = Vec::new();
    let mut spaced = rules_with("forms", Some(serde_json::json!(["DEF 14A"])));
    spaced["exhibits"] = serde_json::json!({"DEF 14A": []});
    let past = rules_with("fill_days", Some(serde_json::json!(4_294_967_295_u64)));
    for body in [spaced, past] {
        let rules = temp.path().join("rules.json");
        std::fs::write(&rules, body.to_string())?;
        let out = filingvault(&[
            "filings",
            "collect",
            "--store",
            text(&temp.path().join("store")),
            "--pace-root",
            text(root.path()),
            "--rules",
            text(&rules),
            "--lag-policy",
            LAG_POLICY,
            "--dry-run",
            "--format",
            "json",
        ])?;
        let code =
            serde_json::from_slice::<Value>(&out.stderr).map(|object| object["code"].clone());
        refused.push((out.status.code(), out.stdout.len(), code.ok()));
    }
    let expected = (Some(2), 0, Some(serde_json::json!("input_unparseable")));
    assert_eq!(refused, vec![expected.clone(), expected]);
    Ok(())
}

/// A `filingvault.rules/3` body the reader takes whole: each refusal case below changes one field.
fn rules_base() -> Value {
    serde_json::json!({
        "schema": "filingvault.rules/3",
        "forms": ["10-K", "10-K/A", "40-F"],
        "exhibits": {"10-K": ["EX-21"], "40-F": []},
        "text_extensions": ["htm", "TXT"],
        "fill_days": 456,
        "filing_budget": 1800
    })
}

/// [`rules_base`] with `key` set to `value`, or removed for `None`.
fn rules_with(key: &str, value: Option<Value>) -> Value {
    let mut body = rules_base();
    if let Some(object) = body.as_object_mut() {
        match value {
            Some(value) => object.insert(key.to_owned(), value),
            None => object.remove(key),
        };
    }
    body
}

/// Each body read, `Ok(())` or the reason of an `input_unparseable` refusal.
fn read_each(bodies: &[Value]) -> Result<Vec<Result<(), String>>, Box<dyn std::error::Error>> {
    let temp = TempDir::new()?;
    let rules = temp.path().join("rules.json");
    let mut read = Vec::new();
    for body in bodies {
        std::fs::write(&rules, body.to_string())?;
        read.push(match filingvault::rules::read(&rules) {
            Ok(_) => Ok(()),
            Err(filingvault::error::FilingsError::Unparseable { why, .. }) => Err(why),
            Err(other) => Err(format!("not unparseable: {other}")),
        });
    }
    Ok(read)
}

/// The committed rules file carries the budget of section 12.2, 1,800; a file of an older schema,
/// or one whose `filing_budget` is absent or no count, is refused by that field and never read
/// as a default. Mutations 2026-11-28, each red here: the schema check dropped; an absent budget
/// read as 0.
#[test]
fn a_rules_file_without_a_filing_budget_or_of_schema_1_is_refused() -> TestResult {
    let committed = filingvault::rules::read(Path::new(RULES))?.filing_budget;
    let read = read_each(&[
        rules_base(),
        rules_with("schema", Some(serde_json::json!("filingvault.rules/1"))),
        rules_with("schema", Some(serde_json::json!("filingvault.rules/2"))),
        rules_with("filing_budget", None),
        rules_with("filing_budget", Some(serde_json::json!(-1))),
        rules_with("filing_budget", Some(serde_json::json!("1800"))),
    ])?;
    let schema = Err("schema is not filingvault.rules/3".to_owned());
    let budget = Err("filing_budget is not a count of filings".to_owned());
    assert_eq!(
        (committed, read),
        (
            1_800,
            vec![
                Ok(()),
                schema.clone(),
                schema,
                budget.clone(),
                budget.clone(),
                budget
            ]
        )
    );
    Ok(())
}

/// The committed file's exhibit list is section 12.3's, keyed by form family; a body with one
/// defect in `exhibits` or `text_extensions` is refused by that field, never read as an empty list.
#[test]
fn a_rules_file_whose_exhibit_list_is_unreadable_is_refused() -> TestResult {
    let committed = filingvault::rules::read(Path::new(RULES))?.exhibits;
    let exhibits = |list: Value| rules_with("exhibits", Some(list));
    let extensions = |list: Value| rules_with("text_extensions", Some(list));
    let read = read_each(&[
        rules_base(),
        rules_with("exhibits", None),
        rules_with("text_extensions", None),
        exhibits(serde_json::json!({"10-K": ["EX-21"]})),
        exhibits(serde_json::json!({"10-K": ["EX-21"], "40-F": [], "10-K/A": []})),
        exhibits(serde_json::json!({"10-K": ["EX-21"], "40-F": [], "20-F": []})),
        exhibits(serde_json::json!({"10-K": ["GRAPHIC"], "40-F": []})),
        exhibits(serde_json::json!({"10-K": ["EX-"], "40-F": []})),
        exhibits(serde_json::json!({"10-K": ["EX-21 "], "40-F": []})),
        exhibits(serde_json::json!({"10-K": ["EX-21", "EX-21"], "40-F": []})),
        exhibits(serde_json::json!({"10-K": "EX-21", "40-F": []})),
        extensions(serde_json::json!([])),
        extensions(serde_json::json!([".htm"])),
        extensions(serde_json::json!(["htm", "HTM"])),
        extensions(serde_json::json!([""])),
    ])?;
    let types = || Err("exhibits of \"10-K\" is not a list of distinct EX- types".to_owned());
    let no_family = |key: &str| Err(format!("exhibits key {key:?} is no family of forms"));
    let text = || Err("text_extensions is not a list of distinct extensions".to_owned());
    let list = |types: &[&str]| types.iter().map(|kind| (*kind).to_owned()).collect();
    assert_eq!(
        (committed.by_family, committed.text_extensions, read,),
        (
            [
                ("10-K".to_owned(), list(&["EX-21", "EX-13"])),
                ("10-KT".to_owned(), list(&["EX-21", "EX-13"])),
                ("20-F".to_owned(), Vec::new()),
                ("40-F".to_owned(), list(&["EX-99"])),
            ]
            .into_iter()
            .collect(),
            list(&["htm", "html", "txt"]),
            vec![
                Ok(()),
                Err("exhibits is not an object of form families".to_owned()),
                text(),
                Err("exhibits has no key for the family \"40-F\"".to_owned()),
                no_family("10-K/A"),
                no_family("20-F"),
                types(),
                types(),
                types(),
                types(),
                types(),
                text(),
                text(),
                text(),
                text(),
            ]
        )
    );
    Ok(())
}

/// A refusal of the parser is the same object as any other under `--format json`, and help is
/// still a result (review of 2026-11-27, F6). Before then clap wrote its own text, no `code`.
#[test]
fn a_parser_refusal_is_an_invalid_argument_object_and_help_is_a_result() -> TestResult {
    let refused = filingvault(&[
        "ledger", "check", "--at", "notadate", "--store", "s", "--rules", "r", "--format", "json",
    ])?;
    let help = filingvault(&["ledger", "check", "--help"])?;
    let object: Value = serde_json::from_slice(&refused.stderr)?;
    assert_eq!(
        (
            refused.status.code(),
            refused.stdout.len(),
            object["code"].clone(),
            object["retryable"].clone(),
            help.status.code(),
            help.stdout.is_empty(),
        ),
        (
            Some(2),
            0,
            serde_json::json!("invalid_argument"),
            serde_json::json!(false),
            Some(0),
            false
        )
    );
    Ok(())
}

/// `ledger check` reads its holiday list before the store: a missing list is `input_absent`
/// naming the list, never a list of no holiday (owner decision 1 of 2026-11-27, R6). Mutation
/// 2026-11-27, `--holidays` ignored and the committed list read: red here.
#[test]
fn ledger_check_refuses_a_missing_holiday_list_before_the_store() -> TestResult {
    let temp = TempDir::new()?;
    let absent = temp.path().join("no-holidays.json");
    let out = filingvault(&[
        "ledger",
        "check",
        "--at",
        "2026-11-20T00:00:00Z",
        "--store",
        text(temp.path()),
        "--rules",
        RULES,
        "--holidays",
        text(&absent),
        "--format",
        "json",
    ])?;
    let object: Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(
        (
            out.status.code(),
            object["code"].clone(),
            object["message"]
                .as_str()
                .is_some_and(|message| message.contains("no-holidays.json")),
        ),
        (Some(4), serde_json::json!("input_absent"), true)
    );
    Ok(())
}

/// Row R6: an absent lag policy is `input_absent`, exit 4, and one naming no `edgar_filings`
/// `vendor_archive` lag is `input_unparseable`, exit 2; each before the store, so before any
/// request. Mutation 2026-11-28, the missing entry read as a lag of 0 s: red here.
#[test]
fn an_absent_lag_policy_or_one_without_the_filings_entry_stops_the_run_before_any_request(
) -> TestResult {
    let mut found = Vec::new();
    for policy in [
        concat!(env!("CARGO_MANIFEST_DIR"), "/policy/absent.json"),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../news-provider/policy/observation-lag.json"
        ),
    ] {
        let temp = TempDir::new()?;
        let root = TempDir::new()?;
        let store = temp.path().join("store");
        let out = filingvault(&[
            "filings",
            "collect",
            "--store",
            text(&store),
            "--pace-root",
            text(root.path()),
            "--rules",
            RULES,
            "--lag-policy",
            policy,
            "--format",
            "json",
        ])?;
        let code =
            serde_json::from_slice::<Value>(&out.stderr).map(|object| object["code"].clone());
        found.push((
            out.status.code(),
            out.stdout.len(),
            code.ok(),
            store.exists(),
        ));
    }
    assert_eq!(
        found,
        vec![
            (Some(4), 0, Some(serde_json::json!("input_absent")), false),
            (
                Some(2),
                0,
                Some(serde_json::json!("input_unparseable")),
                false
            ),
        ]
    );
    Ok(())
}

const SHOW_AT: &str = "2026-11-20T00:00:00Z";

/// Every file under `root` with the sha256 of its bytes, by path.
fn files(root: &Path) -> Result<Vec<(PathBuf, String)>, std::io::Error> {
    let mut found = Vec::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(directory) = open.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.is_dir() {
                open.push(path);
            } else {
                let digest = canon::FileDigest::of(&std::fs::read(&path)?)
                    .hex()
                    .to_owned();
                found.push((path, digest));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// The lease the run released, retried for at most 2 s. Taken once, it was `LeaseHeld` in 5 of
/// 33 runs of this target (2026-11-29); the suspected holder, not shown, is a sibling test's
/// child between its fork and its exec.
fn lease_after_the_run(lock: &Path) -> Result<Lease, vault_core::LeaseError> {
    let mut tries = 0;
    loop {
        match Lease::take(lock) {
            Err(vault_core::LeaseError::LeaseHeld(_)) if tries < LEASE_TRIES => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(LEASE_WAIT_MS));
            }
            taken => return taken,
        }
    }
}

const LEASE_TRIES: u32 = 40;
const LEASE_WAIT_MS: u64 = 50;

/// `filings show` over `store`, with `extra` after the required options.
fn show_args<'a>(store: &'a Path, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "filings",
        "show",
        "--at",
        SHOW_AT,
        "--store",
        text(store),
        "--rules",
        RULES,
        "--lag-policy",
        LAG_POLICY,
    ];
    args.extend_from_slice(extra);
    args
}

/// The reader needs no contact, no pace root and no lease, sends nothing (it builds no `Wire`:
/// `repo_invariants::pace_roots`) and leaves every byte of the store as it was. Mutation: the
/// command reading the contact before the store.
#[test]
fn filings_show_needs_no_contact_or_pace_root_and_changes_no_byte_of_the_store() -> TestResult {
    let store = TempDir::new()?;
    support::run(store.path(), &support::Stub::sec(), support::RUN)??;
    let held = lease_after_the_run(&store.path().join(LOCK))?;
    let before = files(store.path())?;
    let out = Command::new(env!("CARGO_BIN_EXE_filingvault"))
        .args(show_args(store.path(), &["--format", "json"]))
        .env_remove("BELLWETHER_FEED_CONTACT")
        .env_remove("BELLWETHER_FEED_CONTACT_FILE")
        .output()?;
    let after = files(store.path())?;
    drop(held);
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(
        (
            out.status.code(),
            report["schema"].clone(),
            report["filers"]["count"].clone(),
            before.len(),
            after == before,
        ),
        (
            Some(0),
            serde_json::json!("filingvault.filings/1"),
            serde_json::json!(9),
            after.len(),
            true
        )
    );
    Ok(())
}

/// The manifest names the command's options, exits and output, read from the parser and the
/// tables. Mutation: `filings show` left out of `EXITS`.
#[test]
fn the_schema_lists_filings_show_with_its_exits_output_and_options() -> TestResult {
    let out = filingvault(&["schema"])?;
    let schema: Value = serde_json::from_slice(&out.stdout)?;
    let show = schema["commands"]
        .as_array()
        .and_then(|commands| {
            commands
                .iter()
                .find(|command| command["path"] == serde_json::json!(["filings", "show"]))
        })
        .cloned()
        .unwrap_or_default();
    let options: Vec<(String, Value, Value)> = show["options"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|option| {
            (
                option["name"].as_str().unwrap_or_default().to_owned(),
                option["required"].clone(),
                option["default"].clone(),
            )
        })
        .collect();
    let exits = show["exits"]
        .as_object()
        .map(|exits| exits.keys().cloned().collect::<Vec<String>>());
    let formats = show["options"]
        .as_array()
        .and_then(|options| options.iter().find(|option| option["name"] == "format"))
        .map(|option| option["values"].clone());
    let named = |name: &str, required: bool, default: Value| {
        (name.to_owned(), Value::from(required), default)
    };
    assert_eq!(
        (show["output"].clone(), exits, formats, options),
        (
            serde_json::json!("filingvault.filings/1"),
            Some(["0", "1", "2", "4", "7", "8"].map(str::to_owned).to_vec()),
            Some(serde_json::json!(["human", "json", "ndjson"])),
            vec![
                named("at", true, Value::Null),
                named("store", true, Value::Null),
                named("rules", true, Value::Null),
                named("lag-policy", true, Value::Null),
                named("through-seq", false, Value::Null),
                named("cik", false, Value::Null),
                named("form", false, Value::Null),
                named("limit", false, serde_json::json!("50")),
                named("fields", false, Value::Null),
                named("extract-version", false, Value::Null),
                named("section-text", false, Value::Null),
                named("accept-unmeasured-cut", false, Value::Null),
                named("format", false, serde_json::json!("human")),
            ]
        )
    );
    Ok(())
}

/// R6: no store is `input_absent`, exit 4, and the reader creates nothing. Mutation: the store
/// opened by the writer's opener.
#[test]
fn filings_show_without_a_store_exits_4_and_creates_nothing() -> TestResult {
    let root = TempDir::new()?;
    let store = root.path().join("absent");
    let out = filingvault(&show_args(&store, &["--format", "json"]))?;
    let object: Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(
        (
            out.status.code(),
            out.stdout.len(),
            object["code"].clone(),
            store.exists()
        ),
        (Some(4), 0, serde_json::json!("input_absent"), false)
    );
    Ok(())
}

/// The human rendering carries a record's facts: under `listed_not_held` the listing and its
/// last attempt, and under `--fields` the fields named and no other. Mutation: the state column
/// written as the CIK.
#[test]
fn filings_show_for_a_person_prints_the_state_the_last_attempt_and_only_the_fields_named(
) -> TestResult {
    let store = TempDir::new()?;
    let stub = support::Stub::sec().replacing(
        &support::manifest_url("4127", "0000004127-26-000055"),
        support::Reply::Status(404, b"Not Found".to_vec()),
    );
    support::run(store.path(), &stub, support::RUN)??;
    let out = filingvault(&show_args(
        store.path(),
        &["--cik", "4127", "--fields", "listed"],
    ))?;
    let text = String::from_utf8(out.stdout)?;
    let lines: Vec<&str> = text.lines().collect();
    let listed = lines.get(1).is_some_and(|line| {
        line.starts_with("  listed") && line.contains(r#""verdict":"permanent_failure""#)
    });
    assert_eq!(
        (
            out.status.code(),
            lines.first().copied(),
            listed,
            text.contains("latest")
        ),
        (Some(8), Some("4127 listed_not_held"), true, false)
    );
    Ok(())
}

/// The streaming shape: one compact object per record with `type` and `sequence`, and the
/// envelope without the records last. Mutation: the summary written first.
#[test]
fn filings_show_writes_one_ndjson_line_per_record_and_a_summary_last() -> TestResult {
    let store = TempDir::new()?;
    support::run(store.path(), &support::Stub::sec(), support::RUN)??;
    let out = filingvault(&show_args(
        store.path(),
        &["--limit", "2", "--format", "ndjson"],
    ))?;
    let lines: Vec<Value> = String::from_utf8(out.stdout)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let shape: Vec<(Value, Value, Value)> = lines
        .iter()
        .map(|line| {
            (
                line["type"].clone(),
                line["sequence"].clone(),
                line["cik"].clone(),
            )
        })
        .collect();
    let summary = lines.last().cloned().unwrap_or_default();
    let line = |kind: &str, sequence: u8, cik: Value| {
        (serde_json::json!(kind), serde_json::json!(sequence), cik)
    };
    assert_eq!(
        (
            out.status.code(),
            shape,
            summary["filers"].get("records").is_none(),
            summary["filers"]["count"].clone(),
        ),
        (
            Some(0),
            vec![
                line("filer", 0, serde_json::json!("4127")),
                line("filer", 1, serde_json::json!("883107")),
                line("summary", 2, Value::Null),
            ],
            true,
            serde_json::json!(9)
        )
    );
    Ok(())
}

/// A parser refusal under `--format ndjson` is one
/// error object on stderr, as under `--format json`.
#[test]
fn a_refused_argument_under_ndjson_is_an_error_object() -> TestResult {
    let root = TempDir::new()?;
    let out = filingvault(&show_args(
        root.path(),
        &["--limit", "many", "--format", "ndjson"],
    ))?;
    let object: Value = serde_json::from_slice(&out.stderr)?;
    assert_eq!(
        (out.status.code(), out.stdout.len(), object["code"].clone()),
        (Some(2), 0, serde_json::json!("invalid_argument"))
    );
    Ok(())
}

/// The unit's `--deadline-after 7080` is the command's start plus 7,080 s, printed as `deadline`
/// beside the run's `at`, which is read after it and printed in whole seconds; with `--deadline`
/// it is refused as usage. Mutation 2026-12-01, `--deadline-after` not mapped to the
/// run's deadline: red here.
#[test]
fn deadline_after_is_the_runs_start_plus_the_seconds_and_excludes_deadline() -> TestResult {
    let temp = TempDir::new()?;
    let root = TempDir::new()?;
    let store = temp.path().join("store");
    let args = |extra: &[&'static str]| -> Vec<String> {
        let mut args: Vec<String> = [
            "filings",
            "collect",
            "--store",
            text(&store),
            "--pace-root",
            text(root.path()),
            "--rules",
            RULES,
            "--lag-policy",
            LAG_POLICY,
            "--dry-run",
            "--format",
            "json",
        ]
        .map(str::to_owned)
        .to_vec();
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        args
    };
    let run = |extra: &[&'static str]| -> Result<Output, std::io::Error> {
        let args = args(extra);
        filingvault(&args.iter().map(String::as_str).collect::<Vec<&str>>())
    };
    let out = run(&["--deadline-after", "7080"])?;
    let report: Value = serde_json::from_slice(&out.stdout)?;
    let at = chrono::DateTime::parse_from_rfc3339(report["at"].as_str().unwrap_or_default())?;
    let deadline =
        chrono::DateTime::parse_from_rfc3339(report["deadline"].as_str().unwrap_or_default())?;
    let both = run(&[
        "--deadline-after",
        "7080",
        "--deadline",
        "2026-12-01T08:10:00Z",
    ])?;
    let zero = run(&["--deadline-after", "0"])?;
    assert_eq!(
        (
            out.status.code(),
            (7_079..=7_080).contains(&(deadline - at).num_seconds()),
            both.status.code(),
            zero.status.code(),
        ),
        (Some(0), true, Some(2), Some(2))
    );
    Ok(())
}

/// Only `--format prometheus` refuses a read with no collect run by `--at`: JSON and human answer
/// no, exit 1, and JSON writes the backfill count as null under `filingvault.ledger/2`, the
/// version that made it nullable (section 8 row R6). Mutation
/// 2026-12-02, `ledger::gauged` called under every format: red here.
#[test]
fn ledger_check_before_the_first_run_answers_no_in_json_and_human() -> TestResult {
    let store = TempDir::new()?;
    support::run(store.path(), &support::Stub::sec(), support::RUN)??;
    let holidays = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/holidays.json");
    let check = |format: &str| {
        filingvault(&[
            "ledger",
            "check",
            "--at",
            "2026-11-12T06:00:00Z",
            "--store",
            text(store.path()),
            "--rules",
            RULES,
            "--holidays",
            holidays,
            "--format",
            format,
        ])
    };
    let json = check("json")?;
    let human = check("human")?;
    let report: Value = serde_json::from_slice(&json.stdout).unwrap_or_default();
    assert_eq!(
        (
            json.status.code(),
            report["schema"].clone(),
            report["backfill_days_not_complete"].clone(),
            human.status.code(),
        ),
        (
            Some(1),
            serde_json::json!("filingvault.ledger/2"),
            Value::Null,
            Some(1)
        )
    );
    Ok(())
}

/// `ledger check --format prometheus` writes the gauges on stdout for exits 0 and 1 (forward days
/// 11-12 to 11-16 unlisted), and an error as the JSON object on stderr with stdout empty: an
/// absent store, and no collect run by `--at`, where the fill has no start (section 8 row R6).
/// Mutation 2026-12-02, `ledger::gauged` not called under `prometheus`: red here.
#[test]
fn ledger_check_writes_prometheus_gauges_for_exits_0_and_1_and_an_object_for_an_error() -> TestResult
{
    let store = TempDir::new()?;
    support::run(store.path(), &support::Stub::sec(), support::RUN)??;
    let holidays = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/holidays.json");
    let check = |store: &Path, at: &str| {
        filingvault(&[
            "ledger",
            "check",
            "--at",
            at,
            "--store",
            text(store),
            "--rules",
            RULES,
            "--holidays",
            holidays,
            "--format",
            "prometheus",
        ])
    };
    let gauges = |out: &Output| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.starts_with("filingvault_"))
            .count()
    };
    let unlisted = check(store.path(), "2026-11-20T12:00:00Z")?;
    let read = check(store.path(), "2026-11-12T12:00:00Z")?;
    let absent = check(&store.path().join("absent"), "2026-11-12T12:00:00Z")?;
    let before = check(store.path(), "2026-11-12T06:00:00Z")?;
    let error = |out: &Output| {
        let object: Value = serde_json::from_slice(&out.stderr).unwrap_or_default();
        (
            out.status.code(),
            out.stdout.is_empty(),
            object["code"].clone(),
            object["message"]
                .as_str()
                .is_some_and(|message| message.contains("the fill has no start")),
        )
    };
    assert_eq!(
        (
            unlisted.status.code(),
            gauges(&unlisted),
            read.status.code(),
            gauges(&read),
            error(&absent),
            error(&before),
        ),
        (
            Some(1),
            1 + filingvault::ledger::GAUGES.len(),
            Some(0),
            1 + filingvault::ledger::GAUGES.len(),
            (Some(4), true, serde_json::json!("input_absent"), false),
            (Some(4), true, serde_json::json!("input_absent"), true),
        )
    );
    Ok(())
}

/// A parser refusal under `--format prometheus` is the error object on stderr, as under `json`.
#[test]
fn a_parser_refusal_under_prometheus_is_an_error_object() -> TestResult {
    let refused = filingvault(&[
        "ledger",
        "check",
        "--at",
        "notadate",
        "--store",
        "s",
        "--rules",
        "r",
        "--format",
        "prometheus",
    ])?;
    let object: Value = serde_json::from_slice(&refused.stderr).unwrap_or_default();
    assert_eq!(
        (
            refused.status.code(),
            refused.stdout.len(),
            object["code"].clone()
        ),
        (Some(2), 0, serde_json::json!("invalid_argument"))
    );
    Ok(())
}

/// cgroup v2's `cpu.stat` of the reader's own cgroup under a private cgroup namespace, written out
/// rather than read from `filingvault::cpu::CPU_STAT`: review 2026-12-02, a typo in that constant
/// survived every test on macOS, where the file is absent either way.
const CGROUP_CPU_STAT: &str = "/sys/fs/cgroup/cpu.stat";

/// `cpu` in a counter's shape: the three counters, or `unread` and no counter; `source` either way.
fn cpu_shape(cpu: &Value) -> Option<bool> {
    let counted = ["usage_usec", "user_usec", "system_usec"].map(|name| cpu[name].is_u64());
    match (cpu["source"].as_str(), cpu["unread"].is_string(), counted) {
        (Some(CGROUP_CPU_STAT), false, [true, true, true]) => Some(true),
        (Some(CGROUP_CPU_STAT), true, [false, false, false]) => Some(false),
        _ => None,
    }
}

/// The collect's and the extract's results carry `cpu`, the run's cgroup counters (section 12.2,
/// "CPU time"): counters on Linux under cgroup v2, `unread` with its reason elsewhere.
/// Mutation 2026-12-02, `with_cpu` returning the value unchanged: red here.
#[test]
fn the_collect_and_the_extract_report_their_cgroups_cpu_time_or_why_not() -> TestResult {
    let (temp, root) = (TempDir::new()?, TempDir::new()?);
    let store = temp.path().join("store");
    let collect = filingvault(&[
        "filings",
        "collect",
        "--store",
        text(&store),
        "--pace-root",
        text(root.path()),
        "--rules",
        RULES,
        "--lag-policy",
        LAG_POLICY,
        "--dry-run",
        "--format",
        "json",
    ])?;
    let extract = filingvault(&[
        "sections",
        "extract",
        "--store",
        text(&store),
        "--format",
        "json",
    ])?;
    let (collected, extracted): (Value, Value) = (
        serde_json::from_slice(&collect.stdout)?,
        serde_json::from_slice(&extract.stdout)?,
    );
    let read_here = Path::new(CGROUP_CPU_STAT).is_file();
    assert_eq!(
        (
            collect.status.code(),
            cpu_shape(&collected["cpu"]),
            extract.status.code(),
            cpu_shape(&extracted["cpu"]),
        ),
        (Some(0), Some(read_here), Some(0), Some(read_here))
    );
    Ok(())
}

/// The extract unit's `--deadline-after 780` is the command's start plus 780 s, printed as
/// `deadline`. Mutations 2026-12-02, each survived every other test of the crate and is red here:
/// the option not mapped to the run's deadline; its seconds read as minutes.
#[test]
fn extract_deadline_after_is_the_commands_start_plus_the_seconds() -> TestResult {
    let temp = TempDir::new()?;
    let store = temp.path().join("store");
    let before = chrono::Utc::now();
    let out = filingvault(&[
        "sections",
        "extract",
        "--store",
        text(&store),
        "--deadline-after",
        "780",
        "--format",
        "json",
    ])?;
    let after = chrono::Utc::now();
    let report: Value = serde_json::from_slice(&out.stdout)?;
    let deadline =
        chrono::DateTime::parse_from_rfc3339(report["deadline"].as_str().unwrap_or_default())?;
    let from_before = (deadline.to_utc() - before).num_seconds();
    let from_after = (deadline.to_utc() - after).num_seconds();
    assert_eq!(
        (
            out.status.code(),
            (779..=781).contains(&from_before),
            (778..=780).contains(&from_after)
        ),
        (Some(0), true, true)
    );
    Ok(())
}

/// Section 8 row FV11 through the binary: `label-states` takes the frozen sample only, and
/// `score-labels` holds an export to section 12.4's sample, extract_version, label_version and
/// models. Mutation 2026-12-03, the command line passing the sample's own hash as the frozen
/// one: red.
#[test]
fn the_binary_holds_label_states_and_score_labels_to_section_12_4() -> TestResult {
    use filingvault::label;
    let temp = TempDir::new()?;
    let sample = temp.path().join("sample.txt");
    std::fs::write(&sample, "0000000001-26-000001\n")?;
    let out = temp.path().join("states");
    let refused = filingvault(&[
        "sections",
        "label-states",
        "--store",
        text(&temp.path().join("no-store")),
        "--sample",
        text(&sample),
        "--out",
        text(&out),
        "--format",
        "json",
    ])?;
    let code = |out: &Output| -> Result<(Option<i32>, Value), serde_json::Error> {
        Ok((
            out.status.code(),
            serde_json::from_slice::<Value>(&out.stderr)?["code"].clone(),
        ))
    };
    assert_eq!(
        code(&refused)?,
        (Some(2), serde_json::json!("invalid_argument"))
    );
    assert!(!out.exists());
    let maps = temp.path().join("maps");
    std::fs::create_dir(&maps)?;
    let score = |registered: &label::Registration| -> Result<Output, Box<dyn std::error::Error>> {
        let index = serde_json::json!({
            "schema": label::STATES_SCHEMA, "documents": [],
            "sample_sha256": registered.sample_sha256,
            "extract_version": registered.extract_version,
        })
        .to_string();
        std::fs::write(maps.join(label::INDEX_FILE), &index)?;
        let export = serde_json::json!({
            "schema": label::EXPORT_SCHEMA, "pairs": [],
            "runs": [{"run_id": "r", "ended": true, "stopped_by": null,
                      "label_version": registered.label_version,
                      "states_index_sha256": canon::FileDigest::of(index.as_bytes()).hex()}],
        });
        let answers = temp.path().join("export.json");
        std::fs::write(&answers, export.to_string())?;
        Ok(filingvault(&[
            "sections",
            "score-labels",
            "--answers",
            text(&answers),
            "--maps",
            text(&maps),
            "--format",
            "json",
        ])?)
    };
    let registered = label::Registration::section_12_4();
    let scored = score(&registered)?;
    assert_eq!(scored.status.code(), Some(0), "{scored:?}");
    let printed: Value = serde_json::from_slice(&scored.stdout)?;
    assert_eq!(printed["label_version"], label::REGISTERED_LABEL_VERSION);
    let other = label::Registration {
        label_version: "v1".to_owned(),
        ..registered
    };
    let refused = score(&other)?;
    assert_eq!(
        code(&refused)?,
        (Some(2), serde_json::json!("input_unparseable"))
    );
    Ok(())
}
