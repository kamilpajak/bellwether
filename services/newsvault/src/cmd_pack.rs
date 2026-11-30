//! `newsvault blobs pack`: the blobs and dictionaries a commit log names that no pack of the
//! backup holds, as one tar of store-relative paths and its manifest (architecture.md section
//! 10, N1, "Packs"). The caller states what the backup folder holds; nothing here reads it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest as _, Sha256};
use vault_core::blobs::BlobStore;
use vault_core::BlobError;

use crate::store::{self, StoreError};

pub const SCHEMA: &str = "newsvault.blobs.pack/1";
/// A manifest is named by its pack's file name plus this.
pub const MANIFEST_SUFFIX: &str = ".manifest";
const PACK: &str = "pack";
const DICTIONARY: &str = "dictionary";
const BLOB: &str = "blob";
const END: &str = "end";
const ABSENT: &str = "absent";
const DIGEST_MISMATCH: &str = "digest_mismatch";
const DRY_RUN: &str = "dry_run";
const MEMBER_MODE: u32 = 0o644;
const HASH_CHUNK: usize = 1 << 16;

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

/// A pack as the folder or a manifest states it: its length and its sha256.
type Stated = (u64, String);

fn text_of(path: &Path, what: &'static str) -> Result<String, PackError> {
    match fs::read_to_string(path) {
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
            Err(PackError::InputAbsent {
                what,
                path: path.to_path_buf(),
            })
        }
        read => Ok(read?),
    }
}

fn packs_held(path: &Path) -> Result<BTreeMap<String, Stated>, PackError> {
    let mut held = BTreeMap::new();
    for (index, line) in text_of(path, "pack listing")?.lines().enumerate() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            [name, bytes, digest] if bytes.parse::<u64>().is_ok() => held.insert(
                (*name).to_owned(),
                (bytes.parse().unwrap_or_default(), (*digest).to_owned()),
            ),
            _ => {
                return Err(PackError::Unreadable {
                    file: path.to_path_buf(),
                    line: index + 1,
                    expected: "`<pack> <bytes> <sha256>`",
                    text: line.to_owned(),
                })
            }
        };
    }
    Ok(held)
}

/// `pack <name> <bytes> <sha256>`, the entry lines, `end <entries>`: what the manifest states of
/// its pack, and its entries. `None` for any other text.
fn manifest_in<'text>(pack: &str, text: &'text str) -> Option<(Stated, Vec<&'text str>)> {
    let mut lines = text.lines();
    let first: Vec<&str> = lines.next()?.split(' ').collect();
    let last: Vec<&str> = lines.next_back()?.split(' ').collect();
    let entries: Vec<&str> = lines.collect();
    let whole = entries.iter().all(
        |line| matches!(line.split_once(' '), Some((DICTIONARY | BLOB, hex)) if !hex.contains(' ')),
    );
    match (first.as_slice(), last.as_slice()) {
        ([PACK, name, bytes, digest], [END, count])
            if *name == pack && whole && count.parse() == Ok(entries.len()) =>
        {
            Some(((bytes.parse().ok()?, (*digest).to_owned()), entries))
        }
        _ => None,
    }
}

/// Each file of the directory by the pack its name states, with its text when that is UTF-8.
fn manifests_in(dir: &Path) -> Result<BTreeMap<String, Option<String>>, PackError> {
    let listed = match fs::read_dir(dir) {
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
            return Err(PackError::InputAbsent {
                what: "manifest directory",
                path: dir.to_path_buf(),
            })
        }
        listed => listed?,
    };
    let mut found = BTreeMap::new();
    for entry in listed {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let pack = name.strip_suffix(MANIFEST_SUFFIX).unwrap_or(&name);
        found.insert(
            pack.to_owned(),
            String::from_utf8(fs::read(entry.path())?).ok(),
        );
    }
    Ok(found)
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
    let have = packs_held(&ask.have)?;
    let manifests = manifests_in(&ask.manifests)?;
    let named = named_by(&ask.log)?;
    let mut held: HashSet<&str> = HashSet::new();
    let mut lost = Vec::new();
    for (pack, text) in &manifests {
        match text.as_deref().and_then(|text| manifest_in(pack, text)) {
            Some((stated, entries)) if have.get(pack) == Some(&stated) => held.extend(entries),
            _ => lost.push(pack.clone()),
        }
    }
    let unrecorded = have
        .keys()
        .filter(|pack| !manifests.contains_key(*pack))
        .cloned()
        .collect();
    let pending: Vec<&str> = named
        .iter()
        .map(String::as_str)
        .filter(|line| !held.contains(line))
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
    let manifest = manifest_of(out);
    for path in [out, &manifest] {
        if fs::symlink_metadata(path).is_ok() {
            return Err(PackError::OutputExists(path.clone()));
        }
    }
    match write(ask, out, &manifest, &pending, &held) {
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
            for path in [out, &manifest] {
                #[allow(
                    clippy::let_underscore_must_use,
                    reason = "the write's own failure is the one reported, and the caller's work \
                              directory is removed with whatever is left in it"
                )]
                let _ = fs::remove_file(path);
            }
            Err(failure)
        }
    }
}

