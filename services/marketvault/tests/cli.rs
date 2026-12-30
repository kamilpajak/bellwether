//! The binary: one JSON value on stdout for 0, 1 and 8, one error object on stderr otherwise, a
//! `schema` and a `--help` generated from the parser. The binary the tests spawn sends to the
//! loopback only, so no command below reaches the vendor.

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use marketvault::cli::KEY_FILE_VARIABLE;
use marketvault::error::ErrorCode;
use marketvault::store::{Writer, LOCK, LOG, SCHEMA_VERSION};
use serde_json::{json, Value};
use support::files_under;
use tempfile::TempDir;
use vault_core::lease::Lease;
use vendor_wire::RunId;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const CALENDAR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/sessions.json");
/// A made-up value no other text of this crate holds, so finding it anywhere is a leak.
const KEY: &str = "zz-made-up-key-41c7e8d2";

/// Whether the binary holds the loopback guard's text (row N1), read once.
fn guarded() -> bool {
    static GUARDED: OnceLock<bool> = OnceLock::new();
    *GUARDED.get_or_init(|| {
        std::fs::read(env!("CARGO_BIN_EXE_marketvault"))
            .is_ok_and(|binary| holds(&binary, vendor_wire::LOOPBACK_ONLY_REFUSAL))
    })
}

/// The binary with the key variable removed, or naming `key_file`. A binary without the
/// loopback guard is never started: a test whose lease or flag is mutated away would send.
fn marketvault(args: &[&str], key_file: Option<&Path>) -> Result<Output, std::io::Error> {
    if !guarded() {
        return Err(std::io::Error::other("the binary holds no loopback guard"));
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_marketvault"));
    command.args(args).env_remove(KEY_FILE_VARIABLE);
    if let Some(path) = key_file {
        command.env(KEY_FILE_VARIABLE, path);
    }
    command.output()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap_or_default()
}

fn key_file(dir: &Path, mode: u32) -> Result<PathBuf, std::io::Error> {
    let path = dir.join("key");
    std::fs::write(&path, format!("{KEY}\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    Ok(path)
}

/// A calendar that ends on a day no run reaches: a test that needs a run past the calendar
/// check passes it, so the test does not turn red the day after the committed file's last day.
fn far_calendar(dir: &Path) -> Result<PathBuf, std::io::Error> {
    let path = dir.join("sessions.json");
    std::fs::write(
        &path,
        r#"{"schema": "marketvault.sessions/1", "first": "2025-01-02", "last": "9999-12-31", "holidays": [], "exceptions": []}"#,
    )?;
    Ok(path)
}

fn collect<'a>(store: &'a Path, root: &'a Path, calendar: &'a str) -> [&'a str; 10] {
    [
        "sessions",
        "collect",
        "--store",
        text(store),
        "--pace-root",
        text(root),
        "--calendar",
        calendar,
        "--format",
        "json",
    ]
}

/// (exit, bytes on stdout, the error object's code).
fn refusal(out: &Output) -> Result<(Option<i32>, usize, Value), serde_json::Error> {
    Ok((
        out.status.code(),
        out.stdout.len(),
        serde_json::from_slice::<Value>(&out.stderr)?["code"].clone(),
    ))
}

fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|bytes| bytes == needle.as_bytes())
}

/// Row N1: the binary every test here spawns refuses any host but the loopback. Only the guard
/// holds the text. Mutation 2026-12-28, `loopback-only` dropped from this crate's
/// dev-dependency: red.
#[test]
fn the_binary_the_tests_spawn_sends_to_loopback_only() {
    assert!(guarded());
}

