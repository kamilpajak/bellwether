//! What a backup runs against the market store (architecture.md section 13.6): `snapshot` under
//! the lease, `blobs verify`, `blobs pack`, the restore of the copy and the packs, and the script
//! that runs them. Every store is written by the stub of `tests/support`; no command here builds
//! a wire.

/// The script's nights, shared with the filings store's test.
#[path = "../../filingvault/tests/support/nights.rs"]
mod nights;
mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use marketvault::cli::KEY_FILE_VARIABLE;
use marketvault::error::MarketError;
use marketvault::pack::PACK_SCHEMA;
use marketvault::snapshot::SNAPSHOT_SCHEMA;
use marketvault::store::{BLOBS, LOCK, LOG, SCHEMA_VERSION, WRITE_POLICY};
use marketvault::verify::VERIFY_SCHEMA;
use serde_json::{json, Value};
use support::*;
use tempfile::TempDir;
use vault_core::blobs::BlobStore;
use vault_core::lease::Lease;
use vault_core::CopyError;

/// The binary on `args` with the key's variable removed, its streams kept.
fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_marketvault"));
    command
        .args(args)
        .env_remove(KEY_FILE_VARIABLE)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn marketvault(args: &[&str]) -> Result<Output, std::io::Error> {
    command(args).output()
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap_or_default()
}