fn manifest_of(pack: &Path) -> PathBuf {
    let mut name = pack.as_os_str().to_owned();
    name.push(MANIFEST_SUFFIX);
    PathBuf::from(name)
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

/// The tar of every member the store gives, fsynced, then the manifest that states its length
/// and sha256: `(bytes, members, the members left out)`. No member: neither file.
fn write(
    ask: &Ask,
    out: &Path,
    manifest: &Path,
    pending: &[&str],
    held: &HashSet<&str>,
) -> Result<(u64, usize, Vec<NotPacked>), PackError> {
    let blobs = store::blob_store(&ask.store);
    let mut tar = tar::Builder::new(File::create_new(out)?);
    let mut entries: Vec<String> = Vec::new();
    let mut dictionaries: BTreeSet<String> = BTreeSet::new();
    let mut not_packed = Vec::new();
    for line in pending {
        let (kind, hex) = line.split_once(' ').unwrap_or_default();
        let appended = if kind == DICTIONARY {
            append_dictionary(&mut tar, ask, &blobs, hex).map(|()| {
                dictionaries.insert((*line).to_owned());
            })
        } else {
            append_blob(&mut tar, ask, &blobs, hex, held, &mut dictionaries).map(|dictionary| {
                entries.extend(dictionary);
            })
        };
        match appended {
            Ok(()) => entries.push((*line).to_owned()),
            Err(failure) => not_packed.push(left_out(line, failure)?),
        }
    }
    let file = tar.into_inner()?;
    if entries.is_empty() {
        fs::remove_file(out)?;
        return Ok((0, 0, not_packed));
    }
    file.sync_all()?;
    let bytes = file.metadata()?.len();
    let (mut digest, mut read, mut chunk) = (Sha256::new(), File::open(out)?, [0; HASH_CHUNK]);
    loop {
        match read.read(&mut chunk)? {
            0 => break,
            filled => digest.update(chunk.get(..filled).unwrap_or_default()),
        }
    }
    let name = out.file_name().unwrap_or_default().to_string_lossy();
    let digest = const_hex::encode(digest.finalize());
    let mut text = format!("{PACK} {name} {bytes} {digest}\n");
    for entry in &entries {
        text.push_str(entry);
        text.push('\n');
    }
    text.push_str(&format!("{END} {}\n", entries.len()));
    let mut written = File::create_new(manifest)?;
    written.write_all(text.as_bytes())?;
    written.sync_all()?;
    Ok((bytes, entries.len(), not_packed))
}

/// One blob's file, after the dictionary it names when no pack holds that: the dictionary's
/// entry line when it was appended here.
fn append_blob(
    tar: &mut tar::Builder<File>,
    ask: &Ask,
    blobs: &BlobStore,
    hex: &str,
    held: &HashSet<&str>,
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
        .filter(|(_, line)| !held.contains(line.as_str()) && !dictionaries.contains(line));
    let mut appended = None;
    if let Some((needed, line)) = needed {
        append_dictionary(tar, ask, blobs, needed)?;
        dictionaries.insert(line.clone());
        appended = Some(line);
    }
    append(tar, ask, &stored.path, &stored.bytes)?;
    Ok(appended)
}

fn append_dictionary(
    tar: &mut tar::Builder<File>,
    ask: &Ask,
    blobs: &BlobStore,
    hex: &str,
) -> Result<(), PackError> {
    let dictionary = blobs.load_dictionary(hex)?;
    append(tar, ask, &blobs.dictionary_path(hex), dictionary.bytes())
}

/// One member under its path relative to the store, so a pack unpacks into a store directory.
fn append(
    tar: &mut tar::Builder<File>,
    ask: &Ask,
    path: &Path,
    bytes: &[u8],
) -> Result<(), PackError> {
    let member = path
        .strip_prefix(&ask.store)
        .map_err(std::io::Error::other)?;
    let mut header = tar::Header::new_ustar();
    header.set_size(u64::try_from(bytes.len()).map_err(std::io::Error::other)?);
    header.set_mode(MEMBER_MODE);
    tar.append_data(&mut header, member, bytes)?;
    Ok(())
}
