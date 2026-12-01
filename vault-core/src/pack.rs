//! What a store's `blobs pack` needs whatever it stores: the backup folder as its caller states
//! it (each pack's length and sha256, and the manifests), and one tar of store-relative members
//! with the manifest written after it (architecture.md section 10, N1, "Packs"). Which members a
//! log names, and how each is read, stay with the store's own command.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// A manifest is named by its pack's file name plus this.
pub const MANIFEST_SUFFIX: &str = ".manifest";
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
