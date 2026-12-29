//! `marketvault blobs pack`: the blobs a copy of `market.sqlite3` names that no pack of the
//! backup folder holds, as one tar of store-relative paths and its manifest (architecture.md
//! section 13.6). The run and its exit rule are `vault_core::pack::pack_blobs`; here are which
//! blobs this store's log names, its error codes and the report. A pack holds vendor bodies as
//! the store holds them; the report holds digests, counts and reasons (section 13.5).

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use vault_core::blobs::BlobStore;
use vault_core::pack::{self, FolderError, PackError, BLOB};

use crate::error::MarketError;
use crate::store::{self, BLOBS, WRITE_POLICY};

pub const PACK_SCHEMA: &str = "marketvault.blobs.pack/1";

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

fn of_folder(failure: FolderError) -> MarketError {
    match failure {
        FolderError::InputAbsent { path, .. } => MarketError::Absent(path),
        FolderError::OutputExists(path) => MarketError::OutputExists(path),
        FolderError::Unreadable { file, line, .. } => MarketError::Unparseable {
            what: file.display().to_string(),
            why: format!("line {line} is not `<pack> <bytes> <sha256>`"),
        },
        FolderError::Io(why) => MarketError::Io(why),
    }
}

fn of_pack(failure: PackError) -> MarketError {
    match failure {
        PackError::Folder(failure) => of_folder(failure),
        PackError::Blob(failure) => failure.into(),
    }
}

/// The `blob <digest>` lines of the log's `blobs` rows, in digest order. A log of another
/// version is refused, as every reader of this store refuses it.
fn named_by(log: &Path) -> Result<Vec<String>, MarketError> {
    let db = store::open_log(log)?;
    let mut rows = db.prepare("SELECT digest FROM blobs ORDER BY digest")?;
    let mut rows = rows.query([])?;
    let mut lines = Vec::new();
    while let Some(row) = rows.next()? {
        lines.push(format!("{BLOB} {}", row.get::<_, String>(0)?));
    }
    Ok(lines)
}

/// Plans from the listing, the manifests and the log, in that order; with `out`, packs.
pub fn run(ask: &Ask) -> Result<(Value, u8), MarketError> {
    let folder = pack::folder(&ask.have, &ask.manifests, &[BLOB]).map_err(of_folder)?;
    let named = named_by(&ask.log)?;
    let blobs = BlobStore::new(ask.store.join(BLOBS), WRITE_POLICY);
    let done = pack::pack_blobs(&blobs, &ask.store, folder, &named, ask.out.as_deref())
        .map_err(of_pack)?;
    let not_packed: Vec<Value> = done
        .not_packed
        .iter()
        .map(|left| {
            json!({"kind": BLOB, "digest": left.digest, "reason": left.reason, "message": left.message})
        })
        .collect();
    let report = json!({
        "schema": PACK_SCHEMA,
        "store": ask.store.display().to_string(),
        "log": ask.log.display().to_string(),
        "named": done.named,
        "held": done.held,
        "packed": done.packed,
        "pack": done.pack,
        "pack_bytes": done.pack_bytes,
        "lost": done.lost,
        "unrecorded": done.unrecorded,
        "not_packed": not_packed,
        "dry_run": done.dry_run,
        "changed": done.packed > 0 && !done.dry_run,
    });
    Ok((report, done.exit()))
}