fn report(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

fn error_object(out: &Output) -> Value {
    serde_json::from_slice(&out.stderr).unwrap_or_default()
}

/// (exit, whether stdout is empty, the error object's code).
fn refusal(out: &Output) -> (Option<i32>, bool, Value) {
    (
        out.status.code(),
        out.stdout.is_empty(),
        error_object(out)["code"].clone(),
    )
}

/// Whether the error object's message holds `part`.
fn says(out: &Output, part: &str) -> bool {
    error_object(out)["message"]
        .as_str()
        .is_some_and(|message| message.contains(part))
}

/// Whether a refusal with no format asked is the one line of the human form, stdout empty.
fn plainly(out: &Output, code: &str) -> bool {
    let line = format!("error: {code} (retryable false): ");
    out.stdout.is_empty() && String::from_utf8_lossy(&out.stderr).starts_with(&line)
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

/// SQLite's page size where no pragma sets another, as none of this store does.
const PAGE_BYTES: usize = 4096;
/// The index of `blobs.digest`, which a read of the digests alone takes in place of the table.
const DIGEST_INDEX: &str = "sqlite_autoindex_blobs_1";

/// Overwrites the root page of the table or index `name` of `log`, so that a read of it fails.
fn damage(log: &Path, name: &str) -> TestResult {
    use std::os::unix::fs::FileExt;
    let root: u32 = rusqlite::Connection::open(log)?.query_row(
        "SELECT rootpage FROM sqlite_master WHERE name = ?1",
        [name],
        |row| row.get(0),
    )?;
    let page = [0xff; PAGE_BYTES];
    let start = u64::from(root - 1) * u64::try_from(PAGE_BYTES)?;
    let file = std::fs::OpenOptions::new().write(true).open(log)?;
    Ok(file.write_all_at(&page, start)?)
}

fn snapshot(store: &Path, out: &Path, extra: &[&str]) -> Result<Output, std::io::Error> {
    let mut args = vec!["snapshot", "--store", text(store), "--out", text(out)];
    args.extend_from_slice(&["--non-interactive", "--format", "json"]);
    args.extend_from_slice(extra);
    marketvault(&args)
}

/// The copy holds each table's rows at the log's version and its report states the copy; a dry
/// run states the source and writes nothing; neither leaves a file in the store.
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
    let stated = |log: &Path, dry_run: bool| -> Result<Value, std::io::Error> {
        Ok(json!({
            "schema": SNAPSHOT_SCHEMA,
            "store": text(store.path()),
            "out": text(&copy),
            "user_version": SCHEMA_VERSION,
            "bytes": std::fs::metadata(log)?.len(),
            "dry_run": dry_run,
            "changed": !dry_run,
        }))
    };
    let copied = tables(out.path())?;
    assert_eq!(
        (
            (dry.status.code(), report(&dry)),
            dry_wrote,
            (written.status.code(), report(&written)),
            copied.iter().map(Vec::len).collect::<Vec<usize>>(),
            copied,
            names(store.path())?,
            names(out.path())?,
        ),
        (
            (Some(0), stated(&store.path().join(LOG), true)?),
            false,
            (Some(0), stated(&copy, false)?),
            vec![1, 4, 4, 3],
            tables(store.path())?,
            before,
            vec![LOG.to_owned()],
        )
    );
    Ok(())
}

/// Each refusal by its code and the path it names, stdout empty and no copy written. The locked
/// source alone is read through `of_copy` and not through a run, which waits 30 s for it.
/// Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn a_snapshot_refuses_by_name_and_writes_nothing_to_stdout() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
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
    let unasked = [
        "snapshot",
        "--store",
        text(out.path()),
        "--out",
        text(&exists),
    ];
    let plain = plainly(&marketvault(&unasked)?, "input_absent");
    let sealed = TempDir::new()?;
    std::fs::create_dir(sealed.path().join(".copy.sqlite3.partial"))?;
    let partial_kept = snapshot(store.path(), &sealed.path().join("copy.sqlite3"), &[])?;
    std::fs::set_permissions(sealed.path(), std::fs::Permissions::from_mode(0o555))?;
    let unwritable = snapshot(store.path(), &sealed.path().join("other.sqlite3"), &[])?;
    std::fs::set_permissions(sealed.path(), std::fs::Permissions::from_mode(0o755))?;
    let log = store.path().join(LOG);
    damage(&log, DIGEST_INDEX)?;
    let malformed = snapshot(store.path(), &out.path().join("malformed.sqlite3"), &[])?;
    let help = error_object(&replaced)["suggestions"][0].clone();
    let suggested = error_object(&leased);
    let unreached = MarketError::of_copy(CopyError::SourceBusy, &log);
    assert_eq!(
        (
            (
                refusal(&replaced),
                says(&replaced, text(&exists)),
                help.as_array().and_then(|argv| argv.get(1..)),
            ),
            std::fs::read(&exists)?,
            refusal(&no_log),
            (says(&no_log, LOG), says(&no_log, "commit log")),
            (
                refusal(&no_dir),
                says(&no_dir, text(&out.path().join("absent")))
            ),
            (refusal(&leased), refusal(&leased_dry)),
            suggested["suggestions"][0].as_array().map(Vec::len),
            plain,
            (refusal(&partial_kept), refusal(&unwritable)),
            (refusal(&malformed), says(&malformed, text(&log))),
            names(out.path())?,
            (
                unreached.code().name(),
                unreached.to_string().contains(text(&log))
            ),
        ),
        (
            (
                (Some(2), true, json!("invalid_argument")),
                true,
                Some(&[json!("snapshot"), json!("--help")][..]),
            ),
            b"kept".to_vec(),
            (Some(4), true, json!("input_absent")),
            (true, false),
            ((Some(4), true, json!("input_absent")), true),
            (
                (Some(7), true, json!("lease_held")),
                (Some(7), true, json!("lease_held"))
            ),
            Some(9),
            true,
            (
                (Some(2), true, json!("io_failed")),
                (Some(2), true, json!("io_failed"))
            ),
            ((Some(2), true, json!("input_unparseable")), true),
            vec!["exists.sqlite3".to_owned()],
            ("lease_held", true),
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
fn files_of(store: &Path, hex: &str) -> Result<[PathBuf; 2], &'static str> {
    let blobs = BlobStore::new(store.join(BLOBS), WRITE_POLICY);
    let digest = blobs.named(hex).ok_or("a blob row names no blob")?;
    Ok([blobs.compressed_path_of(&digest), blobs.path_of(&digest)])
}

/// A whole store answers 0, a raw twin and two staging leftovers counted; each damage answers 1
/// in its own member, listed up to `--limit`; a log whose table `blobs` cannot be read is refused.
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
    let failures = report(&unsound)["failures"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut codes: Vec<Value> = failures.iter().map(|one| one["code"].clone()).collect();
    codes.sort_by_key(Value::to_string);
    let undecodable = failures
        .iter()
        .find(|one| one["code"] == "blob_undecodable")
        .map(|one| (&one["blob"], one["message"].as_str().map(str::is_empty)));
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
    damage(&whole.path().join(LOG), "blobs")?;
    let unreadable = verify(whole.path(), &[])?;
    let unasked = ["blobs", "verify", "--store", text(space)];
    let plain = plainly(&marketvault(&unasked)?, "input_absent");
    assert_eq!(
        (
            counts(&sound),
            counts(&unsound),
            codes,
            undecodable,
            report(&sound)["by_encoding"]["raw"]["logical_bytes"].clone(),
            counts(&cut).3,
            (
                refusal(&absent),
                refusal(&older),
                refusal(&unreadable),
                plain
            ),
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
            Some((&json!(named[0]), Some(false))),
            json!(payload.len()),
            Some(2),
            (
                (Some(4), true, json!("input_absent")),
                (Some(2), true, json!("input_schema_mismatch")),
                (Some(2), true, json!("io_failed")),
                true,
            ),
        ),
        "{} {}",
        report(&sound),
        report(&unsound)
    );
    Ok(())
}

/// The backup folder as a night states it to `blobs pack`: `have`, a line for each `.tar` with
/// its length and sha256, and `manifests`, a directory of the folder's `.manifest` files.
fn folder_stated(folder: &Path, work: &Path) -> Result<(), std::io::Error> {
    let manifests = work.join("manifests");
    std::fs::create_dir_all(&manifests)?;
    let mut have = String::new();
    for name in names(folder)? {
        let path = folder.join(&name);
        if name.ends_with(".tar") {
            let bytes = std::fs::read(&path)?;
            let digest = canon::FileDigest::of(&bytes);
            have.push_str(&format!("{name} {} {}\n", bytes.len(), digest.hex()));
        } else if name.ends_with(".manifest") {
            std::fs::copy(&path, manifests.join(&name))?;
        }
    }
    std::fs::write(work.join("have"), have)
}

/// `blobs pack` over `log` with the folder as `work` states it; `extra` ends the argv.
fn pack(store: &Path, log: &Path, work: &Path, extra: &[&str]) -> Result<Output, std::io::Error> {
    let (have, manifests) = (work.join("have"), work.join("manifests"));
    let mut args = vec!["blobs", "pack", "--store", text(store), "--log", text(log)];
    args.extend_from_slice(&["--have", text(&have), "--manifests", text(&manifests)]);
    args.extend_from_slice(&["--non-interactive", "--format", "json"]);
    args.extend_from_slice(extra);
    marketvault(&args)
}

/// What one night left: the exit and the report of its pack, its snapshot and its pack's path.
struct Night {
    packed: (Option<i32>, Value),
    log: PathBuf,
    tar: PathBuf,
}

/// One night by hand: the snapshot into the folder, then `blobs pack` over the folder as it is.
fn night(store: &Path, folder: &Path, stamp: &str) -> Result<Night, Box<dyn std::error::Error>> {
    let work = TempDir::new()?;
    let log = folder.join(format!("log-{stamp}.sqlite3"));
    let tar = folder.join(format!("blobs-{stamp}.tar"));
    if snapshot(store, &log, &[])?.status.code() != Some(0) {
        return Err("the snapshot failed".into());
    }
    folder_stated(folder, work.path())?;
    let packed = pack(store, &log, work.path(), &["--out", text(&tar)])?;
    Ok(Night {
        packed: (packed.status.code(), report(&packed)),
        log,
        tar,
    })
}

/// A new root holding `log` as the store's log and every pack of `packs` unpacked: the restore.
fn restored(log: &Path, packs: &[&Path]) -> Result<TempDir, Box<dyn std::error::Error>> {
    let root = TempDir::new()?;
    std::fs::copy(log, root.path().join(LOG))?;
    for pack in packs {
        let done = Command::new("tar")
            .arg("-xf")
            .arg(pack)
            .arg("-C")
            .arg(root.path())
            .status()?;
        if !done.success() {
            return Err(format!("tar -xf {}: {done}", pack.display()).into());
        }
    }
    Ok(root)
}

/// What `blobs verify` says of a restore: its exit, its blobs, and its rows with those absent.
fn verified(root: &Path) -> Result<(Option<i32>, Value, Value), std::io::Error> {
    let out = verify(root, &[])?;
    let said = report(&out);
    Ok((
        out.status.code(),
        said["blobs"].clone(),
        said["indexed"].clone(),
    ))
}

/// Night one packs every blob its snapshot names, night two the one blob a later run added,
/// night three none. The newest snapshot and both packs, unpacked into a new root, verify.
/// Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn two_nights_pack_what_no_pack_holds_and_the_restore_verifies() -> TestResult {
    let store = collected()?;
    let folder = TempDir::new()?;
    let first_blobs = digests(store.path())?;
    let first = night(store.path(), folder.path(), "1")?;
    hold(store.path(), &["2025-01-21"], NEXT_RUN)?;
    let second = night(store.path(), folder.path(), "2")?;
    let third = night(store.path(), folder.path(), "3")?;
    let new_blob: Vec<String> = digests(store.path())?
        .into_iter()
        .filter(|digest| !first_blobs.contains(digest))
        .collect();
    let stated =
        |log: &str, counts: [u64; 3], tar: Option<&Path>| -> Result<Value, std::io::Error> {
            let [named, held, packed] = counts;
            let bytes = tar
                .map(std::fs::metadata)
                .transpose()?
                .map(|file| file.len());
            Ok(json!({
                "schema": PACK_SCHEMA,
                "store": text(store.path()),
                "log": text(&folder.path().join(log)),
                "named": named,
                "held": held,
                "packed": packed,
                "pack": tar.and_then(Path::file_name).map(|name| name.to_string_lossy()),
                "pack_bytes": bytes.unwrap_or(0),
                "lost": [],
                "unrecorded": [],
                "not_packed": [],
                "dry_run": false,
                "changed": packed > 0,
            }))
        };
    let manifest = |tar: &Path| -> Result<Vec<String>, std::io::Error> {
        let text = std::fs::read_to_string(vault_core::pack::manifest_of(tar))?;
        Ok(text.lines().skip(1).map(str::to_owned).collect())
    };
    let whole = restored(&third.log, &[&first.tar, &second.tar])?;
    assert_eq!(
        (
            first.packed,
            second.packed,
            third.packed,
            manifest(&first.tar)?.last().cloned(),
            manifest(&second.tar)?,
            names(folder.path())?,
            names(whole.path())?,
            verified(whole.path())?,
        ),
        (
            (
                Some(0),
                stated("log-1.sqlite3", [4, 0, 4], Some(&first.tar))?
            ),
            (
                Some(0),
                stated("log-2.sqlite3", [5, 4, 1], Some(&second.tar))?
            ),
            (Some(0), stated("log-3.sqlite3", [5, 5, 0], None)?),
            Some("end 4".to_owned()),
            vec![format!("blob {}", new_blob.join(" ")), "end 1".to_owned()],
            [
                "blobs-1.tar",
                "blobs-1.tar.manifest",
                "blobs-2.tar",
                "blobs-2.tar.manifest",
                "log-1.sqlite3",
                "log-2.sqlite3",
                "log-3.sqlite3"
            ]
            .map(str::to_owned)
            .to_vec(),
            vec![BLOBS.to_owned(), LOG.to_owned()],
            (
                Some(0),
                json!(5),
                json!({"rows": 5, "absent": 0, "length_differs": 0})
            ),
        )
    );
    Ok(())
}

/// A dry run over an empty folder answers 1 with every blob `--log` names left, not the store's
/// own log's, and writes nothing; each refusal has its code, the folder's before the log's.
/// Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn blobs_pack_refuses_a_log_of_another_version_and_answers_1_on_a_dry_run_with_blobs_left(
) -> TestResult {
    let store = collected()?;
    let (out, work) = (TempDir::new()?, TempDir::new()?);
    folder_stated(out.path(), work.path())?;
    let copy = out.path().join(LOG);
    snapshot(store.path(), &copy, &[])?;
    hold(store.path(), &["2025-01-21"], NEXT_RUN)?;
    let taken = out.path().join("taken.tar");
    std::fs::write(&taken, "kept")?;
    let planned = pack(store.path(), &copy, work.path(), &["--dry-run"])?;
    let left: Vec<Value> = digests(out.path())?
        .iter()
        .map(|digest| json!({"kind": "blob", "digest": digest, "reason": "dry_run", "message": ""}))
        .collect();
    let replaced = pack(store.path(), &copy, work.path(), &["--out", text(&taken)])?;
    let no_log = pack(
        store.path(),
        &out.path().join("absent"),
        work.path(),
        &["--dry-run"],
    )?;
    let neither = pack(store.path(), &copy, work.path(), &[])?;
    let both = pack(
        store.path(),
        &copy,
        work.path(),
        &["--dry-run", "--out", text(&out.path().join("p.tar"))],
    )?;
    let empty = TempDir::new()?;
    let unlisted = pack(store.path(), &copy, empty.path(), &["--dry-run"])?;
    let unasked = ["blobs", "pack", "--store", text(store.path()), "--log"];
    let folder = ["--have", "absent", "--manifests", "absent", "--dry-run"];
    let plain = marketvault(&[&unasked[..], &[text(&copy)], &folder].concat())?;
    std::fs::write(empty.path().join("have"), "one-word\n")?;
    let no_line = pack(store.path(), &copy, empty.path(), &["--dry-run"])?;
    std::fs::write(empty.path().join("have"), "")?;
    std::fs::write(empty.path().join("manifests"), "a file")?;
    let no_directory = pack(store.path(), &copy, empty.path(), &["--dry-run"])?;
    let log_directory = pack(store.path(), out.path(), work.path(), &["--dry-run"])?;
    let bad = TempDir::new()?;
    let bad_log = bad.path().join(LOG);
    std::fs::copy(&copy, &bad_log)?;
    damage(&bad_log, DIGEST_INDEX)?;
    let unread = pack(store.path(), &bad_log, work.path(), &["--dry-run"])?;
    let unverified = verify(bad.path(), &[])?;
    rusqlite::Connection::open(&copy)?.execute_batch("PRAGMA user_version = 1")?;
    let older = pack(store.path(), &copy, work.path(), &["--dry-run"])?;
    std::fs::remove_file(work.path().join("have"))?;
    let unlisted_and_older = pack(store.path(), &copy, work.path(), &["--dry-run"])?;
    let invalid = (Some(2), true, json!("invalid_argument"));
    let absent = (Some(4), true, json!("input_absent"));
    let failed = (Some(2), true, json!("io_failed"));
    let have = empty.path().join("have");
    assert_eq!(
        (
            planned.status.code(),
            report(&planned),
            (refusal(&replaced), std::fs::read(&taken)?),
            (refusal(&no_log), refusal(&unlisted)),
            (refusal(&no_directory), refusal(&log_directory)),
            (refusal(&unread), refusal(&unverified)),
            (
                refusal(&no_line),
                says(&no_line, text(&have)),
                says(&no_line, "line 1 ")
            ),
            (
                refusal(&older),
                says(&older, text(&copy)),
                refusal(&unlisted_and_older)
            ),
            (refusal(&neither), refusal(&both)),
            plainly(&plain, "input_absent"),
            names(out.path())?,
        ),
        (
            Some(1),
            json!({
                "schema": PACK_SCHEMA,
                "store": text(store.path()),
                "log": text(&copy),
                "named": 4,
                "held": 0,
                "packed": 4,
                "pack": null,
                "pack_bytes": 0,
                "lost": [],
                "unrecorded": [],
                "not_packed": left,
                "dry_run": true,
                "changed": false,
            }),
            (invalid.clone(), b"kept".to_vec()),
            (absent.clone(), absent.clone()),
            (failed.clone(), failed.clone()),
            (failed.clone(), failed),
            ((Some(2), true, json!("input_unparseable")), true, true),
            (
                (Some(2), true, json!("input_schema_mismatch")),
                true,
                absent
            ),
            (invalid.clone(), invalid),
            true,
            vec![LOG.to_owned(), "taken.tar".to_owned()],
        )
    );
    Ok(())
}

