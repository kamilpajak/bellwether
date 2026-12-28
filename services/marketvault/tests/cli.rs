//! The binary: one JSON value on stdout for 0 and 8, one error object on stderr otherwise, a
//! `schema` and a `--help` generated from the parser. The binary the tests spawn sends to the
//! loopback only, so no command below reaches the vendor.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

use marketvault::cli::KEY_FILE_VARIABLE;
use marketvault::error::ErrorCode;
use marketvault::store::LOCK;
use serde_json::{json, Value};
use tempfile::TempDir;
use vault_core::lease::Lease;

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

/// Every file under `dir`, read whole.
fn files_under(dir: &Path) -> Result<Vec<Vec<u8>>, std::io::Error> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files_under(&path)?);
        } else {
            found.push(std::fs::read(&path)?);
        }
    }
    Ok(found)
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

/// Mutations 2026-12-28, each red here: `vendor_unreachable` left out of `ErrorCode::ALL`; no
/// code retryable; `--pace-root` optional.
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
    let options: Vec<(Value, Value)> = collect["options"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|option| (option["name"].clone(), option["required"].clone()))
        .collect();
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
        ("lease_held", 7, true),
        ("robots_stopped", 7, true),
        ("gate_refused", 7, true),
        ("vendor_unreachable", 7, true),
        ("partial_collect", 8, false),
        ("vendor_refused_all", 8, false),
    ]
    .map(|(code, exit, retryable)| (code.to_owned(), exit, retryable))
    .to_vec();
    assert_eq!(
        (
            out.status.code(),
            paths,
            options,
            collect["output"].clone(),
            collect["exits"]
                .as_object()
                .map(|exits| exits.keys().cloned().collect::<Vec<String>>()),
            schema["env"].clone(),
            codes.len(),
            codes,
        ),
        (
            Some(0),
            vec![json!(["sessions", "collect"]), json!(["schema"])],
            vec![
                (json!("store"), json!(true)),
                (json!("pace-root"), json!(true)),
                (json!("calendar"), json!(true)),
                (json!("non-interactive"), json!(false)),
                (json!("format"), json!(false)),
                (json!("json"), json!(false)),
            ],
            json!("marketvault.collect/1"),
            Some(["0", "2", "4", "7", "8"].map(str::to_owned).to_vec()),
            json!([{"name": "MASSIVE_API_KEY_FILE", "doc": "a file holding the vendor's key, readable by its owner alone"}]),
            ErrorCode::ALL.len(),
            expected,
        )
    );
    Ok(())
}

/// `schema <path>` prints that command alone, in either spelling of JSON; a path no command has
/// is refused. Mutation 2026-12-28, the path ignored: red here.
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
        (paths, refusal(&unknown)?),
        (
            vec![json!(["sessions", "collect"])],
            (Some(2), 0, json!("invalid_argument"))
        )
    );
    Ok(())
}

/// Section 5.1's iff rule. Mutations 2026-12-28, each red here: the error object written to
/// stdout; the human error line written to stdout.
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
    drop(held);
    let human = marketvault(
        &collect(store.path(), root.path(), text(&absent))[..8],
        Some(&key),
    )?;
    assert_eq!(
        (
            refusal(&missing)?,
            refusal(&leased)?,
            human.stdout.len(),
            String::from_utf8_lossy(&human.stderr)
                .starts_with("error: input_absent (retryable false): ")
        ),
        (
            (Some(4), 0, json!("input_absent")),
            (Some(7), 0, json!("lease_held")),
            0,
            true
        )
    );
    Ok(())
}

/// Help is a result at every level, under the fixed headings, and a leaf's exits are the
/// schema's. Mutations 2026-12-28, each red here: a parser refusal written to stdout; the leaf
/// template without `EXIT CODES`; `parse` reading the derived parser, not `command()`.
#[test]
fn a_parser_refusal_is_an_invalid_argument_object_and_help_is_a_result() -> TestResult {
    let refused = marketvault(&["sessions", "collect", "--format", "json"], None)?;
    let unknown = marketvault(&["sessions", "collect", "--limit", "5", "--json"], None)?;
    let mut headed = Vec::new();
    for level in [
        &["--help"][..],
        &["sessions", "--help"],
        &["sessions", "collect", "--help"],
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
    let exits_shown = schema["commands"][0]["exits"]
        .as_object()
        .is_some_and(|exits| {
            exits.iter().all(|(code, means)| {
                shown.contains(&format!("  {code}  {}", means.as_str().unwrap_or_default()))
            })
        });
    assert_eq!(
        (refusal(&refused)?, refusal(&unknown)?, headed, exits_shown),
        (
            (Some(2), 0, json!("invalid_argument")),
            (Some(2), 0, json!("invalid_argument")),
            vec![(Some(0), 0, [true; 5]); 4],
            true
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

/// The loopback guard refuses the vendor's host, so a run of the binary with a key ends
/// `robots_stopped` with its rows written. Mutations 2026-12-28, each red here: the key printed
/// beside the error; the key written into the error's text.
#[test]
fn no_row_of_the_store_and_no_stream_holds_the_key() -> TestResult {
    let (store, root, keys) = (TempDir::new()?, TempDir::new()?, TempDir::new()?);
    let key = key_file(keys.path(), 0o600)?;
    let calendar = far_calendar(keys.path())?;
    let out = marketvault(
        &collect(store.path(), root.path(), text(&calendar)),
        Some(&key),
    )?;
    let object: Value = serde_json::from_slice(&out.stderr)?;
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
            object["details"]["report"]["robots"]["outcome"].clone(),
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
            0
        )
    );
    Ok(())
}