/// Each option states a type and a default and a flag no values; each command states what it
/// does to the world; each code is listed under its own exit and no other, and each error exit
/// ends with what it does to stdout. Mutations 2026-12-28, each red here: `vendor_unreachable`
/// left out of `ErrorCode::ALL`; no code retryable; `--pace-root` optional; a flag given the
/// parser's `true` and `false` as values; `--format`'s default not the command's; a path typed
/// `string`; `sessions collect` stated to send nothing; a code left out of the command's
/// list; `lease_held` given exit 4 in the error table; an exit line listing the codes of
/// every exit above it too; the retryable clause on the exits that are not; the stdout clause
/// on the exits that leave it empty; `sessions collect` stated to read no variable. Since
/// 2026-12-30: architecture.md section 13.8, "Step 3b-1 as built".
#[test]
fn the_schema_names_every_command_option_exit_and_error_code() -> TestResult {
    let out = marketvault(&["schema"], None)?;
    let schema: Value = serde_json::from_slice(&out.stdout)?;
    let commands = schema["commands"].as_array().cloned().unwrap_or_default();
    let paths: Vec<Value> = commands
        .iter()
        .map(|command| command["path"].clone())
        .collect();
    let collect = commands.first().cloned().unwrap_or_default();
    let options: Vec<Value> = collect["options"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|option| {
            json!([
                option["name"],
                option["required"],
                option["type"],
                option["default"],
                option["values"]
            ])
        })
        .collect();
    let effects: Vec<Value> = commands
        .iter()
        .map(|command| {
            json!([
                command["writes_store"],
                command["sends_requests"],
                command["env"]
            ])
        })
        .collect();
    let format_of_schema = commands.last().map(|command| command["options"][1].clone());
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
        ("calendar_uncovered", 2, false),
        ("credential_key_missing", 2, false),
        ("credential_key_exposed", 2, false),
        ("io_failed", 2, false),
        ("pace_root_split", 2, false),
        ("robots_refused", 2, false),
        ("lease_held", 7, true),
        ("robots_stopped", 7, true),
        ("gate_refused", 7, true),
        ("vendor_unreachable", 7, true),
        ("partial_collect", 8, false),
        ("vendor_refused_all", 8, false),
    ]
    .map(|(code, exit, retryable)| (code.to_owned(), exit, retryable))
    .to_vec();
    let exit_lines: Vec<(String, String)> = collect["exits"]
        .as_object()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|(exit, line)| (exit.clone(), line.as_str().unwrap_or_default().to_owned()))
        .collect();
    let under_its_exit_alone = codes.iter().all(|(code, exit, _)| {
        exit_lines
            .iter()
            .filter(|(_, line)| line.contains(code.as_str()))
            .map(|(named, _)| named.clone())
            .eq([exit.to_string()])
    });
    let streams: Vec<(String, String)> = exit_lines
        .iter()
        .skip(1)
        .map(|(exit, line)| {
            let clause = line.rsplit(": ").next().unwrap_or_default();
            (exit.clone(), clause.to_owned())
        })
        .collect();
    assert_eq!(
        (
            out.status.code(),
            paths,
            options,
            effects,
            format_of_schema.map(|format| json!([format["name"], format["default"]])),
            under_its_exit_alone,
            streams,
            collect["output"].clone(),
            exit_lines
                .iter()
                .map(|(exit, _)| exit.clone())
                .collect::<Vec<String>>(),
            schema["env"].clone(),
            codes.len(),
            codes,
        ),
        (
            Some(0),
            vec![
                json!(["sessions", "collect"]),
                json!(["ledger", "check"]),
                json!(["snapshot"]),
                json!(["blobs", "verify"]),
                json!(["blobs", "pack"]),
                json!(["schema"])
            ],
            vec![
                json!(["store", true, "path", null, null]),
                json!(["pace-root", true, "path", null, null]),
                json!(["calendar", true, "path", null, null]),
                json!(["deadline", false, "string", null, null]),
                json!(["deadline-after", false, "integer", null, null]),
                json!(["dry-run", false, "flag", false, null]),
                json!(["limit", false, "integer", 50, null]),
                json!(["non-interactive", false, "flag", false, null]),
                json!(["format", false, "enum", "human", ["human", "json"]]),
                json!(["json", false, "flag", false, null]),
            ],
            vec![
                json!([true, true, ["MASSIVE_API_KEY_FILE"]]),
                json!([false, false, []]),
                json!([false, false, []]),
                json!([false, false, []]),
                json!([false, false, []]),
                json!([false, false, []])
            ],
            Some(json!(["format", "json"])),
            true,
            [
                ("2", "stdout empty"),
                ("4", "stdout empty"),
                ("7", "retryable, stdout empty"),
                ("8", "the result on stdout, exit.error_code naming which"),
            ]
            .map(|(exit, clause)| (exit.to_owned(), clause.to_owned()))
            .to_vec(),
            json!("marketvault.collect/1"),
            ["0", "2", "4", "7", "8"].map(str::to_owned).to_vec(),
            json!([{"name": "MASSIVE_API_KEY_FILE", "doc": "a file holding the vendor's key, readable by its owner alone"}]),
            ErrorCode::ALL.len(),
            expected,
        )
    );
    Ok(())
}