/// An unrecorded pack, a lost one and an absent blob are each named in their own member, the
/// rest is packed and the exit is 8. A blob the store cannot read is `io_failed` and leaves no
/// pack and no manifest. Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn blobs_pack_answers_8_for_a_folder_or_store_not_whole_and_stops_on_an_unreadable_blob(
) -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let store = collected()?;
    let (out, work) = (TempDir::new()?, TempDir::new()?);
    folder_stated(out.path(), work.path())?;
    let copy = out.path().join(LOG);
    snapshot(store.path(), &copy, &[])?;
    let named = digests(store.path())?;
    let [sealed, _] = files_of(store.path(), &named[3])?;
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o000))?;
    let tar = out.path().join("p.tar");
    let unreadable = pack(store.path(), &copy, work.path(), &["--out", text(&tar)])?;
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o644))?;
    let left = names(out.path())?;
    std::fs::write(work.path().join("have"), "ghost.tar 10 abc\n")?;
    std::fs::write(
        work.path().join("manifests/old.tar.manifest"),
        "pack x 1 y\nend 0\n",
    )?;
    let [gone, _] = files_of(store.path(), &named[0])?;
    std::fs::remove_file(&gone)?;
    let partial = pack(store.path(), &copy, work.path(), &["--out", text(&tar)])?;
    let mut said = report(&partial);
    let message = said["not_packed"][0]["message"].take();
    assert_eq!(
        (
            refusal(&unreadable),
            left,
            partial.status.code(),
            said,
            message
                .as_str()
                .is_some_and(|text| text.contains(&named[0])),
            names(out.path())?,
        ),
        (
            (Some(2), true, json!("io_failed")),
            vec![LOG.to_owned()],
            Some(8),
            json!({
                "schema": PACK_SCHEMA,
                "store": text(store.path()),
                "log": text(&copy),
                "named": 4,
                "held": 0,
                "packed": 3,
                "pack": "p.tar",
                "pack_bytes": std::fs::metadata(&tar)?.len(),
                "lost": ["old.tar"],
                "unrecorded": ["ghost.tar"],
                "not_packed": [
                    {"kind": "blob", "digest": named[0], "reason": "absent", "message": null}
                ],
                "dry_run": false,
                "changed": true,
            }),
            true,
            vec![
                LOG.to_owned(),
                "p.tar".to_owned(),
                "p.tar.manifest".to_owned()
            ],
        )
    );
    Ok(())
}

