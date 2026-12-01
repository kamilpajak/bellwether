//! `filingvault blobs pack`: the blobs a copy of `filings.sqlite3` names that no pack of the
//! backup folder holds, as one tar of store-relative paths and its manifest, through
//! `vault_core::pack` (architecture.md section 12.2, "Backup"). The caller states what the
//! folder holds; nothing here reads it. Exit 1 is a dry run with members to pack, 8 a folder
//! or store that is not whole: a lost or unrecorded pack, or a blob the store could not give.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use vault_core::blobs::BlobStore;
use vault_core::pack::{self, Folder, FolderError};
use vault_core::BlobError;

use crate::error::FilingsError;
use crate::store::{BLOBS, SCHEMA_VERSION, WRITE_POLICY};

pub const PACK_SCHEMA: &str = "filingvault.blobs.pack/1";
pub const ANSWER_IS_NO: u8 = 1;
pub const INCOMPLETE: u8 = 8;
const BLOB: &str = "blob";

#[derive(Debug, Clone)]
pub struct Ask {
    pub store: PathBuf,
    /// The log whose rows are packed: the backup's snapshot, or a restored copy.
    pub log: PathBuf,
    /// `<pack file name> <bytes> <sha256>` per line: every pack the folder holds.
    pub have: PathBuf,
    /// A directory of the folder's manifests, each under its own file name.
    pub manifests: PathBuf,
    /// The tar to write; `None` plans and writes nothing.
    pub out: Option<PathBuf>,
}

fn of_folder(failure: FolderError) -> FilingsError {
    match failure {
        FolderError::InputAbsent { path, .. } => FilingsError::Absent(path),
        FolderError::OutputExists(path) => FilingsError::OutputExists(path),
        FolderError::Unreadable { file, line, .. } => FilingsError::Unparseable {
            what: file.display().to_string(),
            why: format!("line {line} is not `<pack> <bytes> <sha256>`"),
        },
        FolderError::Io(why) => FilingsError::Io(why),
    }
}

/// The `blob <digest>` lines of the log's `blobs` rows, in digest order. A log of another
/// version is refused, as every reader of this store refuses it.
fn named_by(log: &Path) -> Result<Vec<String>, FilingsError> {
    if !log.is_file() {
        return Err(FilingsError::Absent(log.to_path_buf()));
    }
    let db = vault_core::sqlite::read_only(log)?;
    let found: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if found != SCHEMA_VERSION {
        return Err(FilingsError::SchemaMismatch {
            path: log.to_path_buf(),
            found,
            expected: SCHEMA_VERSION,
        });
    }
    let mut rows = db.prepare("SELECT digest FROM blobs ORDER BY digest")?;
    let mut rows = rows.query([])?;
    let mut lines = Vec::new();
    while let Some(row) = rows.next()? {
        lines.push(format!("{BLOB} {}", row.get::<_, String>(0)?));
    }
    Ok(lines)
}

fn digest_of(line: &str) -> &str {
    line.strip_prefix(BLOB)
        .and_then(|rest| rest.strip_prefix(' '))
        .unwrap_or_default()
}

/// One member the store could not give: absent, or not reading back to its digest.
fn left_out(hex: &str, failure: &BlobError) -> Value {
    let reason = match failure {
        BlobError::BlobAbsent { .. } | BlobError::DictionaryAbsent { .. } => "absent",
        _ => "digest_mismatch",
    };
    json!({"kind": BLOB, "digest": hex, "reason": reason, "message": failure.to_string()})
}

/// The members appended and those left out; the caller removes a partial pack on an error.
fn write(
    blobs: &BlobStore,
    tar: &mut pack::Writer,
    pending: &[&str],
) -> Result<Vec<Value>, FilingsError> {
    let mut not_packed = Vec::new();
    for line in pending {
        let hex = digest_of(line);
        let stored = blobs
            .named(hex)
            .ok_or_else(|| BlobError::BlobAbsent {
                digest: hex.to_owned(),
            })
            .and_then(|digest| blobs.stored_file(&digest));
        match stored {
            Ok(file) => {
                tar.append(&file.path, &file.bytes).map_err(of_folder)?;
                tar.entry((*line).to_owned());
            }
            Err(failure @ (BlobError::Io(_) | BlobError::BlobStray { .. })) => {
                return Err(failure.into())
            }
            Err(failure) => not_packed.push(left_out(hex, &failure)),
        }
    }
    Ok(not_packed)
}

/// Plans from the log, the listing and the manifests; with `out`, writes the tar and then its
/// manifest beside it. With no member left neither file is written.
pub fn run(ask: &Ask) -> Result<(Value, u8), FilingsError> {
    let Folder {
        held,
        lost,
        unrecorded,
    } = pack::folder(&ask.have, &ask.manifests, &[BLOB]).map_err(of_folder)?;
    let named = named_by(&ask.log)?;
    let pending: Vec<&str> = named
        .iter()
        .map(String::as_str)
        .filter(|line| !held.contains(*line))
        .collect();
    let (mut pack_name, mut bytes, mut packed, mut not_packed) = (None, 0, pending.len(), vec![]);
    if let Some(out) = ask.out.as_ref().filter(|_| !pending.is_empty()) {
        let blobs = BlobStore::new(ask.store.join(BLOBS), WRITE_POLICY);
        let mut tar = pack::Writer::create(out, &ask.store).map_err(of_folder)?;
        let written = match write(&blobs, &mut tar, &pending) {
            Ok(left) => tar.finish(out).map_err(of_folder).map(|done| (left, done)),
            Err(failure) => Err(failure),
        };
        let (left, (length, members)) = match written {
            Ok(written) => written,
            Err(failure) => {
                pack::remove_partial(out);
                return Err(failure);
            }
        };
        if members > 0 {
            pack_name = out
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
        }
        (bytes, packed, not_packed) = (length, members, left);
    } else if ask.out.is_none() {
        not_packed = pending
            .iter()
            .map(|line| json!({"kind": BLOB, "digest": digest_of(line), "reason": "dry_run", "message": ""}))
            .collect();
    }
    let dry_run = ask.out.is_none();
    let exit = if dry_run && !pending.is_empty() {
        ANSWER_IS_NO
    } else if lost.is_empty() && unrecorded.is_empty() && not_packed.is_empty() {
        0
    } else {
        INCOMPLETE
    };
    let report = json!({
        "schema": PACK_SCHEMA,
        "store": ask.store.display().to_string(),
        "log": ask.log.display().to_string(),
        "named": named.len(),
        "held": named.len() - pending.len(),
        "packed": packed,
        "pack": pack_name,
        "pack_bytes": bytes,
        "lost": lost,
        "unrecorded": unrecorded,
        "not_packed": not_packed,
        "dry_run": dry_run,
        "changed": packed > 0 && !dry_run,
    });
    Ok((report, exit))
}