/// `ledger check` in the manifest and in its help: a reader that takes an instant, whose exit 1
/// is an answer on stdout. Mutations 2026-12-28, each red here: `--at` optional; the command
/// stated to write the store; the exit-1 line left out; exit 1 left out of `STDOUT_EXITS`; the
/// command's format without `--format` json; `calendar_uncovered`, `io_failed` or
/// `input_schema_mismatch` left out of its codes; `credential_key_missing` added to them; an
/// example naming an option the parser has not; the key file's variable listed for the command,
/// or for every path asked.
#[test]
fn the_schema_states_ledger_check_as_a_reader_whose_exit_1_is_an_answer() -> TestResult {
    let out = marketvault(&["schema", "ledger", "check"], None)?;
    let one: Value = serde_json::from_slice(&out.stdout)?;
    let check = one["commands"][0].clone();
    let options: Vec<Value> = check["options"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|option| {
            json!([
                option["name"],
                option["required"],
                option["type"],
                option["default"],
                option["values"]
            ])
        })
        .collect();
    let exits: Vec<(String, String)> = check["exits"]
        .as_object()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|(exit, line)| (exit.clone(), line.as_str().unwrap_or_default().to_owned()))
        .collect();
    let example: Vec<String> = serde_json::from_value(check["example"].clone())?;
    let help = marketvault(&["ledger", "check", "--help"], None)?;
    assert_eq!(
        (
            options,
            json!([check["output"], check["gauges"]]),
            json!([check["writes_store"], check["sends_requests"]]),
            exits,
            one["env"].clone(),
            marketvault::cli::parse(&example).is_ok(),
            String::from_utf8_lossy(&help.stdout).contains(
                "stdout: for exit 0 or 1, one marketvault.ledger/1 object under --format json or \
                 its fields, one a line, under --format human, or the gauges of \
                 marketvault.prom/1 under --format prometheus; nothing otherwise.\n  stderr: for \
                 every other exit, one marketvault.error/1 object under --format json or \
                 prometheus or `error: "
            )
        ),
        (
            vec![
                json!(["at", true, "string", null, null]),
                json!(["store", true, "path", null, null]),
                json!(["calendar", true, "path", null, null]),
                json!([
                    "format",
                    false,
                    "enum",
                    "human",
                    ["human", "json", "prometheus"]
                ]),
                json!(["json", false, "flag", false, null]),
            ],
            json!(["marketvault.ledger/1", "marketvault.prom/1"]),
            json!([false, false]),
            [
                ("0", "no session that may be asked at --at is missing"),
                (
                    "1",
                    "a session that may be asked at --at is missing, and the report names each: \
                     the result on stdout"
                ),
                (
                    "2",
                    "invalid_argument, input_unparseable (the calendar; a stored session that is \
                     no day), input_schema_mismatch (another user_version), calendar_uncovered \
                     (the calendar ends before the day before --at or starts after the \
                     backfill's start), io_failed: stdout empty"
                ),
                (
                    "4",
                    "input_absent (the store or the calendar file): stdout empty"
                ),
                (
                    "7",
                    "lease_held (another connection kept the log locked past SQLite's busy \
                     wait): retryable, stdout empty"
                ),
            ]
            .map(|(exit, line)| (exit.to_owned(), line.to_owned()))
            .to_vec(),
            json!([]),
            true,
            true
        )
    );
    Ok(())
}

/// One backup command as the manifest states it: each option's name, requiredness, type and
/// default; its output; whether it writes the store or sends; its exit lines; and whether its
/// example parses and its help states the exits that write the result.
fn stated(path: &[&str], on_stdout: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let out = marketvault(&[&["schema"], path].concat(), None)?;
    let one: Value = serde_json::from_slice(&out.stdout)?;
    let command = one["commands"][0].clone();
    let options: Vec<Value> = command["options"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|option| {
            json!([
                option["name"],
                option["required"],
                option["type"],
                option["default"]
            ])
        })
        .collect();
    let example: Vec<String> = serde_json::from_value(command["example"].clone())?;
    let help = marketvault(&[path, &["--help"]].concat(), None)?;
    let shown = String::from_utf8_lossy(&help.stdout).into_owned();
    Ok(json!({
        "options": options,
        "output": command["output"],
        "effects": [command["writes_store"], command["sends_requests"], one["env"]],
        "exits": command["exits"],
        "example_parses": marketvault::cli::parse(&example).is_ok(),
        "help_states_stdout": shown.contains(&format!(
            "stdout: for exit {on_stdout}, one {} object",
            command["output"].as_str().unwrap_or_default()
        )),
    }))
}

