//! What a backup runs against the market store (architecture.md section 13.6): `snapshot` under
//! the lease, `blobs verify`, `blobs pack`, and the restore of the copy and the packs. Every
//! store is written by the stub of `tests/support`; no command here builds a wire.

mod support;

use std::path::Path;
use std::process::{Command, Output};

use marketvault::cli::KEY_FILE_VARIABLE;
use marketvault::error::MarketError;
use marketvault::snapshot::SNAPSHOT_SCHEMA;
use marketvault::store::{BLOBS, LOCK, LOG, SCHEMA_VERSION, WRITE_POLICY};
use marketvault::verify::VERIFY_SCHEMA;
use serde_json::{json, Value};
use support::*;
use tempfile::TempDir;
use vault_core::blobs::BlobStore;
use vault_core::lease::Lease;
use vault_core::CopyError;

fn marketvault(args: &[&str]) -> Result<Output, std::io::Error> {
    Command::new(env!("CARGO_BIN_EXE_marketvault"))
        .args(args)
        .env_remove(KEY_FILE_VARIABLE)
        .output()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap_or_default()
}

fn report(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

/// (exit, whether stdout is empty, the error object's code).
fn refusal(out: &Output) -> (Option<i32>, bool, Value) {
    let object: Value = serde_json::from_slice(&out.stderr).unwrap_or_default();
    (
        out.status.code(),
        out.stdout.is_empty(),
        object["code"].clone(),
    )
}

/// One stub run at `at` that holds each of `sessions` under a body of its own, so each is a
/// blob of its own beside robots.txt's.
fn hold(store: &Path, sessions: &[&str], at: &str) -> TestResult {
    let stub = sessions
        .iter()
        .zip(1..)
        .fold(Stub::serving(&[]), |stub, (session, number)| {
            let body = grouped_body(FLOOR, session, number);
            stub.answering(&session_url(session), Reply::Status(OK, body))
        });
    run(store, &stub, at)??;
    Ok(())
}

/// A store one run wrote: robots.txt and the three planned sessions, four blobs.
fn collected() -> Result<TempDir, Box<dyn std::error::Error>> {
    let store = TempDir::new()?;
    hold(store.path(), &PLANNED, RUN)?;
    Ok(store)
}

fn names(dir: &Path) -> Result<Vec<String>, std::io::Error> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

fn snapshot(store: &Path, out: &Path, extra: &[&str]) -> Result<Output, std::io::Error> {
    let mut args = vec!["snapshot", "--store", text(store), "--out", text(out)];
    args.extend_from_slice(&["--non-interactive", "--format", "json"]);
    args.extend_from_slice(extra);
    marketvault(&args)
}

/// The copy holds the rows of each table of the log at its version, and its report states the
/// copy; a dry run states the source and writes nothing; neither leaves a file in the store.
/// Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn a_snapshot_is_the_logs_rows_at_its_version_and_a_dry_run_writes_nothing() -> TestResult {
    let store = collected()?;
    let out = TempDir::new()?;
    let copy = out.path().join(LOG);
    let before = names(store.path())?;
    let dry = snapshot(store.path(), &copy, &["--dry-run"])?;
    let dry_wrote = copy.exists();
    let written = snapshot(store.path(), &copy, &[])?;
    let tables = |dir: &Path| -> Result<Vec<Vec<String>>, Box<dyn std::error::Error>> {
        [
            "SELECT run_id, exit, planned, held FROM runs ORDER BY run_id",
            "SELECT seq, kind, target, raw_blob FROM attempts ORDER BY seq",
            "SELECT digest, bytes, stored_bytes FROM blobs ORDER BY digest",
            "SELECT session, state FROM sessions ORDER BY session",
        ]
        .iter()
        .map(|sql| rows(dir, sql))
        .collect()
    };
    let stated = |out: &Output, bytes: u64, dry_run: bool| {
        (
            out.status.code(),
            report(out)
                == json!({
                    "schema": SNAPSHOT_SCHEMA,
                    "store": text(store.path()),
                    "out": text(&copy),
                    "user_version": SCHEMA_VERSION,
                    "bytes": bytes,
                    "dry_run": dry_run,
                    "changed": !dry_run,
                }),
        )
    };
    let copied = tables(out.path())?;
    assert_eq!(
        (
            stated(&dry, std::fs::metadata(store.path().join(LOG))?.len(), true),
            dry_wrote,
            stated(&written, std::fs::metadata(&copy)?.len(), false),
            copied.iter().map(Vec::len).collect::<Vec<usize>>(),
            copied,
            names(store.path())?,
            names(out.path())?,
        ),
        (
            (Some(0), true),
            false,
            (Some(0), true),
            vec![1, 4, 4, 3],
            tables(store.path())?,
            before,
            vec![LOG.to_owned()],
        ),
        "{} {}",
        report(&dry),
        report(&written)
    );
    Ok(())
}

