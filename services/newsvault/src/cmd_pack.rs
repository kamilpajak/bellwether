//! `newsvault blobs pack`: the blobs and dictionaries a commit log names that no pack of the
//! backup holds, as one tar of store-relative paths and its manifest (architecture.md section
//! 10, N1, "Packs"). The caller states what the backup folder holds; nothing here reads it. The
//! folder's judging and the tar's writing are `vault_core::pack`'s since section 12.8 step 17.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use vault_core::blobs::BlobStore;
use vault_core::pack::{self, Folder, FolderError};
use vault_core::BlobError;

use crate::store::{self, StoreError};

pub const SCHEMA: &str = "newsvault.blobs.pack/1";
const DICTIONARY: &str = "dictionary";
const BLOB: &str = "blob";
const ABSENT: &str = "absent";
const DIGEST_MISMATCH: &str = "digest_mismatch";
const DRY_RUN: &str = "dry_run";

#[derive(Debug, Clone)]
pub struct Ask {
    pub store: PathBuf,
    /// The commit log whose rows are packed: the backup's snapshot, or a restored copy.
    pub log: PathBuf,
    /// `<pack file name> <bytes> <sha256>` per line: every pack the folder holds.
    pub have: PathBuf,
    /// A directory of the folder's manifests, each under its own file name.
    pub manifests: PathBuf,
    /// The tar to write; `None` plans and writes nothing.
    pub out: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub schema: &'static str,
    pub store: String,
    pub log: String,
    /// The blobs and dictionaries the log names.
    pub named: u64,
    /// Of `named`, those in a pack the folder holds at its manifest's length and sha256.
    pub held: u64,
    /// Members written, or the ones a dry run would write: `named - held`, plus a dictionary a
    /// packed blob names that the log does not.
    pub packed: u64,
    /// The file written; `null` when nothing was left to pack, and in a dry run.
    pub pack: Option<String>,
    pub pack_bytes: u64,
    /// The packs of manifests that do not count: the pack absent, of another length or sha256,
    /// or the manifest's text not a whole manifest of that pack.
    pub lost: Vec<String>,
    /// Packs no manifest names.
    pub unrecorded: Vec<String>,
    /// The members the log names that no pack that counts holds when the run ends: in a dry
    /// run every one still to pack, else those the store could not give.
    pub not_packed: Vec<NotPacked>,
    pub dry_run: bool,
    pub changed: bool,
}

impl Report {
    /// Every manifest has its pack, every pack its manifest, and the store gave every member.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.lost.is_empty() && self.unrecorded.is_empty() && self.not_packed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotPacked {
    /// `dictionary` or `blob`.
    pub kind: &'static str,
    pub digest: String,
    /// `dry_run`: nothing was read. `absent`: the member's file, or the dictionary its `.zst`
    /// file names, is not in the store. `digest_mismatch`: one of the two is there and does
    /// not read back to its digest.
    pub reason: &'static str,
    /// The failed read in the store's words, for stderr; empty in a dry run.
    #[serde(skip)]
    pub message: String,
}

impl NotPacked {
    fn of(line: &str, reason: &'static str, message: String) -> Self {
        let (kind, digest) = line.split_once(' ').unwrap_or_default();
        Self {
            kind: if kind == DICTIONARY { DICTIONARY } else { BLOB },
            digest: digest.to_owned(),
            reason,
            message,
        }
    }

    /// The section 5.1 registry code of the stderr line that names this member.
    #[must_use]
    pub fn code(&self) -> &'static str {
        if self.reason == ABSENT {
            "input_absent"
        } else {
            "input_unparseable"
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error("no {what} at {}", .path.display())]
    InputAbsent { what: &'static str, path: PathBuf },
    #[error("{} exists, and a pack never replaces a file", .0.display())]
    OutputExists(PathBuf),
    #[error("line {line} of {} is not a {expected} line: {text:?}", .file.display())]
    Unreadable {
        file: PathBuf,
        line: usize,
        expected: &'static str,
        text: String,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl From<BlobError> for PackError {
    fn from(failure: BlobError) -> Self {
        Self::Store(failure.into())
    }
}

impl PackError {
    /// The section 5.1 registry code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InputAbsent { .. } => "input_absent",
            Self::OutputExists(_) => "invalid_argument",
            Self::Unreadable { .. } => "input_unparseable",
            Self::Store(StoreError::SchemaVersion { .. } | StoreError::ShapeDiffers { .. }) => {
                "input_schema_mismatch"
            }
            Self::Store(_) | Self::Sqlite(_) | Self::Io(_) => "io_failed",
        }
    }

    #[must_use]
    pub const fn exit(&self) -> u8 {
        match self.code().as_bytes() {
            b"input_absent" => 4,
            _ => 2,
        }
    }
}

impl From<FolderError> for PackError {
    fn from(failure: FolderError) -> Self {
        match failure {
            FolderError::InputAbsent { what, path } => Self::InputAbsent { what, path },
            FolderError::OutputExists(path) => Self::OutputExists(path),
            FolderError::Unreadable {
                file,
                line,
                expected,
                text,
            } => Self::Unreadable {
                file,
                line,
                expected,
                text,
            },
            FolderError::Io(failure) => Self::Io(failure),
        }
    }
}

/// `dictionary <digest>` then `blob <digest>` lines, each kind in digest order; no dictionary
/// line from a log below user_version 16 (`store::holds_dictionary_tables`).
fn named_by(log: &Path) -> Result<Vec<String>, PackError> {
    if !log.is_file() {
        return Err(PackError::InputAbsent {
            what: "commit log",
            path: log.to_path_buf(),
        });
    }
    let db = vault_core::sqlite::read_only(log)?;
    let mut lines = Vec::new();
    let kinds = [(DICTIONARY, "dictionaries"), (BLOB, "blobs")];
    let skipped = usize::from(!store::holds_dictionary_tables(&db)?);
    for (kind, table) in kinds.into_iter().skip(skipped) {
        let mut rows = db.prepare(&format!("SELECT digest FROM {table} ORDER BY digest"))?;
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            lines.push(format!("{kind} {}", row.get::<_, String>(0)?));
        }
    }
    Ok(lines)
}