/// The backup's commands in the manifest and in their help: readers of the store that send
/// nothing and read no variable. Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn the_schema_states_the_backup_commands_as_readers_that_send_nothing() -> TestResult {
    assert_eq!(
        stated(&["snapshot"], "0")?,
        json!({
            "options": [
                ["store", true, "path", null],
                ["out", true, "path", null],
                ["dry-run", false, "flag", false],
                ["non-interactive", false, "flag", false],
                ["format", false, "enum", "human"],
                ["json", false, "flag", false],
            ],
            "output": "marketvault.snapshot/1",
            "effects": [false, false, []],
            "exits": {
                "0": "the copy is written, or a dry run found every input",
                "2": "invalid_argument (--out exists), input_unparseable (the copy fails \
                      quick_check), io_failed: stdout empty",
                "4": "input_absent (no market.sqlite3, or no directory for --out): stdout empty",
                "7": "lease_held (a writer holds the lease, or a connection outside it kept the \
                      log locked past the busy wait): retryable, stdout empty",
            },
            "example_parses": true,
            "help_states_stdout": true,
        })
    );
    assert_eq!(
        stated(&["blobs", "verify"], "0 or 1")?,
        json!({
            "options": [
                ["store", true, "path", null],
                ["limit", false, "integer", 50],
                ["format", false, "enum", "human"],
                ["json", false, "flag", false],
            ],
            "output": "marketvault.blobs.verify/1",
            "effects": [false, false, []],
            "exits": {
                "0": "every blob read back to its digest, the tree was walked whole, and every \
                      row of blobs names a blob of its length; staging leftovers and digests \
                      held as both files are counted and do not change the exit",
                "1": "a blob failed, a file in the tree names no digest, a directory could not \
                      be listed, or a row names a blob absent or of another length: the result \
                      on stdout",
                "2": "invalid_argument, input_schema_mismatch (another user_version), io_failed: \
                      stdout empty",
                "4": "input_absent (no market.sqlite3): stdout empty",
                "7": "lease_held (another connection kept the log locked past SQLite's busy \
                      wait): retryable, stdout empty",
            },
            "example_parses": true,
            "help_states_stdout": true,
        })
    );
    assert_eq!(
        stated(&["blobs", "pack"], "0 or 1 or 8")?,
        json!({
            "options": [
                ["store", true, "path", null],
                ["log", true, "path", null],
                ["have", true, "path", null],
                ["manifests", true, "path", null],
                ["out", false, "path", null],
                ["dry-run", false, "flag", false],
                ["non-interactive", false, "flag", false],
                ["format", false, "enum", "human"],
                ["json", false, "flag", false],
            ],
            "output": "marketvault.blobs.pack/1",
            "effects": [false, false, []],
            "exits": {
                "0": "every blob the log names is in a pack that counts, and the folder is whole",
                "1": "a dry run with blobs left to pack: the result on stdout",
                "2": "invalid_argument (--out or its manifest exists), input_unparseable (a pack \
                      listing line), input_schema_mismatch (the log's user_version), io_failed: \
                      stdout empty",
                "4": "input_absent (the log, the pack listing or the manifest directory): \
                      stdout empty",
                "7": "lease_held (another connection kept --log locked past SQLite's busy \
                      wait): retryable, stdout empty",
                "8": "a pack is lost or unrecorded, or a blob the log names is absent or does \
                      not read back; every other blob left is packed, and the next night tries \
                      again: the result on stdout",
            },
            "example_parses": true,
            "help_states_stdout": true,
        })
    );
    Ok(())
}

/// `schema <path>` prints that command alone, with the variable it reads, in either spelling of
/// JSON; a path no command has is refused. Mutations 2026-12-28, each red here: the path
/// ignored; the manifest's `env` emptied whenever a path is asked.
#[test]
fn the_schema_of_one_command_is_that_command_alone_and_an_unknown_path_is_refused() -> TestResult {
    let one = marketvault(&["schema", "sessions", "collect", "--json"], None)?;
    let schema: Value = serde_json::from_slice(&one.stdout)?;
    let paths: Vec<Value> = schema["commands"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|command| command["path"].clone())
        .collect();
    let unknown = marketvault(&["schema", "sessions", "show", "--format", "json"], None)?;
    assert_eq!(
        (paths, schema["env"][0]["name"].clone(), refusal(&unknown)?),
        (
            vec![json!(["sessions", "collect"])],
            json!(KEY_FILE_VARIABLE),
            (Some(2), 0, json!("invalid_argument"))
        )
    );
    Ok(())
}

/// Section 5.1's iff rule; a retryable error suggests its argv unless that holds `--deadline`.
/// Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3a-3 as built".
#[test]
fn an_error_writes_one_object_to_stderr_and_nothing_to_stdout() -> TestResult {
    let (store, root) = (TempDir::new()?, TempDir::new()?);
    let key = key_file(root.path(), 0o600)?;
    let absent = store.path().join("no-calendar.json");
    let missing = marketvault(
        &collect(store.path(), root.path(), text(&absent)),
        Some(&key),
    )?;
    let calendar = far_calendar(root.path())?;
    let held = Lease::take(&store.path().join(LOCK))?;
    let leased = marketvault(
        &collect(store.path(), root.path(), text(&calendar)),
        Some(&key),
    )?;
    let argv = collect(store.path(), root.path(), text(&calendar));
    let dated = marketvault(
        &[&argv[..], &["--deadline", "2030-01-01T00:00:00Z"]].concat(),
        Some(&key),
    )?;
    drop(held);
    let human = marketvault(
        &collect(store.path(), root.path(), text(&absent))[..8],
        Some(&key),
    )?;
    let suggested = |out: &Output| -> Result<Option<usize>, serde_json::Error> {
        let object: Value = serde_json::from_slice(&out.stderr)?;
        Ok(object["suggestions"].as_array().map(Vec::len))
    };
    assert_eq!(
        (
            refusal(&missing)?,
            refusal(&leased)?,
            (refusal(&dated)?, suggested(&leased)?, suggested(&dated)?),
            human.stdout.len(),
            String::from_utf8_lossy(&human.stderr)
                .starts_with("error: input_absent (retryable false): ")
        ),
        (
            (Some(4), 0, json!("input_absent")),
            (Some(7), 0, json!("lease_held")),
            ((Some(7), 0, json!("lease_held")), Some(1), Some(0)),
            0,
            true
        )
    );
    Ok(())
}