/// Each refusal by its code and exit, stdout empty and no copy written: `--out` exists (2), no
/// log, named by its own path (4), no output directory (4), the lease held (7, retryable, its
/// argv suggested), an option left out (2); and the two refusals of the copy no test reaches.
/// Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn a_snapshot_refuses_by_name_and_writes_nothing_to_stdout() -> TestResult {
    let store = collected()?;
    let out = TempDir::new()?;
    let exists = out.path().join("exists.sqlite3");
    std::fs::write(&exists, b"kept")?;
    let replaced = snapshot(store.path(), &exists, &[])?;
    let no_log = snapshot(out.path(), &out.path().join("copy.sqlite3"), &[])?;
    let no_dir = snapshot(store.path(), &out.path().join("absent/copy.sqlite3"), &[])?;
    let held = Lease::take(&store.path().join(LOCK))?;
    let leased = snapshot(store.path(), &out.path().join("leased.sqlite3"), &[])?;
    let leased_dry = snapshot(
        store.path(),
        &out.path().join("dry.sqlite3"),
        &["--dry-run"],
    )?;
    drop(held);
    let no_out = marketvault(&["snapshot", "--store", text(store.path()), "--json"])?;
    let no_store = marketvault(&["snapshot", "--out", text(&exists), "--json"])?;
    let no_log_said: Value = serde_json::from_slice(&no_log.stderr)?;
    let said = no_log_said["message"].as_str().unwrap_or_default();
    let suggested: Value = serde_json::from_slice(&leased.stderr)?;
    let log = Path::new("market.sqlite3");
    let unreached = [
        MarketError::of_copy(CopyError::SourceBusy, log),
        MarketError::of_copy(CopyError::CopyMalformed("a page".to_owned()), log),
    ]
    .map(|refused| {
        (
            refused.code().name(),
            refused.to_string().contains("market.sqlite3"),
        )
    });
    assert_eq!(
        (
            refusal(&replaced),
            std::fs::read(&exists)?,
            refusal(&no_log),
            (said.contains(LOG), said.contains("commit log")),
            refusal(&no_dir),
            (refusal(&leased), refusal(&leased_dry)),
            suggested["suggestions"][0].as_array().map(Vec::len),
            (refusal(&no_out), refusal(&no_store)),
            names(out.path())?,
            unreached,
        ),
        (
            (Some(2), true, json!("invalid_argument")),
            b"kept".to_vec(),
            (Some(4), true, json!("input_absent")),
            (true, false),
            (Some(4), true, json!("input_absent")),
            (
                (Some(7), true, json!("lease_held")),
                (Some(7), true, json!("lease_held"))
            ),
            Some(9),
            (
                (Some(2), true, json!("invalid_argument")),
                (Some(2), true, json!("invalid_argument"))
            ),
            vec!["exists.sqlite3".to_owned()],
            [("lease_held", true), ("input_unparseable", true)],
        )
    );
    Ok(())
}

fn verify(store: &Path, extra: &[&str]) -> Result<Output, std::io::Error> {
    let mut args = vec![
        "blobs",
        "verify",
        "--store",
        text(store),
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    marketvault(&args)
}

/// The digests the log's `blobs` rows name, in digest order.
fn digests(store: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    rows(store, "SELECT digest FROM blobs ORDER BY digest")
}

/// The `.zst` file of the blob `hex` names, and its raw twin's path.
fn files_of(store: &Path, hex: &str) -> Result<[std::path::PathBuf; 2], &'static str> {
    let blobs = BlobStore::new(store.join(BLOBS), WRITE_POLICY);
    let digest = blobs.named(hex).ok_or("a blob row names no blob")?;
    Ok([blobs.compressed_path_of(&digest), blobs.path_of(&digest)])
}