/// A connection from outside this context keeps the log locked: past SQLite's busy wait each
/// reader ends `lease_held`, exit 7, stdout empty. The two run at once: one busy wait.
/// Mutations: architecture.md section 13.8, "Step 3a-5 as built".
#[test]
fn a_log_another_connection_keeps_locked_is_lease_held_for_blobs_verify_and_blobs_pack(
) -> TestResult {
    let store = collected()?;
    let work = TempDir::new()?;
    folder_stated(work.path(), work.path())?;
    let log = store.path().join(LOG);
    let (have, manifests) = (work.path().join("have"), work.path().join("manifests"));
    let other = rusqlite::Connection::open(&log)?;
    other.execute_batch("BEGIN EXCLUSIVE")?;
    let verifying =
        command(&["blobs", "verify", "--store", text(store.path()), "--json"]).spawn()?;
    let packing = command(&[
        "blobs",
        "pack",
        "--store",
        text(store.path()),
        "--log",
        text(&log),
        "--have",
        text(&have),
        "--manifests",
        text(&manifests),
        "--dry-run",
        "--json",
    ])
    .spawn()?;
    let (verifying, packing) = (verifying.wait_with_output()?, packing.wait_with_output()?);
    other.execute_batch("ROLLBACK")?;
    assert_eq!(
        (refusal(&verifying), refusal(&packing)),
        (
            (Some(7), true, json!("lease_held")),
            (Some(7), true, json!("lease_held"))
        )
    );
    Ok(())
}

