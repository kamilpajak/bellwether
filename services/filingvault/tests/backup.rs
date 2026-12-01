//! What the daily backup runs against a store (architecture.md section 12.2, "Backup"):
//! `snapshot` under the lease, `blobs verify`, and the restore of the copy.

mod support;

use std::path::Path;
use std::process::{Command, Output};

use filingvault::store::{LOCK, LOG};
use serde_json::Value;
use support::{Stub, RUN};
use tempfile::TempDir;
use vault_core::lease::Lease;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn filingvault(args: &[&str]) -> Result<Output, std::io::Error> {
    Command::new(env!("CARGO_BIN_EXE_filingvault"))
        .args(args)
        .env_remove("BELLWETHER_FEED_CONTACT")
        .env_remove("BELLWETHER_FEED_CONTACT_FILE")
        .output()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap_or_default()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

fn error_code(out: &Output) -> Value {
    serde_json::from_slice::<Value>(&out.stderr).unwrap_or_default()["code"].clone()
}

/// A store one stub run of `Stub::sec()` wrote.
fn collected() -> Result<TempDir, Box<dyn std::error::Error>> {
    let store = TempDir::new()?;
    support::run(store.path(), &Stub::sec(), RUN)??;
    Ok(store)
}

fn snapshot(store: &Path, out: &Path, extra: &[&str]) -> Result<Output, std::io::Error> {
    let mut args = vec![
        "snapshot",
        "--store",
        text(store),
        "--out",
        text(out),
        "--non-interactive",
        "--format",
        "json",
    ];
    args.extend_from_slice(extra);
    filingvault(&args)
}

fn verify(store: &Path) -> Result<Output, std::io::Error> {
    filingvault(&[
        "blobs",
        "verify",
        "--store",
        text(store),
        "--format",
        "json",
    ])
}

/// The copy holds every row of the log at its version; a dry run writes nothing and reads the
/// source's version. Mutation 2026-12-01, the dry run writing the copy: red here.
#[test]
fn a_snapshot_is_the_logs_rows_at_its_version_and_a_dry_run_writes_nothing() -> TestResult {
    let store = collected()?;
    let out = TempDir::new()?;
    let copy = out.path().join(LOG);
    let dry = snapshot(store.path(), &copy, &["--dry-run"])?;
    let dry_wrote = copy.exists();
    let written = snapshot(store.path(), &copy, &[])?;
    let rows =
        |dir: &Path| support::rows(dir, "SELECT seq, kind, target FROM attempts ORDER BY seq");
    assert_eq!(
        (
            dry.status.code(),
            json(&dry)["user_version"].clone(),
            dry_wrote,
            written.status.code(),
            json(&written)["schema"].clone(),
            json(&written)["user_version"].clone(),
            rows(out.path())?,
        ),
        (
            Some(0),
            serde_json::json!(filingvault::store::SCHEMA_VERSION),
            false,
            Some(0),
            serde_json::json!(filingvault::snapshot::SNAPSHOT_SCHEMA),
            serde_json::json!(filingvault::store::SCHEMA_VERSION),
            rows(store.path())?,
        )
    );
    Ok(())
}

/// Each refusal by its code and exit, stdout empty: the copy exists (2), no log (4), no output
/// directory (4), the lease held (7, retryable). The log is named by its own path, never as the
/// news store's commit log. Mutation 2026-12-01, `CopyError::LeaseHeld` read as `io_failed`: red.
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
    drop(held);
    let read = |out: &Output| (out.status.code(), out.stdout.is_empty(), error_code(out));
    assert_eq!(
        (
            read(&replaced),
            std::fs::read(&exists)?,
            read(&no_log),
            String::from_utf8_lossy(&no_log.stderr).contains("commit log"),
            read(&no_dir),
            read(&leased),
        ),
        (
            (Some(2), true, serde_json::json!("invalid_argument")),
            b"kept".to_vec(),
            (Some(4), true, serde_json::json!("input_absent")),
            false,
            (Some(4), true, serde_json::json!("input_absent")),
            (Some(7), true, serde_json::json!("lease_held")),
        )
    );
    Ok(())
}

