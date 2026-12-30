//! What the daily backup runs against a store (architecture.md section 12.2, "Backup"):
//! `snapshot` under the lease, `blobs verify`, and the restore of the copy.

#[path = "support/nights.rs"]
mod nights;
mod support;

use std::path::Path;
use std::process::{Command, Output};

use filingvault::store::{LOCK, LOG};
use serde_json::Value;
use support::{Stub, RUN};
use tempfile::TempDir;
use vault_core::lease::Lease;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Runs this binary's tests one at a time. Without it, before `vault_core`'s lease unlocked on
/// drop: 0 red of 320 runs, so not shown needed or unneeded (architecture.md section 12.2, W2).
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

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
    let _alone = alone();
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
    let _alone = alone();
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
    let _alone = alone();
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

const NIGHTS: [&str; 2] = ["20261202T091000Z", "20261203T091000Z"];
/// What the harness runs: the script's argument and this build's binary.
const VAULT: (&str, &str) = ("filingvault", env!("CARGO_BIN_EXE_filingvault"));

/// Section 8 row FV9. The first night packs every blob the snapshot names, the second, with no
/// blob added, writes no pack; no log archive holds a blob or the live log's WAL, and the second
/// night's log is its snapshot, not the live log a writer changed after it. The newest archive and
/// every pack, unpacked, are a store `filingvault blobs verify` accepts with every row's blob
/// present. Mutations 2026-12-01, each red here: the filingvault case not running `blobs pack`;
/// its skip list naming `commit.sqlite3`; its tar taking the log from the store.
#[test]
fn each_night_packs_what_no_pack_holds_and_the_restore_verifies() -> TestResult {
    let _alone = alone();
    let store = collected()?;
    let work = nights::bench(VAULT.0, store.path())?;
    let folder = work.path().join(nights::FOLDER);
    let after = work.path().join("stub/after");
    std::fs::create_dir(&after)?;
    std::fs::copy(store.path().join(LOG), after.join(LOG))?;
    rusqlite::Connection::open(after.join(LOG))?
        .execute_batch("CREATE TABLE written_after_the_snapshot (x)")?;
    let mut exits = Vec::new();
    for (stamp, after) in NIGHTS.into_iter().zip([None, Some(after.join(LOG))]) {
        let ran = nights::night(VAULT, work.path(), stamp, after.as_deref())?;
        exits.push((
            ran.status.code(),
            String::from_utf8_lossy(&ran.stderr).into_owned(),
        ));
    }
    let restored = nights::restore(&folder)?;
    let verified = verify(restored.path())?;
    let rows = support::rows(store.path(), "SELECT count(*) FROM blobs")?.join("");
    let manifest = std::fs::read_to_string(folder.join(format!(
        "bellwether-filingvault-blobs-{}.tar.manifest",
        NIGHTS[0]
    )))?;
    let prom = std::fs::read_to_string(work.path().join("textfile/filingvault-backup.prom"))?;
    let restored_names = nights::listed(restored.path());
    let late = "SELECT count(*) FROM sqlite_master WHERE name = 'written_after_the_snapshot'";
    let restored_late = support::rows(restored.path(), late)?;
    let live_late = support::rows(store.path(), late)?;
    assert_eq!(
        (
            exits.iter().map(|(exit, _)| *exit).collect::<Vec<_>>(),
            nights::listed(&folder),
            manifest.lines().last().map(str::to_owned),
            restored_names,
            verified.status.code(),
            json(&verified)["indexed"]["rows"].to_string(),
            json(&verified)["indexed"]["absent"].clone(),
            prom.contains("filingvault_backup_packs_bytes "),
            restored_late,
            live_late,
        ),
        (
            vec![Some(0), Some(0)],
            vec![
                format!("bellwether-filingvault-blobs-{}.tar", NIGHTS[0]),
                format!("bellwether-filingvault-blobs-{}.tar.manifest", NIGHTS[0]),
                format!("bellwether-filingvault-log-{}.tar.gz", NIGHTS[0]),
                format!("bellwether-filingvault-log-{}.tar.gz", NIGHTS[1]),
            ],
            Some(format!("end {rows}")),
            vec!["blobs".to_owned(), LOG.to_owned()],
            Some(0),
            rows,
            serde_json::json!(0),
            true,
            vec!["0".to_owned()],
            vec!["1".to_owned()],
        ),
        "{exits:?}"
    );
    Ok(())
}

/// `blobs pack`'s own answers: a dry run over an empty folder is exit 1 with every blob to pack;
/// an existing `--out` is refused, as is an absent pack listing and a log of another version.
/// Mutation 2026-12-01, the log's version not checked: red here.
#[test]
fn blobs_pack_plans_refuses_by_name_and_reads_only_its_own_version() -> TestResult {
    let _alone = alone();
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
    let both = pack(&copy, &out.path().join("absent"), &["--dry-run"])?;
    let rows = support::rows(store.path(), "SELECT count(*) FROM blobs")?.join("");
    let read = |out: &Output| (out.status.code(), error_code(out));
    assert_eq!(
        (
            planned.status.code(),
            json(&planned)["packed"].to_string(),
            json(&planned)["named"].to_string(),
            json(&planned)["dry_run"].clone(),
            json(&planned)["changed"].clone(),
            read(&replaced),
            taken.exists(),
            read(&unlisted),
            read(&older),
            read(&both),
        ),
        (
            Some(1),
            rows.clone(),
            rows,
            serde_json::json!(true),
            serde_json::json!(false),
            (Some(2), serde_json::json!("invalid_argument")),
            true,
            (Some(4), serde_json::json!("input_absent")),
            (Some(2), serde_json::json!("input_schema_mismatch")),
            (Some(4), serde_json::json!("input_absent")),
        )
    );
    Ok(())
}