/// Another `user_version` is refused with the log's path and both numbers in the message and in
/// `details`, by the writer and by a reader.
/// Mutations: architecture.md section 13.8, "Step 3b-1 as built".
#[test]
fn a_store_of_another_version_is_named_in_details() -> TestResult {
    let (store, root) = (TempDir::new()?, TempDir::new()?);
    let key = key_file(root.path(), 0o600)?;
    let calendar = far_calendar(root.path())?;
    let log = store.path().join(LOG);
    let older = SCHEMA_VERSION - 1;
    rusqlite::Connection::open(&log)?.execute_batch(&format!("PRAGMA user_version = {older}"))?;
    let reader = ["blobs", "verify", "--store", text(store.path()), "--json"];
    let argv = collect(store.path(), root.path(), text(&calendar));
    for out in [marketvault(&argv, Some(&key))?, marketvault(&reader, None)?] {
        let object: Value = serde_json::from_slice(&out.stderr)?;
        assert_eq!(
            (
                refusal(&out)?,
                object["message"].clone(),
                object["details"].clone()
            ),
            (
                (Some(2), 0, json!("input_schema_mismatch")),
                json!(format!(
                    "{} is at user_version {older}; this build reads {SCHEMA_VERSION}",
                    text(&log)
                )),
                json!({"path": text(&log), "found": older, "expected": SCHEMA_VERSION})
            )
        );
    }
    Ok(())
}

/// Help is a result at every level, under the fixed headings, and a leaf's exits are the
/// schema's; a leaf names the variable it reads and the argument it takes. Mutations
/// 2026-12-28, each red here: a parser refusal written to stdout; the leaf template without
/// `EXIT CODES`; `parse` reading the derived parser, not `command()`; the leaf's variables left
/// out of its help; the leaf's arguments left out of its help; the parser's `help` subcommand
/// left on.
#[test]
fn a_parser_refusal_is_an_invalid_argument_object_and_help_is_a_result() -> TestResult {
    let refused = marketvault(&["sessions", "collect", "--format", "json"], None)?;
    let unknown = marketvault(&["sessions", "collect", "--bogus", "5", "--json"], None)?;
    let help_word = marketvault(&["ledger", "help"], None)?;
    let mut headed = Vec::new();
    for level in [
        &["--help"][..],
        &["sessions", "--help"],
        &["sessions", "collect", "--help"],
        &["ledger", "--help"],
        &["ledger", "check", "--help"],
        &["snapshot", "--help"],
        &["blobs", "--help"],
        &["blobs", "verify", "--help"],
        &["blobs", "pack", "--help"],
        &["schema", "--help"],
    ] {
        let help = marketvault(level, None)?;
        let shown = String::from_utf8_lossy(&help.stdout).into_owned();
        let headings = ["USAGE:", "OPTIONS:", "OUTPUT:", "EXIT CODES:", "EXAMPLES:"]
            .map(|heading| shown.lines().any(|line| line == heading));
        headed.push((help.status.code(), help.stderr.len(), headings));
    }
    let schema: Value = serde_json::from_slice(&marketvault(&["schema"], None)?.stdout)?;
    let leaf = marketvault(&["sessions", "collect", "--help"], None)?;
    let shown = String::from_utf8_lossy(&leaf.stdout).into_owned();
    let of_schema = marketvault(&["schema", "--help"], None)?;
    let names = (
        shown.contains(&format!(
            "ENVIRONMENT:\n  {KEY_FILE_VARIABLE}  a file holding"
        )),
        String::from_utf8_lossy(&of_schema.stdout).contains("ARGUMENTS:\n  [COMMAND]..."),
    );
    let exits_shown = schema["commands"][0]["exits"]
        .as_object()
        .is_some_and(|exits| {
            exits.iter().all(|(code, means)| {
                shown.contains(&format!("  {code}  {}", means.as_str().unwrap_or_default()))
            })
        });
    assert_eq!(
        (
            refusal(&refused)?,
            refusal(&unknown)?,
            (help_word.status.code(), help_word.stdout.len()),
            String::from_utf8_lossy(&help_word.stderr).starts_with("error: invalid_argument "),
            headed,
            exits_shown,
            names
        ),
        (
            (Some(2), 0, json!("invalid_argument")),
            (Some(2), 0, json!("invalid_argument")),
            (Some(2), 0),
            true,
            vec![(Some(0), 0, [true; 5]); 10],
            true,
            (true, true)
        )
    );
    Ok(())
}