/// The rollback journal SQLite keeps beside the log during a write.
fn journal(store: &Path) -> PathBuf {
    store.join(format!("{LOG}-journal"))
}

/// A copy of `store` as a writer killed inside a transaction leaves it: committed `blobs` rows
/// overwritten and beside the log the journal that undoes that. SQLite writes before the commit
/// once its cache is over both sizes; Apple's 3.54.0 has `cache_spill` 20,000 (2026-12-30).
fn interrupted(store: &Path) -> Result<TempDir, Box<dyn std::error::Error>> {
    let left = TempDir::new()?;
    let writer = rusqlite::Connection::open(store.join(LOG))?;
    writer.execute_batch(
        "PRAGMA cache_size = 1; PRAGMA cache_spill = 1;
         BEGIN; UPDATE blobs SET bytes = bytes + 1;
         WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
         INSERT INTO runs (run_id, started_at, calendar_sha256)
         SELECT 'unfinished ' || i, '', '' FROM n",
    )?;
    let copied = Command::new("cp")
        .arg("-R")
        .arg(store.join("."))
        .arg(left.path())
        .status()?;
    writer.execute_batch("ROLLBACK")?;
    if !copied.success() {
        return Err(format!("cp -R of the store: {copied}").into());
    }
    Ok(left)
}