/// Every `filingvault_` family the alert rules read is one this binary writes, `ledger::GAUGES`
/// and the read's instant, or one the backup script writes; `newsvault`'s deploy test holds the
/// other direction. Mutation 2026-12-01, a gauge renamed in `ledger::GAUGES`: red here.
#[test]
fn every_filingvault_family_a_rule_reads_has_a_writer() -> TestResult {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let rules = std::fs::read_to_string(root.join("deploy/prometheus/newsvault.rules.yml"))?;
    let script = std::fs::read_to_string(root.join("deploy/systemd/newsvault-backup"))?;
    let words = |text: &str| -> std::collections::BTreeSet<String> {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| word.starts_with("filingvault_"))
            .map(str::to_owned)
            .collect()
    };
    let written: std::collections::BTreeSet<String> = filingvault::ledger::GAUGES
        .iter()
        .map(|name| format!("filingvault_{name}"))
        .chain(["filingvault_ledger_at_timestamp_seconds".to_owned()])
        .chain(words(&script))
        .collect();
    let unwritten: Vec<String> = words(&rules).difference(&written).cloned().collect();
    assert_eq!(unwritten, Vec::<String>::new());
    Ok(())
}

/// One `blobs pack --out` over `store`'s snapshot, with `have` and `manifests` as the folder.
fn pack_out(
    store: &Path,
    have: &str,
    manifest: Option<&str>,
) -> Result<(Output, TempDir), Box<dyn std::error::Error>> {
    let work = TempDir::new()?;
    let (listing, manifests, copy) = (
        work.path().join("have"),
        work.path().join("manifests"),
        work.path().join(LOG),
    );
    std::fs::write(&listing, have)?;
    std::fs::create_dir(&manifests)?;
    if let Some(name) = manifest {
        std::fs::write(manifests.join(name), "pack x 1 y\nend 0\n")?;
    }
    snapshot(store, &copy, &[])?;
    let out = work.path().join("p.tar");
    let ran = filingvault(&[
        "blobs",
        "pack",
        "--store",
        text(store),
        "--log",
        text(&copy),
        "--have",
        text(&listing),
        "--manifests",
        text(&manifests),
        "--out",
        text(&out),
        "--format",
        "json",
    ])?;
    Ok((ran, work))
}

fn first_blob(store: &Path, order: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    let digest = support::rows(
        store,
        &format!("SELECT digest FROM blobs ORDER BY digest {order} LIMIT 1"),
    )?
    .join("");
    Ok(store.join(format!(
        "blobs/sha256/{}/{}/{digest}.zst",
        &digest[..2],
        &digest[2..4]
    )))
}

/// Exit 8 for each way the folder or the store is not whole: a blob the log names is absent
/// (named `absent`), a pack no manifest names, a manifest whose pack the folder does not hold.
#[test]
fn blobs_pack_exits_8_for_an_absent_blob_an_unrecorded_pack_and_a_lost_one() -> TestResult {
    let _alone = alone();
    let absent = collected()?;
    std::fs::remove_file(first_blob(absent.path(), "ASC")?)?;
    let (gone, _w1) = pack_out(absent.path(), "", None)?;
    let whole = collected()?;
    let (unrecorded, _w2) = pack_out(whole.path(), "ghost.tar 10 abc\n", None)?;
    let (lost, _w3) = pack_out(whole.path(), "", Some("old.tar.manifest"))?;
    assert_eq!(
        (
            gone.status.code(),
            json(&gone)["not_packed"][0]["reason"].clone(),
            json(&gone)["not_packed"][0]["kind"].clone(),
            unrecorded.status.code(),
            json(&unrecorded)["unrecorded"].clone(),
            lost.status.code(),
            json(&lost)["lost"].clone(),
        ),
        (
            Some(8),
            serde_json::json!("absent"),
            serde_json::json!("blob"),
            Some(8),
            serde_json::json!(["ghost.tar"]),
            Some(8),
            serde_json::json!(["old.tar"]),
        )
    );
    Ok(())
}

/// A blob the store cannot read is `io_failed`, never a member left out, and the partial pack
/// and its manifest are removed.
#[test]
fn blobs_pack_stops_on_an_unreadable_blob_and_leaves_no_partial_pack() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let _alone = alone();
    let store = collected()?;
    let sealed = first_blob(store.path(), "DESC")?;
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o000))?;
    let (ran, work) = pack_out(store.path(), "", None)?;
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o644))?;
    assert_eq!(
        (
            ran.status.code(),
            error_code(&ran),
            work.path().join("p.tar").exists(),
            work.path().join("p.tar.manifest").exists(),
        ),
        (Some(2), serde_json::json!("io_failed"), false, false)
    );
    Ok(())
}

/// A connection outside the lease that keeps the log locked is `lease_held`, retryable, as the
/// `snapshot` exit table states.
#[test]
fn a_log_kept_busy_outside_the_lease_is_lease_held() {
    let refused = filingvault::error::FilingsError::of_copy(
        vault_core::CopyError::SourceBusy,
        Path::new("filings.sqlite3"),
    );
    assert_eq!(refused.code().name(), "lease_held");
}
