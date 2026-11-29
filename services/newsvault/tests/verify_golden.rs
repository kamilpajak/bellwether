//! `newsvault blobs verify` over stores built from committed bytes only, each invocation's exit,
//! stdout and stderr held in `fixtures/blobs_verify/expected.json` (architecture.md section 12.8,
//! step 16). The store's path reads `<store>` and the binary's `<newsvault>`; nothing else is
//! rewritten. Nothing here writes the golden file: a PR that changes these bytes re-records it and
//! says why, as one that bumps `zstd` must (the `.zst` files' `stored_bytes`).

use std::error::Error;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use news_provider::RunId;
use newsvault::store::{self, Committer, COMMIT_LOG};
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
/// A case's name, the directory read as `<store>`, the `--store` given, more arguments, formats.
type Case<'a> = (&'a str, &'a TempDir, &'a Path, &'a [&'a str], &'a [&'a str]);

const EXPECTED: &str = include_str!("fixtures/blobs_verify/expected.json");
const VECTOR: &str = include_str!("vectors/blob_tree.json");
const RUN: &str = "verify-golden";
const AT: &str = "2026-11-29T00:00:00.000000Z";
const SOUND: [&str; 4] = ["raw", "under-unrecorded", "under-trained", "plain"];

fn payload(name: &str) -> Vec<u8> {
    format!(
        "<html><body><p>{name}</p>{}</body></html>",
        "synthetic text of a page that does not exist. ".repeat(12)
    )
    .into_bytes()
}

fn hex_of(bytes: &[u8]) -> String {
    const_hex::encode(Sha256::digest(bytes))
}

fn blob_path(root: &Path, hex: &str, zst: bool) -> PathBuf {
    let leaf = root.join("blobs/sha256").join(&hex[..2]).join(&hex[2..4]);
    leaf.join(if zst {
        format!("{hex}.zst")
    } else {
        hex.to_owned()
    })
}

fn write(path: &Path, bytes: &[u8]) -> TestResult {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(std::fs::write(path, bytes)?)
}

fn row(db: &Connection, name: &str, extra: usize) -> TestResult {
    let page = payload(name);
    db.execute(
        "INSERT INTO blobs (digest, bytes, first_indexed_at) VALUES (?1, ?2, ?3)",
        (hex_of(&page), i64::try_from(page.len() + extra)?, AT),
    )?;
    Ok(())
}

/// The 1,024-byte trained dictionary and the content-only one row B4 freezes.
fn vector_dictionaries() -> TestResult<(Vec<u8>, Vec<u8>)> {
    let vector: Value = serde_json::from_str(VECTOR)?;
    let text = |key: &str| {
        vector["input"][key]
            .as_str()
            .ok_or(format!("no input.{key}"))
    };
    Ok((
        const_hex::decode(text("trained_dictionary_hex")?)?,
        text("dictionary")?.as_bytes().to_vec(),
    ))
}

/// A raw file, a `.zst` file under a dictionary the log does not record, one under the recorded
/// and active trained dictionary, and a frame naming none; a `blobs` row of the right length each.
fn sound() -> TestResult<(TempDir, String)> {
    let root = TempDir::new()?;
    drop(Committer::open(root.path(), &RunId::new(RUN))?);
    let (trained, content) = vector_dictionaries()?;
    let blobs = store::blob_store(root.path());
    blobs.put(RUN, &payload("raw"))?;
    blobs.activate(&blobs.store_dictionary(RUN, &content)?)?;
    blobs.put(RUN, &payload("under-unrecorded"))?;
    let dictionary = blobs.store_dictionary(RUN, &trained)?;
    blobs.activate(&dictionary)?;
    blobs.put(RUN, &payload("under-trained"))?;
    let plain = store::blob_store(root.path());
    let digest = plain.put(RUN, &payload("plain"))?.digest;
    plain.compress_raw(RUN, &digest)?;
    let db = Connection::open(root.path().join(COMMIT_LOG))?;
    for name in SOUND {
        row(&db, name, 0)?;
    }
    db.execute(
        "INSERT INTO dictionaries (digest, bytes, samples, sample_bytes, run_id, trained_at)
         VALUES (?1, ?2, 400, 409600, ?3, ?4)",
        (dictionary.hex(), i64::try_from(trained.len())?, RUN, AT),
    )?;
    db.execute(
        "INSERT INTO dictionary_activations (digest, run_id, activated_at) VALUES (?1, ?2, ?3)",
        (dictionary.hex(), RUN, AT),
    )?;
    Ok((root, dictionary.hex().to_owned()))
}