/// The reads of a backup are refused while an interrupted write's journal stands; one collect run,
/// with nothing to ask or with a session to ask, undoes the write, and the copy and the store then
/// hold the committed rows alone. Two controls: the refusal before the run, and the same log without
/// its journal, whose four rows then state another length.
/// Mutations: architecture.md section 13.8, "Step 3b-5 as built".
#[test]
fn a_run_heals_an_interrupted_write_and_the_copy_then_succeeds() -> TestResult {
    let torn = interrupted(collected()?.path())?;
    std::fs::remove_file(journal(torn.path()))?;
    let without_journal = verified(torn.path())?;
    assert_eq!(
        (without_journal.0, &without_journal.2["length_differs"]),
        (Some(1), &json!(4)),
        "{without_journal:?}"
    );
    for (at, asked, rows) in [("2025-01-24T12:30:00Z", 0, 4), (NEXT_RUN, 2, 5)] {
        let store = interrupted(collected()?.path())?;
        let out = TempDir::new()?;
        let copy = out.path().join(LOG);
        let refused = [
            snapshot(store.path(), &copy, &[])?,
            verify(store.path(), &[])?,
        ];
        let journalled = journal(store.path()).exists();
        let stub = Stub::serving(&["2025-01-21"]);
        run(store.path(), &stub, at)??;
        let copied = snapshot(store.path(), &copy, &[])?;
        assert_eq!(
            (
                refused.each_ref().map(refusal),
                journalled,
                stub.asked().len(),
                journal(store.path()).exists(),
                copied.status.code(),
                digests(out.path())?.len(),
                verified(store.path())?,
            ),
            (
                [(); 2].map(|()| (Some(2), true, json!("io_failed"))),
                true,
                asked,
                false,
                Some(0),
                rows,
                (
                    Some(0),
                    json!(rows),
                    json!({"rows": rows, "absent": 0, "length_differs": 0})
                ),
            ),
            "{at}"
        );
    }
    Ok(())
}

