//! What a store's `blobs pack` needs whatever it stores: the backup folder as its caller states
//! it (each pack's length and sha256, and the manifests), and one tar of store-relative members
//! with the manifest written after it (architecture.md section 10, N1, "Packs"). Which members a
//! log names stays with the store's own command; one that packs blobs alone hands [`pack_blobs`]
//! their entry lines.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::blobs::BlobStore;
use crate::BlobError;

/// A manifest is named by its pack's file name plus this.
pub const MANIFEST_SUFFIX: &str = ".manifest";
/// The kind of a blob file's entry line: `blob <digest>`.
pub const BLOB: &str = "blob";
const DRY_RUN: &str = "dry_run";
const ABSENT: &str = "absent";
const DIGEST_MISMATCH: &str = "digest_mismatch";
const ANSWER_IS_NO: u8 = 1;
const INCOMPLETE: u8 = 8;
const PACK: &str = "pack";
const END: &str = "end";
const MEMBER_MODE: u32 = 0o644;
const HASH_CHUNK: usize = 1 << 16;

#[derive(Debug, thiserror::Error)]
pub enum FolderError {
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
    Io(#[from] std::io::Error),
}

/// A pack as the folder or a manifest states it: its length and its sha256.
pub type Stated = (u64, String);

/// What the folder holds, judged: the entry lines of every manifest whose pack is there at the
/// stated length and sha256, the packs of the others, and the packs no manifest names.
#[derive(Debug, Default)]
pub struct Folder {
    pub held: HashSet<String>,
    pub lost: Vec<String>,
    pub unrecorded: Vec<String>,
}

fn text_of(path: &Path, what: &'static str) -> Result<String, FolderError> {
    match fs::read_to_string(path) {
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
            Err(FolderError::InputAbsent {
                what,
                path: path.to_path_buf(),
            })
        }
        read => Ok(read?),
    }
}