/// `sound` with one of each failure code, a digest held twice whose row records another length, a
/// staging leftover and a row with no file. Returns the leaf made unreadable, to restore.
fn damaged() -> TestResult<(TempDir, PathBuf)> {
    let (root, trained) = sound()?;
    let path = root.path();
    let blobs = store::blob_store(path);
    let db = Connection::open(path.join(COMMIT_LOG))?;
    blobs.activate(&blobs.load_dictionary(&trained)?)?;
    blobs.put(RUN, &payload("both"))?;
    write(
        &blob_path(path, &hex_of(&payload("both")), false),
        &payload("both"),
    )?;
    row(&db, "both", 1)?;
    for (name, bytes) in [
        ("dictionary-gone", "gone "),
        ("dictionary-changed", "changed "),
    ] {
        let dictionary = blobs.store_dictionary(RUN, bytes.repeat(40).as_bytes())?;
        blobs.activate(&dictionary)?;
        blobs.put(RUN, &payload(name))?;
        row(&db, name, 0)?;
        let file = blobs.dictionary_path(dictionary.hex());
        if name == "dictionary-gone" {
            std::fs::remove_file(file)?;
        } else {
            std::fs::write(file, b"other bytes")?;
        }
    }
    let frame = std::fs::read(blob_path(path, &hex_of(&payload("under-trained")), true))?;
    write(&blob_path(path, &hex_of(&payload("altered")), true), &frame)?;
    write(
        &blob_path(path, &hex_of(&payload("undecodable")), true),
        b"no frame",
    )?;
    for name in ["altered", "undecodable", "row-only"] {
        row(&db, name, 0)?;
    }
    write(&path.join("blobs/sha256/00/00/stray"), b"stray")?;
    write(&path.join("blobs/sha256/.tmp-leftover"), b"partial")?;
    let unreadable = path.join("blobs/sha256/ff/ff");
    std::fs::create_dir_all(&unreadable)?;
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000))?;
    if std::fs::read_dir(&unreadable).is_ok() {
        return Err(
            "a directory of mode 000 reads: run this test as a user file modes bind".into(),
        );
    }
    Ok((root, unreadable))
}

/// Runs `blobs verify` once per format over `store`, `scratch` read as `<store>` in the output.
fn verify(
    answers: &mut Vec<Value>,
    case: &str,
    scratch: &Path,
    store: &Path,
    extra: &[&str],
    formats: &[&str],
) -> TestResult {
    let binary = env!("CARGO_BIN_EXE_newsvault");
    let named = |text: &str| {
        text.replace(&scratch.display().to_string(), "<store>")
            .replace(binary, "<newsvault>")
    };
    for format in formats {
        let mut args = vec![
            "blobs".to_owned(),
            "verify".to_owned(),
            "--store".to_owned(),
        ];
        args.push(store.display().to_string());
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        args.extend(["--format".to_owned(), (*format).to_owned()]);
        let output = Command::new(binary)
            .args(&args)
            .stdin(Stdio::null())
            .output()?;
        answers.push(json!({
            "case": case,
            "args": args.iter().map(|arg| named(arg)).collect::<Vec<_>>(),
            "exit": output.status.code(),
            "stdout": named(&String::from_utf8(output.stdout)?),
            "stderr": named(&String::from_utf8(output.stderr)?),
        }));
    }
    Ok(())
}

fn answers() -> TestResult<Vec<Value>> {
    const BOTH: &[&str] = &["json", "human"];
    const JSON: &[&str] = &["json"];
    let (whole, _) = sound()?;
    let (damaged, unreadable) = damaged()?;
    let empty = TempDir::new()?;
    let absent = empty.path().join("absent");
    let (no_log, _) = sound()?;
    std::fs::remove_file(no_log.path().join(COMMIT_LOG))?;
    let (version_99, _) = sound()?;
    Connection::open(version_99.path().join(COMMIT_LOG))?.pragma_update(
        None,
        "user_version",
        99,
    )?;
    let no_database = TempDir::new()?;
    std::fs::write(no_database.path().join(COMMIT_LOG), b"no database")?;
    let (no_blobs, _) = sound()?;
    Connection::open(no_blobs.path().join(COMMIT_LOG))?.execute("DROP TABLE blobs", [])?;
    let cases: [Case; 9] = [
        ("sound", &whole, whole.path(), &[], BOTH),
        ("damaged", &damaged, damaged.path(), &[], BOTH),
        (
            "damaged_limit_2",
            &damaged,
            damaged.path(),
            &["--limit", "2"],
            JSON,
        ),
        ("empty", &empty, empty.path(), &[], BOTH),
        ("no_log", &no_log, no_log.path(), &[], JSON),
        ("absent", &empty, &absent, &[], BOTH),
        ("version_99", &version_99, version_99.path(), &[], JSON),
        ("no_database", &no_database, no_database.path(), &[], JSON),
        ("no_blobs_table", &no_blobs, no_blobs.path(), &[], JSON),
    ];
    let mut answers = Vec::new();
    let ran = cases
        .iter()
        .try_for_each(|(case, scratch, store, extra, formats)| {
            verify(&mut answers, case, scratch.path(), store, extra, formats)
        });
    std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o755))?;
    ran?;
    Ok(answers)
}

#[test]
fn blobs_verify_prints_the_recorded_bytes_for_each_case() -> TestResult {
    let expected: Value = serde_json::from_str(EXPECTED)?;
    let actual = Value::Array(answers()?);
    if actual != expected {
        return Err(format!(
            "blobs verify differs from fixtures/blobs_verify/expected.json; it printed:\n{}",
            serde_json::to_string_pretty(&actual)?
        )
        .into());
    }
    Ok(())
}