/// The script over a store as a killed writer left it ends 2 with nothing in the folder and no
/// metric; after the next collect run a night packs every blob and the night after it none, with a
/// conflict copy of the pack and of its manifest beside them. That one's archive is its snapshot, not the live log a writer changed later, and with the pack it
/// unpacks to a store `blobs verify` accepts.
/// Mutations: architecture.md section 13.8, "Step 3b-5 as built".
#[test]
fn the_script_copies_the_store_night_by_night_and_the_restore_verifies() -> TestResult {
    let vault = ("marketvault", env!("CARGO_BIN_EXE_marketvault"));
    let store = interrupted(collected()?.path())?;
    let bench = nights::bench(vault.0, store.path())?;
    let folder = bench.path().join(nights::FOLDER);
    let textfile = bench.path().join("textfile");
    let after = bench.path().join("stub").join(LOG);
    let run_night = |stamp: &str, after: Option<&Path>| -> Result<_, std::io::Error> {
        let ran = nights::night(vault, bench.path(), stamp, after)?;
        let said = String::from_utf8_lossy(&ran.stderr).into_owned();
        Ok((ran.status.code(), said))
    };
    let killed = run_night("20261230T123000Z", None)?;
    let left = [nights::listed(&folder), nights::listed(&textfile)].concat();
    hold(store.path(), &["2025-01-21"], NEXT_RUN)?;
    std::fs::copy(store.path().join(LOG), &after)?;
    rusqlite::Connection::open(&after)?.execute_batch("CREATE TABLE written_after (x)")?;
    let first = run_night("20261231T123000Z", None)?;
    let pack = "bellwether-marketvault-blobs-20261231T123000Z";
    for end in ["tar", "tar.manifest"] {
        let copy = folder.join(format!("{pack} (conflicted copy).{end}"));
        std::fs::copy(folder.join(format!("{pack}.{end}")), copy)?;
    }
    let second = run_night("20270101T123000Z", Some(&after))?;
    let restored = nights::restore(&folder)?;
    let late = "SELECT count(*) FROM sqlite_master WHERE name = 'written_after'";
    let prom = std::fs::read_to_string(textfile.join("marketvault-backup.prom"))?;
    assert_eq!(
        (
            [killed.0, first.0, second.0],
            left,
            nights::listed(&folder),
            names(restored.path())?,
            verified(restored.path())?,
            rows(restored.path(), late)?.concat(),
            rows(store.path(), late)?.concat(),
            prom.contains("marketvault_backup_packs_bytes "),
        ),
        (
            [Some(2), Some(0), Some(0)],
            Vec::<String>::new(),
            [
                "bellwether-marketvault-blobs-20261231T123000Z (conflicted copy).tar",
                "bellwether-marketvault-blobs-20261231T123000Z (conflicted copy).tar.manifest",
                "bellwether-marketvault-blobs-20261231T123000Z.tar",
                "bellwether-marketvault-blobs-20261231T123000Z.tar.manifest",
                "bellwether-marketvault-log-20261231T123000Z.tar.gz",
                "bellwether-marketvault-log-20270101T123000Z.tar.gz",
            ]
            .map(str::to_owned)
            .to_vec(),
            vec![BLOBS.to_owned(), LOG.to_owned()],
            (
                Some(0),
                json!(5),
                json!({"rows": 5, "absent": 0, "length_differs": 0})
            ),
            "0".to_owned(),
            "1".to_owned(),
            true,
        ),
        "{killed:?} {first:?} {second:?}"
    );
    Ok(())
}