/// Plans from the log, the listing and the manifests; with `out`, writes the tar and then its
/// manifest beside it. A manifest that is not whole loses its pack and refuses nothing. A member
/// that is not in the store, or does not read back to its digest, is left out and named in
/// `not_packed`; with no member left neither file is written.
pub fn run(ask: &Ask) -> Result<Report, PackError> {
    let Folder {
        held,
        lost,
        unrecorded,
    } = pack::folder(&ask.have, &ask.manifests, &[DICTIONARY, BLOB])?;
    let named = named_by(&ask.log)?;
    let pending: Vec<&str> = named
        .iter()
        .map(String::as_str)
        .filter(|line| !held.contains(*line))
        .collect();
    let count = |lines: usize| u64::try_from(lines).unwrap_or(u64::MAX);
    let mut report = Report {
        schema: SCHEMA,
        store: ask.store.display().to_string(),
        log: ask.log.display().to_string(),
        named: count(named.len()),
        held: count(named.len() - pending.len()),
        packed: count(pending.len()),
        pack: None,
        pack_bytes: 0,
        lost,
        unrecorded,
        not_packed: Vec::new(),
        dry_run: ask.out.is_none(),
        changed: false,
    };
    let Some(out) = ask.out.as_ref().filter(|_| !pending.is_empty()) else {
        if report.dry_run {
            let unread = |line: &&str| NotPacked::of(line, DRY_RUN, String::new());
            report.not_packed = pending.iter().map(unread).collect();
        }
        return Ok(report);
    };
    let writer = pack::Writer::create(out, &ask.store)?;
    match write(ask, writer, out, &pending, &held) {
        Ok((bytes, members, not_packed)) => {
            if members > 0 {
                report.pack = out.file_name().map(|name| name.to_string_lossy().into());
            }
            report.pack_bytes = bytes;
            report.packed = count(members);
            report.not_packed = not_packed;
            report.changed = members > 0;
            Ok(report)
        }
        Err(failure) => {
            pack::remove_partial(out);
            Err(failure)
        }
    }
}

/// The store's refusal of one member as `not_packed` carries it; any other failure ends the run.
fn left_out(line: &str, failure: PackError) -> Result<NotPacked, PackError> {
    let reason = match &failure {
        PackError::Store(StoreError::BlobAbsent { .. } | StoreError::DictionaryAbsent { .. }) => {
            ABSENT
        }
        PackError::Store(
            StoreError::BlobAltered { .. }
            | StoreError::BlobUndecodable { .. }
            | StoreError::DictionaryAltered { .. },
        ) => DIGEST_MISMATCH,
        _ => return Err(failure),
    };
    Ok(NotPacked::of(line, reason, failure.to_string()))
}

/// Every member the store gives, then [`pack::Writer::finish`]: `(bytes, members, the members
/// left out)`. No member: neither file.
fn write(
    ask: &Ask,
    mut tar: pack::Writer,
    out: &Path,
    pending: &[&str],
    held: &HashSet<String>,
) -> Result<(u64, usize, Vec<NotPacked>), PackError> {
    let blobs = store::blob_store(&ask.store);
    let mut dictionaries: BTreeSet<String> = BTreeSet::new();
    let mut not_packed = Vec::new();
    for line in pending {
        let (kind, hex) = line.split_once(' ').unwrap_or_default();
        let appended = if kind == DICTIONARY {
            append_dictionary(&mut tar, &blobs, hex).map(|()| {
                dictionaries.insert((*line).to_owned());
            })
        } else {
            append_blob(&mut tar, &blobs, hex, held, &mut dictionaries).map(|dictionary| {
                if let Some(dictionary) = dictionary {
                    tar.entry(dictionary);
                }
            })
        };
        match appended {
            Ok(()) => tar.entry((*line).to_owned()),
            Err(failure) => not_packed.push(left_out(line, failure)?),
        }
    }
    let (bytes, members) = tar.finish(out)?;
    Ok((bytes, members, not_packed))
}

/// One blob's file, after the dictionary it names when no pack holds that: the dictionary's
/// entry line when it was appended here.
fn append_blob(
    tar: &mut pack::Writer,
    blobs: &BlobStore,
    hex: &str,
    held: &HashSet<String>,
    dictionaries: &mut BTreeSet<String>,
) -> Result<Option<String>, PackError> {
    let absent = || StoreError::BlobAbsent {
        digest: hex.to_owned(),
    };
    let stored = blobs.stored_file(&blobs.named(hex).ok_or_else(absent)?)?;
    let needed = stored
        .dictionary
        .as_ref()
        .map(|needed| (needed, format!("{DICTIONARY} {needed}")))
        .filter(|(_, line)| !held.contains(line) && !dictionaries.contains(line));
    let mut appended = None;
    if let Some((needed, line)) = needed {
        append_dictionary(tar, blobs, needed)?;
        dictionaries.insert(line.clone());
        appended = Some(line);
    }
    tar.append(&stored.path, &stored.bytes)?;
    Ok(appended)
}

fn append_dictionary(
    tar: &mut pack::Writer,
    blobs: &BlobStore,
    hex: &str,
) -> Result<(), PackError> {
    let dictionary = blobs.load_dictionary(hex)?;
    Ok(tar.append(&blobs.dictionary_path(hex), dictionary.bytes())?)
}