/// A parser refusal carries the parser's whole text and suggests the command's help, in the
/// format argv asks for, else the command's own, else human. Mutations 2026-12-28, each red
/// here: the text cut at its first line; a refusal of `schema` written as text; a refusal
/// without a format written as the parser's bare text; the suggestion left out.
#[test]
fn a_parser_refusal_keeps_the_parsers_whole_text_in_the_format_the_command_would_answer_in(
) -> TestResult {
    let binary = env!("CARGO_BIN_EXE_marketvault");
    let object =
        |args: &[&str]| -> Result<(Option<i32>, usize, Value), Box<dyn std::error::Error>> {
            let out = marketvault(args, None)?;
            Ok((
                out.status.code(),
                out.stdout.len(),
                serde_json::from_slice(&out.stderr)?,
            ))
        };
    let line = |args: &[&str]| -> Result<(Option<i32>, usize, String), std::io::Error> {
        let out = marketvault(args, None)?;
        Ok((
            out.status.code(),
            out.stdout.len(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    };
    let (asked, of_schema) = (
        object(&["sessions", "collect", "--format", "json"])?,
        object(&["schema", "--bogus"])?,
    );
    let (human, bare, schema_human) = (
        line(&["sessions", "collect"])?,
        line(&[])?,
        line(&["schema", "--bogus", "--format=human"])?,
    );
    let head = "error: invalid_argument (retryable false): ";
    assert_eq!(
        (
            (asked.0, asked.1, of_schema.0, of_schema.1),
            asked.2["message"]
                .as_str()
                .is_some_and(|text| text.contains("--store <STORE>")
                    && text.contains("--calendar <CALENDAR>")),
            asked.2["suggestions"].clone(),
            of_schema.2["message"]
                .as_str()
                .is_some_and(|text| text.contains("--bogus")),
            of_schema.2["suggestions"].clone(),
            (human.0, human.1, bare.0, bare.1, schema_human.0),
            human
                .2
                .starts_with(&format!("{head}the following required arguments"))
                && human.2.contains("--pace-root <PACE_ROOT>"),
            bare.2.starts_with(&format!("{head}a command is required"))
                && bare.2.contains("USAGE:"),
            schema_human
                .2
                .starts_with(&format!("{head}unexpected argument")),
        ),
        (
            (Some(2), 0, Some(2), 0),
            true,
            json!([[binary, "sessions", "collect", "--help"]]),
            true,
            json!([[binary, "schema", "--help"]]),
            (Some(2), 0, Some(2), 0, Some(2)),
            true,
            true,
            true,
        )
    );
    Ok(())
}

/// Exit 1 is an answer: the report on stdout, stderr empty, as for exit 0, in either format;
/// the human form, the command's own, names each member of the report; an `--at` that is no
/// instant is refused. Mutations 2026-12-28, each red here: the report's exit dropped at the
/// dispatch; the format asked for not read; without a format flag the format of `schema`;
/// `missing`, `runs`, `last_run` and `blobs` left out of the human form; an `--at` that is no
/// instant read as the epoch.
#[test]
fn ledger_check_answers_no_on_stdout_with_exit_1_and_yes_with_exit_0() -> TestResult {
    let temp = TempDir::new()?;
    drop(Writer::open(temp.path(), &RunId::new("sessions-made"))?);
    let check = |at: &str, format: &str| {
        let args = [
            "ledger",
            "check",
            "--at",
            at,
            "--store",
            text(temp.path()),
            "--calendar",
            CALENDAR,
            format,
        ];
        marketvault(&args[..args.len() - usize::from(format.is_empty())], None)
    };
    let (no, yes) = (
        check("2025-01-24T10:10:00Z", "--json")?,
        check("2025-01-21T10:10:00Z", "--json")?,
    );
    let human = check("2025-01-24T10:10:00Z", "--format=human")?;
    let plain = check("2025-01-24T10:10:00Z", "")?;
    let missing = |out: &Output| -> Result<Value, serde_json::Error> {
        Ok(serde_json::from_slice::<Value>(&out.stdout)?["sessions"]["missing"].clone())
    };
    let members: Vec<String> = serde_json::from_slice::<Value>(&no.stdout)?
        .as_object()
        .map(|report| report.keys().cloned().collect())
        .unwrap_or_default();
    let shown = String::from_utf8_lossy(&human.stdout).into_owned();
    let named: Vec<&str> = shown
        .lines()
        .filter_map(|line| line.split(' ').next())
        .collect();
    let sessions: Value = shown
        .lines()
        .find_map(|line| line.strip_prefix("sessions "))
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    assert_eq!(
        (
            (no.status.code(), no.stderr.len(), missing(&no)?),
            (yes.status.code(), yes.stderr.len(), missing(&yes)?),
            human.status.code(),
            json!([sessions["missing"], sessions["outside_history"]]),
            named == members,
            plain.stdout == human.stdout,
            refusal(&check("not-an-instant", "--json")?)?
        ),
        (
            (Some(1), 0, json!(3)),
            (Some(0), 0, json!(0)),
            Some(1),
            json!([3, 0]),
            true,
            true,
            (Some(2), 0, json!("invalid_argument"))
        )
    );
    Ok(())
}

/// `--format prometheus`: the read's instant and the three gauges on stdout for exits 0 and 1, and
/// every refusal as the JSON object on stderr with stdout empty, the parser's own among them. A
/// report without a gauge's member writes no gauge, never a 0 (section 8 row R6). Every
/// `marketvault_` name an alert rule reads is one of the gauges, or one the backup script writes.
/// Mutations: architecture.md section 13.8, "Step 3b-4 as built".
#[test]
fn ledger_check_writes_its_gauges_for_exits_0_and_1() -> TestResult {
    let temp = TempDir::new()?;
    support::run(
        temp.path(),
        &support::Stub::serving(&support::PLANNED)
            .replacing(&support::session_url("2025-01-16"), support::under_floor()),
        support::RUN,
    )??;
    support::run(temp.path(), &support::Stub::serving(&[]), support::NEXT_RUN)?
        .err()
        .ok_or("a run every answer failed ended well")?;
    let check = |store: &Path, at: &str| {
        marketvault(
            &[
                "ledger",
                "check",
                "--at",
                at,
                "--store",
                text(store),
                "--calendar",
                CALENDAR,
                "--format",
                "prometheus",
            ],
            None,
        )
    };
    let stored = support::rows(temp.path(), "SELECT sum(stored_bytes) FROM blobs")?.concat();
    let gauges = |at: &str,
                  missing: u32,
                  earlier: u32,
                  stored: &str|
     -> Result<String, chrono::ParseError> {
        Ok(format!(
            "# TYPE marketvault_ledger_at_timestamp_seconds gauge\n\
             marketvault_ledger_at_timestamp_seconds{{schema=\"marketvault.prom/1\"}} {}\n\
             # TYPE marketvault_sessions_missing gauge\n\
             marketvault_sessions_missing {missing}\n\
             # TYPE marketvault_sessions_missing_from_an_earlier_run gauge\n\
             marketvault_sessions_missing_from_an_earlier_run {earlier}\n\
             # TYPE marketvault_blob_stored_bytes gauge\n\
             marketvault_blob_stored_bytes {stored}\n",
            at.parse::<DateTime<Utc>>()?.timestamp()
        ))
    };
    let (no_at, yes_at) = ("2025-01-25T12:00:00.5Z", "2025-01-21T10:10:00Z");
    let (no, yes) = (check(temp.path(), no_at)?, check(temp.path(), yes_at)?);
    let both = marketvault(
        &[
            "ledger",
            "check",
            "--at",
            no_at,
            "--store",
            text(temp.path()),
            "--calendar",
            CALENDAR,
            "--format",
            "prometheus",
            "--json",
        ],
        None,
    )?;
    let mut report = support::checked(temp.path(), no_at)??.value;
    if let Some(sessions) = report["sessions"].as_object_mut() {
        sessions.remove("missing");
    }
    let mut partial = Vec::new();
    let lacking = marketvault::ledger::prometheus(&report, &mut partial).is_err();
    let deploy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    let rules = std::fs::read_to_string(deploy.join("prometheus/newsvault.rules.yml"))?;
    let backup = std::fs::read_to_string(deploy.join("systemd/newsvault-backup"))?;
    let written = gauges(no_at, 2, 1, &stored)?;
    let unwritten: Vec<&str> = rules
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| word.starts_with("marketvault_"))
        .filter(|word| !written.contains(&format!("# TYPE {word} gauge\n")))
        .filter(|word| !backup.contains(&format!("={word}\n")))
        .collect();
    assert_eq!(
        (
            (
                no.status.code(),
                String::from_utf8(no.stdout)?,
                no.stderr.len()
            ),
            (yes.status.code(), String::from_utf8(yes.stdout)?),
            refusal(&check(&temp.path().join("absent"), no_at)?)?,
            refusal(&check(temp.path(), "not-an-instant")?)?,
            refusal(&both)?,
            (lacking, partial.len()),
            unwritten,
        ),
        (
            (Some(1), written, 0),
            (Some(0), gauges(yes_at, 0, 0, "0")?),
            (Some(4), 0, json!("input_absent")),
            (Some(2), 0, json!("invalid_argument")),
            (Some(2), 0, json!("invalid_argument")),
            (true, 0),
            Vec::new(),
        )
    );
    Ok(())
}

/// The key is read before the calendar, the store and the network, from a file alone. Each
/// refusal names the variable. Mutation 2026-12-28, the store made before the key is read:
/// red here.
#[test]
fn a_missing_or_exposed_key_is_refused_before_the_store_and_names_only_the_variable() -> TestResult
{
    let (temp, root) = (TempDir::new()?, TempDir::new()?);
    let store = temp.path().join("store");
    let argv = collect(&store, root.path(), CALENDAR);
    let unset = marketvault(&argv, None)?;
    let exposed = marketvault(&argv, Some(&key_file(root.path(), 0o644)?))?;
    let absent = marketvault(&argv, Some(&root.path().join("no-key")))?;
    let named = |out: &Output| {
        serde_json::from_slice::<Value>(&out.stderr)
            .ok()
            .and_then(|object| object["message"].as_str().map(str::to_owned))
            .is_some_and(|message| message.starts_with(KEY_FILE_VARIABLE))
    };
    assert_eq!(
        (
            refusal(&unset)?,
            refusal(&exposed)?,
            refusal(&absent)?,
            [&unset, &exposed, &absent].map(named),
            holds(&exposed.stderr, KEY) || holds(&unset.stderr, KEY),
            store.exists()
        ),
        (
            (Some(2), 0, json!("credential_key_missing")),
            (Some(2), 0, json!("credential_key_exposed")),
            (Some(4), 0, json!("input_absent")),
            [true; 3],
            false,
            false
        )
    );
    Ok(())
}

/// `--dry-run` from the binary: the key is read, the pace root resolved and left empty, the plan
/// is the result, no store is made, nothing is sent; the deadline options exclude each other.
/// Mutations: architecture.md section 13.8, "Step 3a-3 as built".
#[test]
fn a_dry_run_reads_the_key_plans_and_sends_nothing() -> TestResult {
    let (temp, root, keys) = (TempDir::new()?, TempDir::new()?, TempDir::new()?);
    let store = temp.path().join("store");
    let calendar = far_calendar(keys.path())?;
    let argv = collect(&store, root.path(), text(&calendar));
    let with = |more: &[&str], key: Option<&Path>| marketvault(&[&argv[..], more].concat(), key);
    let key = key_file(keys.path(), 0o600)?;
    let keyless = with(&["--dry-run"], None)?;
    let dry = with(
        &[
            "--dry-run",
            "--limit",
            "3",
            "--deadline",
            "2030-01-01T00:00:00Z",
        ],
        Some(&key),
    )?;
    let report: Value = serde_json::from_slice(&dry.stdout)?;
    let counted = with(&["--dry-run", "--deadline-after", "1"], Some(&key))?;
    let counted: Value = serde_json::from_slice(&counted.stdout)?;
    let instant = |member: &Value| member.as_str().unwrap_or_default().parse::<DateTime<Utc>>();
    let after = (instant(&counted["deadline"])? - instant(&counted["at"])?).num_seconds();
    let both = with(
        &[
            "--deadline",
            "2030-01-01T00:00:00Z",
            "--deadline-after",
            "60",
        ],
        Some(&key),
    )?;
    let none = with(&["--deadline-after", "0"], Some(&key))?;
    let no_root = keys.path().join("no-root");
    let nowhere = collect(&store, &no_root, text(&calendar));
    let rootless = marketvault(&[&nowhere[..], &["--dry-run"]].concat(), Some(&key))?;
    assert_eq!(
        (
            refusal(&keyless)?,
            (dry.status.code(), dry.stderr.len()),
            json!([report["dry_run"], report["run_id"], report["deadline"]]),
            after,
            report["plan"].as_array().map(Vec::len),
            report["sessions"]["planned"]
                .as_u64()
                .is_some_and(|planned| planned > 3),
            store.exists(),
            files_under(root.path())?.len(),
            refusal(&both)?,
            serde_json::from_slice::<Value>(&both.stderr)?["suggestions"][0][3].clone(),
            refusal(&none)?,
            refusal(&rootless)?
        ),
        (
            (Some(2), 0, json!("credential_key_missing")),
            (Some(0), 0),
            json!([true, null, "2030-01-01T00:00:00.000000Z"]),
            1,
            Some(3),
            true,
            false,
            0,
            (Some(2), 0, json!("invalid_argument")),
            json!("--help"),
            (Some(2), 0, json!("invalid_argument")),
            (Some(4), 0, json!("input_absent"))
        )
    );
    Ok(())
}

/// The loopback guard refuses the vendor's host, so a run of the binary with a key ends
/// `robots_stopped` with its rows written, under the `--deadline-after` and `--limit` given.
/// Mutations: architecture.md section 13.8, "Step 3a-2 as built" and "Step 3a-3 as built".
#[test]
fn no_row_of_the_store_and_no_stream_holds_the_key() -> TestResult {
    let (store, root, keys) = (TempDir::new()?, TempDir::new()?, TempDir::new()?);
    let key = key_file(keys.path(), 0o600)?;
    let calendar = far_calendar(keys.path())?;
    let argv = collect(store.path(), root.path(), text(&calendar));
    let bounded = [&argv[..], &["--deadline-after", "60", "--limit", "1"]].concat();
    let out = marketvault(&bounded, Some(&key))?;
    let object: Value = serde_json::from_slice(&out.stderr)?;
    let report = &object["details"]["report"];
    let mut written = files_under(store.path())?;
    written.extend(files_under(root.path())?);
    let leaks = [&out.stdout, &out.stderr]
        .into_iter()
        .chain(&written)
        .filter(|bytes| holds(bytes, KEY) || holds(bytes, "Bearer"))
        .count();
    assert_eq!(
        (
            out.status.code(),
            out.stdout.len(),
            object["code"].clone(),
            object["details"]["reason"].clone(),
            report["robots"]["outcome"].clone(),
            report["deadline"].is_string(),
            report["plan"].as_array().map(Vec::len),
            written.len() >= 2,
            leaks
        ),
        (
            Some(7),
            0,
            json!("robots_stopped"),
            json!("not_answered"),
            json!("failed"),
            true,
            Some(1),
            true,
            0
        )
    );
    Ok(())
}