/// A whole store answers 0 and states each count, a raw twin and two staging leftovers counted
/// and not held against it. A store with a frame that is no frame, a row of another length, a
/// row whose blob is gone and two stray files answers 1, each named in its own member, the
/// failures listed up to `--limit`. No log is 4, a log of another version 2.
/// Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn blobs_verify_answers_0_for_a_whole_store_and_1_for_a_damaged_blob_or_a_row_without_one(
) -> TestResult {
    let whole = collected()?;
    let named = digests(whole.path())?;
    let [frame, raw] = files_of(whole.path(), &named[0])?;
    let blobs = BlobStore::new(whole.path().join(BLOBS), WRITE_POLICY);
    let payload = blobs.read_verified(&blobs.named(&named[0]).ok_or("no blob")?)?;
    std::fs::write(&raw, &payload)?;
    let space = frame.ancestors().nth(3).ok_or("no blob space")?;
    for leftover in [".tmp-a-run-1", ".tmp-a-run-2"] {
        std::fs::write(space.join(leftover), b"a staged file a crash left")?;
    }
    let sound = verify(whole.path(), &[])?;

    let damaged = collected()?;
    let named = digests(damaged.path())?;
    let [altered, _] = files_of(damaged.path(), &named[0])?;
    std::fs::write(&altered, b"not the stored frame")?;
    rusqlite::Connection::open(damaged.path().join(LOG))?.execute(
        "UPDATE blobs SET bytes = bytes + 1 WHERE digest = ?1",
        [&named[1]],
    )?;
    let [gone, _] = files_of(damaged.path(), &named[2])?;
    std::fs::remove_file(&gone)?;
    for stray in ["stray-1", "stray-2"] {
        std::fs::write(altered.with_file_name(stray), b"names no digest")?;
    }
    let unsound = verify(damaged.path(), &[])?;
    let cut = verify(damaged.path(), &["--limit", "2"])?;
    let mut codes: Vec<Value> = report(&unsound)["failures"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|failure| failure["code"].clone())
        .collect();
    codes.sort_by_key(Value::to_string);
    let counts = |out: &Output| {
        let mut said = report(out);
        let listed = said["failures"].as_array().map(Vec::len);
        let encodings: Vec<(String, Value)> = said["by_encoding"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, tally)| (name.clone(), tally["blobs"].clone()))
            .collect();
        for member in ["failures", "by_encoding"] {
            said.as_object_mut().and_then(|said| said.remove(member));
        }
        (out.status.code(), said, encodings, listed)
    };
    let absent = verify(&whole.path().join("absent"), &[])?;
    rusqlite::Connection::open(damaged.path().join(LOG))?
        .execute_batch("PRAGMA user_version = 1")?;
    let older = verify(damaged.path(), &[])?;
    let no_store = marketvault(&["blobs", "verify", "--json"])?;
    assert_eq!(
        (
            counts(&sound),
            counts(&unsound),
            codes,
            counts(&cut).3,
            (refusal(&absent), refusal(&older), refusal(&no_store)),
        ),
        (
            (
                Some(0),
                json!({
                    "schema": VERIFY_SCHEMA,
                    "store": text(whole.path()),
                    "blobs": 4,
                    "verified": 4,
                    "failed": 0,
                    "listing_failed": 0,
                    "both_copies": 1,
                    "staging_leftovers": 2,
                    "indexed": {"rows": 4, "absent": 0, "length_differs": 0},
                    "changed": false,
                }),
                vec![("raw".to_owned(), json!(1)), ("zstd".to_owned(), json!(4))],
                Some(0),
            ),
            (
                Some(1),
                json!({
                    "schema": VERIFY_SCHEMA,
                    "store": text(damaged.path()),
                    "blobs": 3,
                    "verified": 2,
                    "failed": 1,
                    "listing_failed": 2,
                    "both_copies": 0,
                    "staging_leftovers": 0,
                    "indexed": {"rows": 4, "absent": 1, "length_differs": 1},
                    "changed": false,
                }),
                vec![("zstd".to_owned(), json!(2))],
                Some(3),
            ),
            vec![
                json!("blob_stray"),
                json!("blob_stray"),
                json!("blob_undecodable")
            ],
            Some(2),
            (
                (Some(4), true, json!("input_absent")),
                (Some(2), true, json!("input_schema_mismatch")),
                (Some(2), true, json!("invalid_argument")),
            ),
        ),
        "{} {}",
        report(&sound),
        report(&unsound)
    );
    Ok(())
}