/// A written store reads back whole: every row names a blob of its length. Then each kind of
/// damage answers no: a blob's bytes altered, a row's length changed, a row whose blob is gone.
/// Mutations 2026-12-01, each red here: `is_sound` ignoring `indexed.absent`; `verify` handed no
/// rows; `recorded_length` reading `stored_bytes`.
#[test]
fn blobs_verify_answers_0_for_a_whole_store_and_1_for_each_kind_of_damage() -> TestResult {
    let whole = collected()?;
    let read = |out: &Output| {
        let report = json(out);
        (
            out.status.code(),
            report["failed"].clone(),
            report["indexed"]["absent"].clone(),
            report["indexed"]["length_differs"].clone(),
        )
    };
    let sound = verify(whole.path())?;
    let blobs = json(&sound)["blobs"].clone();
    let rows = support::rows(whole.path(), "SELECT count(*) FROM blobs")?;

    let altered = collected()?;
    let digest = support::rows(
        altered.path(),
        "SELECT digest FROM blobs ORDER BY digest LIMIT 1",
    )?
    .join("");
    let path = altered.path().join(format!(
        "blobs/sha256/{}/{}/{digest}.zst",
        &digest[..2],
        &digest[2..4]
    ));
    std::fs::write(&path, b"not the stored frame")?;

    let lengthened = collected()?;
    rusqlite::Connection::open(lengthened.path().join(LOG))?.execute(
        "UPDATE blobs SET bytes = bytes + 1 WHERE digest = (SELECT min(digest) FROM blobs)",
        [],
    )?;

    let gone = collected()?;
    let digest = support::rows(
        gone.path(),
        "SELECT digest FROM blobs ORDER BY digest LIMIT 1",
    )?
    .join("");
    std::fs::remove_file(gone.path().join(format!(
        "blobs/sha256/{}/{}/{digest}.zst",
        &digest[..2],
        &digest[2..4]
    )))?;
    let absent = verify(&whole.path().join("absent"))?;
    assert_eq!(
        (
            read(&sound),
            blobs.to_string(),
            read(&verify(altered.path())?),
            read(&verify(lengthened.path())?),
            read(&verify(gone.path())?),
            (absent.status.code(), error_code(&absent)),
        ),
        (
            (
                Some(0),
                serde_json::json!(0),
                serde_json::json!(0),
                serde_json::json!(0)
            ),
            rows.join(""),
            (
                Some(1),
                serde_json::json!(1),
                serde_json::json!(0),
                serde_json::json!(0)
            ),
            (
                Some(1),
                serde_json::json!(0),
                serde_json::json!(0),
                serde_json::json!(1)
            ),
            (
                Some(1),
                serde_json::json!(0),
                serde_json::json!(1),
                serde_json::json!(0)
            ),
            (Some(4), serde_json::json!("input_absent")),
        )
    );
    Ok(())
}

/// `blobs pack`'s own answers: a dry run over an empty folder is exit 1 with every blob to pack;
/// an existing `--out` is refused, as is an absent pack listing and a log of another version.
/// Mutation 2026-12-01, the log's version not checked: red here.
#[test]
fn blobs_pack_plans_refuses_by_name_and_reads_only_its_own_version() -> TestResult {
    let store = collected()?;
    let out = TempDir::new()?;
    let (have, manifests) = (out.path().join("have"), out.path().join("manifests"));
    std::fs::write(&have, "")?;
    std::fs::create_dir(&manifests)?;
    let copy = out.path().join(LOG);
    snapshot(store.path(), &copy, &[])?;
    let taken = out.path().join("taken.tar");
    std::fs::write(&taken, "")?;
    let pack = |log: &Path, have: &Path, extra: &[&str]| {
        let mut args = vec![
            "blobs",
            "pack",
            "--store",
            text(store.path()),
            "--log",
            text(log),
            "--have",
            text(have),
            "--manifests",
            text(&manifests),
            "--format",
            "json",
        ];
        args.extend_from_slice(extra);
        filingvault(&args)
    };
    let planned = pack(&copy, &have, &["--dry-run"])?;
    let replaced = pack(&copy, &have, &["--out", text(&taken)])?;
    let unlisted = pack(&copy, &out.path().join("absent"), &["--dry-run"])?;
    rusqlite::Connection::open(&copy)?.execute_batch("PRAGMA user_version = 1")?;
    let older = pack(&copy, &have, &["--dry-run"])?;
    let rows = support::rows(store.path(), "SELECT count(*) FROM blobs")?.join("");
    let read = |out: &Output| (out.status.code(), error_code(out));
    assert_eq!(
        (
            planned.status.code(),
            json(&planned)["packed"].to_string(),
            json(&planned)["named"].to_string(),
            read(&replaced),
            read(&unlisted),
            read(&older),
        ),
        (
            Some(1),
            rows.clone(),
            rows,
            (Some(2), serde_json::json!("invalid_argument")),
            (Some(4), serde_json::json!("input_absent")),
            (Some(2), serde_json::json!("input_schema_mismatch")),
        )
    );
    Ok(())
}