fn packs_held(path: &Path) -> Result<BTreeMap<String, Stated>, FolderError> {
    let mut held = BTreeMap::new();
    for (index, line) in text_of(path, "pack listing")?.lines().enumerate() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            [name, bytes, digest] if bytes.parse::<u64>().is_ok() => held.insert(
                (*name).to_owned(),
                (bytes.parse().unwrap_or_default(), (*digest).to_owned()),
            ),
            _ => {
                return Err(FolderError::Unreadable {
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
/// its pack, and its entries, each `<kind> <digest>` with a kind of `kinds`. `None` for any
/// other text.
fn manifest_in<'text>(
    pack: &str,
    text: &'text str,
    kinds: &[&str],
) -> Option<(Stated, Vec<&'text str>)> {
    let mut lines = text.lines();
    let first: Vec<&str> = lines.next()?.split(' ').collect();
    let last: Vec<&str> = lines.next_back()?.split(' ').collect();
    let entries: Vec<&str> = lines.collect();
    let whole = entries.iter().all(|line| {
        matches!(line.split_once(' '), Some((kind, hex)) if kinds.contains(&kind) && !hex.contains(' '))
    });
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
fn manifests_in(dir: &Path) -> Result<BTreeMap<String, Option<String>>, FolderError> {
    let listed = match fs::read_dir(dir) {
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {
            return Err(FolderError::InputAbsent {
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

/// The folder as `have` (`<pack file name> <bytes> <sha256>` per line) and `manifests` (a
/// directory of its manifests) state it. A manifest that is not whole loses its pack and refuses
/// nothing.
pub fn folder(have: &Path, manifests: &Path, kinds: &[&str]) -> Result<Folder, FolderError> {
    let have = packs_held(have)?;
    let manifests = manifests_in(manifests)?;
    let mut judged = Folder::default();
    for (pack, text) in &manifests {
        match text
            .as_deref()
            .and_then(|text| manifest_in(pack, text, kinds))
        {
            Some((stated, entries)) if have.get(pack) == Some(&stated) => {
                judged.held.extend(entries.into_iter().map(str::to_owned))
            }
            _ => judged.lost.push(pack.clone()),
        }
    }
    judged.unrecorded = have
        .keys()
        .filter(|pack| !manifests.contains_key(*pack))
        .cloned()
        .collect();
    Ok(judged)
}

#[must_use]
pub fn manifest_of(pack: &Path) -> PathBuf {
    let mut name = pack.as_os_str().to_owned();
    name.push(MANIFEST_SUFFIX);
    PathBuf::from(name)
}

/// The tar being written, and the entry lines its manifest will state.
pub struct Writer {
    tar: tar::Builder<File>,
    store: PathBuf,
    entries: Vec<String>,
}

impl Writer {
    /// Refuses a pack or a manifest that exists: a pack never replaces a file.
    pub fn create(out: &Path, store: &Path) -> Result<Self, FolderError> {
        for path in [out.to_path_buf(), manifest_of(out)] {
            if fs::symlink_metadata(&path).is_ok() {
                return Err(FolderError::OutputExists(path));
            }
        }
        Ok(Self {
            tar: tar::Builder::new(File::create_new(out)?),
            store: store.to_path_buf(),
            entries: Vec::new(),
        })
    }

    /// One member under its path relative to the store, so a pack unpacks into a store
    /// directory.
    pub fn append(&mut self, path: &Path, bytes: &[u8]) -> Result<(), FolderError> {
        let member = path
            .strip_prefix(&self.store)
            .map_err(std::io::Error::other)?;
        let mut header = tar::Header::new_ustar();
        header.set_size(u64::try_from(bytes.len()).map_err(std::io::Error::other)?);
        header.set_mode(MEMBER_MODE);
        self.tar.append_data(&mut header, member, bytes)?;
        Ok(())
    }

    /// The manifest's line for what was just appended.
    pub fn entry(&mut self, line: String) {
        self.entries.push(line);
    }

    /// The tar fsynced, then the manifest that states its length and sha256: `(bytes, entries)`.
    /// No entry: neither file, and `(0, 0)`.
    pub fn finish(self, out: &Path) -> Result<(u64, usize), FolderError> {
        let file = self.tar.into_inner()?;
        if self.entries.is_empty() {
            fs::remove_file(out)?;
            return Ok((0, 0));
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
        for entry in &self.entries {
            text.push_str(entry);
            text.push('\n');
        }
        text.push_str(&format!("{END} {}\n", self.entries.len()));
        let mut written = File::create_new(manifest_of(out))?;
        written.write_all(text.as_bytes())?;
        written.sync_all()?;
        Ok((bytes, self.entries.len()))
    }
}

/// Removes what a failed write left of the pack and its manifest; the failure is the caller's
/// to report.
pub fn remove_partial(out: &Path) {
    for path in [out.to_path_buf(), manifest_of(out)] {
        #[allow(
            clippy::let_underscore_must_use,
            reason = "the write's own failure is the one reported, and the caller's work \
                      directory is removed with whatever is left in it"
        )]
        let _ = fs::remove_file(path);
    }
}

/// Every failure of [`pack_blobs`]: the folder's and the tar's, or a blob the store cannot read.
#[derive(Debug, thiserror::Error)]
pub enum PackError {
    #[error(transparent)]
    Folder(#[from] FolderError),
    #[error(transparent)]
    Blob(#[from] BlobError),
}

/// One blob the log names that this run put in no pack.
#[derive(Debug)]
pub struct NotPacked {
    pub digest: String,
    /// `dry_run`; `absent`; `digest_mismatch` for a file that does not read back to its digest.
    pub reason: &'static str,
    pub message: String,
}

/// What one run of a store's `blobs pack` did, or under a dry run would do.
#[derive(Debug)]
pub struct Packed {
    pub named: usize,
    /// The named blobs a pack that counts holds already.
    pub held: usize,
    /// The members written; under a dry run, the members left to write.
    pub packed: usize,
    /// The file name of the pack written; `None` when no member was.
    pub pack: Option<String>,
    pub pack_bytes: u64,
    pub lost: Vec<String>,
    pub unrecorded: Vec<String>,
    pub not_packed: Vec<NotPacked>,
    pub dry_run: bool,
}

impl Packed {
    /// 1 for a dry run with members left to pack; 8 for a folder or store that is not whole: a
    /// lost or unrecorded pack, or a blob the store could not give; else 0.
    #[must_use]
    pub fn exit(&self) -> u8 {
        if self.dry_run && self.named > self.held {
            ANSWER_IS_NO
        } else if self.lost.is_empty() && self.unrecorded.is_empty() && self.not_packed.is_empty() {
            0
        } else {
            INCOMPLETE
        }
    }
}

fn digest_of(line: &str) -> &str {
    line.strip_prefix(BLOB)
        .and_then(|rest| rest.strip_prefix(' '))
        .unwrap_or_default()
}

/// One member the store could not give: absent, or not reading back to its digest.
fn left_out(hex: &str, failure: &BlobError) -> NotPacked {
    let reason = match failure {
        BlobError::BlobAbsent { .. } | BlobError::DictionaryAbsent { .. } => ABSENT,
        _ => DIGEST_MISMATCH,
    };
    NotPacked {
        digest: hex.to_owned(),
        reason,
        message: failure.to_string(),
    }
}

/// The members appended and those left out; the caller removes a partial pack on an error.
fn append_each(
    blobs: &BlobStore,
    tar: &mut Writer,
    pending: &[&str],
) -> Result<Vec<NotPacked>, PackError> {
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
                tar.append(&file.path, &file.bytes)?;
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

/// Packs the lines of `named` (`blob <digest>`, as a store's log names its blobs) that `folder`
/// does not hold, read from `blobs` under `store`. With `out`, writes the tar and then its
/// manifest beside it; with no member left, neither file. `None` plans and writes nothing.
pub fn pack_blobs(
    blobs: &BlobStore,
    store: &Path,
    folder: Folder,
    named: &[String],
    out: Option<&Path>,
) -> Result<Packed, PackError> {
    let pending: Vec<&str> = named
        .iter()
        .map(String::as_str)
        .filter(|line| !folder.held.contains(*line))
        .collect();
    let (mut pack, mut pack_bytes, mut packed, mut not_packed) = (None, 0, pending.len(), vec![]);
    if let Some(out) = out.filter(|_| !pending.is_empty()) {
        let mut tar = Writer::create(out, store)?;
        let written = match append_each(blobs, &mut tar, &pending) {
            Ok(left) => tar
                .finish(out)
                .map_err(PackError::from)
                .map(|done| (left, done)),
            Err(failure) => Err(failure),
        };
        let (left, (length, members)) = match written {
            Ok(written) => written,
            Err(failure) => {
                remove_partial(out);
                return Err(failure);
            }
        };
        if members > 0 {
            pack = out
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
        }
        (pack_bytes, packed, not_packed) = (length, members, left);
    } else if out.is_none() {
        not_packed = pending
            .iter()
            .map(|line| NotPacked {
                digest: digest_of(line).to_owned(),
                reason: DRY_RUN,
                message: String::new(),
            })
            .collect();
    }
    Ok(Packed {
        named: named.len(),
        held: named.len() - pending.len(),
        packed,
        pack,
        pack_bytes,
        lost: folder.lost,
        unrecorded: folder.unrecorded,
        not_packed,
        dry_run: out.is_none(),
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::blobs::WritePolicy;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// The exit rule, which the services reach only through their binaries. Mutations
    /// 2026-12-29, each red here: architecture.md section 13.8, "Step 3a-4 as built".
    #[test]
    fn the_exit_is_1_for_a_dry_run_with_members_left_8_for_a_folder_or_store_not_whole_else_0(
    ) -> TestResult {
        let store = TempDir::new()?;
        let blobs = BlobStore::new(store.path().join("blobs"), WritePolicy::PlainZstd);
        let named = [format!(
            "{BLOB} {}",
            blobs.put("a-run", b"a payload")?.digest.hex()
        )];
        let absent = [format!("{BLOB} {}", "0".repeat(64))];
        let out = store.path().join("p.tar");
        let folder = |held: &[String], lost: &[&str], unrecorded: &[&str]| Folder {
            held: held.iter().cloned().collect(),
            lost: lost.iter().map(|pack| (*pack).to_owned()).collect(),
            unrecorded: unrecorded.iter().map(|pack| (*pack).to_owned()).collect(),
        };
        let exit = |folder: Folder, named: &[String], out: Option<&Path>| {
            pack_blobs(&blobs, store.path(), folder, named, out).map(|packed| packed.exit())
        };
        assert_eq!(
            (
                exit(folder(&[], &[], &[]), &named, None)?,
                exit(folder(&[], &["lost.tar"], &[]), &named, None)?,
                exit(folder(&named, &[], &[]), &named, None)?,
                exit(folder(&named, &["lost.tar"], &[]), &named, None)?,
                exit(folder(&named, &[], &["ghost.tar"]), &named, Some(&out))?,
                exit(folder(&[], &[], &[]), &absent, Some(&out))?,
                exit(folder(&[], &[], &[]), &named, Some(&out))?,
                exit(folder(&named, &[], &[]), &named, Some(&out))?,
            ),
            (1, 1, 0, 8, 8, 8, 0, 0)
        );
        Ok(())
    }

    /// The counts of a run that writes, its pack's name and length, and a member left out: its
    /// reason, its message, no pack named when none is written. Mutations 2026-12-29, each red
    /// here: the same block of section 13.8.
    #[test]
    fn a_member_left_out_has_its_reason_and_a_run_that_wrote_none_names_no_pack() -> TestResult {
        let store = TempDir::new()?;
        let blobs = BlobStore::new(store.path().join("blobs"), WritePolicy::PlainZstd);
        let kept = blobs.put("a-run", b"a payload")?.digest;
        let named = [format!("{BLOB} {}", kept.hex())];
        let out = store.path().join("p.tar");
        let planned = pack_blobs(&blobs, store.path(), Folder::default(), &named, None)?;
        let absent = "0".repeat(64);
        let line = |digit: &str| format!("{BLOB} {}", digit.repeat(64));
        let part = store.path().join("part.tar");
        let folder = Folder {
            held: [line("1"), line("2")].into_iter().collect(),
            ..Folder::default()
        };
        let three = [named[0].clone(), line("0"), line("1")];
        let done = pack_blobs(&blobs, store.path(), folder, &three, Some(&part))?;
        let told = done.not_packed.first();
        assert_eq!(
            (
                (done.named, done.held, done.packed, done.pack.as_deref()),
                done.pack_bytes,
                told.map(|left| left.message.contains(&absent)),
            ),
            (
                (3, 1, 1, Some("part.tar")),
                fs::metadata(&part)?.len(),
                Some(true)
            )
        );
        fs::write(blobs.compressed_path_of(&kept), b"no zstd frame")?;
        let damaged = pack_blobs(&blobs, store.path(), Folder::default(), &named, Some(&out))?;
        let left = |packed: &Packed| -> Vec<(String, &'static str)> {
            let each = packed.not_packed.iter();
            each.map(|left| (left.digest.clone(), left.reason))
                .collect()
        };
        assert_eq!(
            (left(&planned), left(&damaged), damaged.pack, out.exists()),
            (
                vec![(kept.hex().to_owned(), "dry_run")],
                vec![(kept.hex().to_owned(), "digest_mismatch")],
                None,
                false
            )
        );
        Ok(())
    }
}
