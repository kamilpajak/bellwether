//! The walk of `blobs verify` over any store: every blob read back to its digest, tallied by file
//! form and by dictionary, and compared with the rows its caller keeps about its blobs, which reach
//! it through [`BlobRows`]. The report, the command and the tables are the caller's
//! (`docs/design/architecture.md` section 12.8, step 16).

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::blobs::{BlobStore, Encoding, ReadBack};
use crate::BlobError;

/// The rows a store keeps about its blobs, as [`verify`] compares them with the tree. A reader
/// that cannot read its rows returns `Err`; an empty set never stands for an unread table (row R6).
pub trait BlobRows {
    type Error: From<BlobError>;
    /// The payload length the row for `hex` records, as the column holds it; `None`: no row.
    fn recorded_length(&self, hex: &str) -> Result<Option<i64>, Self::Error>;
    /// Calls `visit` once for every digest a row names.
    fn each_digest(&self, visit: &mut dyn FnMut(&str)) -> Result<(), Self::Error>;
}

/// One blob, or one file, that did not read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    /// The digest, or the path of a file that names none.
    pub blob: String,
    pub code: &'static str,
    pub message: String,
}

/// The `failures[].code` of a blob failure (section 5.1).
#[must_use]
pub const fn failure_code(failure: &BlobError) -> &'static str {
    match failure {
        BlobError::BlobAltered { .. } => "blob_altered",
        BlobError::BlobUndecodable { .. } => "blob_undecodable",
        BlobError::BlobStray { .. } => "blob_stray",
        BlobError::DictionaryAbsent { .. } => "dictionary_absent",
        BlobError::DictionaryAltered { .. } => "dictionary_altered",
        BlobError::BlobAbsent { .. } | BlobError::Io(_) => "io_failed",
    }
}

/// Failures as a report carries them: every one counted, the first `limit` shown.
#[derive(Debug, Default)]
pub struct Failures {
    limit: usize,
    count: u64,
    shown: Vec<Failure>,
}

impl Failures {
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    pub fn add(&mut self, blob: String, failure: &BlobError) {
        self.count += 1;
        if self.shown.len() < self.limit {
            self.shown.push(Failure {
                blob,
                code: failure_code(failure),
                message: failure.to_string(),
            });
        }
    }

    #[must_use]
    pub const fn count(&self) -> u64 {
        self.count
    }

    #[must_use]
    pub fn into_shown(self) -> Vec<Failure> {
        self.shown
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub blobs: u64,
    pub logical_bytes: u64,
    pub stored_bytes: u64,
}

impl Tally {
    fn add(&mut self, read: &ReadBack) {
        self.blobs += 1;
        self.logical_bytes += u64::try_from(read.payload.len()).unwrap_or(u64::MAX);
        self.stored_bytes += read.stored_bytes;
    }
}

/// The store's rows against the tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Indexed {
    pub rows: u64,
    /// Rows naming a digest with no file in either form.
    pub absent: u64,
    /// Copies read whose row records another length than the payload's, so a digest held in both
    /// forms counts twice: §11.1's held read compares it.
    pub length_differs: u64,
}

/// What one walk found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub blobs: u64,
    pub verified: u64,
    pub failed: u64,
    /// Walk failures: a directory that could not be listed, or a file in the tree that names no
    /// digest. Either is a part of the store no blob count covers.
    pub listing_failed: u64,
    /// Every copy read, by the file it was read from: `raw` and `zstd`.
    pub by_encoding: BTreeMap<&'static str, Tally>,
    /// Every copy read, by the dictionary its frame names; `None` for raw copies and frames
    /// naming none.
    pub by_dictionary: BTreeMap<Option<String>, Tally>,
    /// Digests held as both files: a rewrite stopped between rename and removal.
    pub both_copies: u64,
    pub staging_leftovers: usize,
    /// `None` when the caller has no rows to compare, never zeros.
    pub indexed: Option<Indexed>,
    pub failures: Vec<Failure>,
}

impl Verified {
    /// Every blob read back to its digest, the whole tree was walked, and every row matches it:
    /// the meaning of exit 0 against 1 for each store's `blobs verify` (section 12.8, step 17).
    #[must_use]
    pub fn is_sound(&self) -> bool {
        self.failed == 0
            && self.listing_failed == 0
            && self
                .indexed
                .is_none_or(|indexed| indexed.absent == 0 && indexed.length_differs == 0)
    }
}

/// Reads every blob back through [`BlobStore::stream`]; writes nothing and takes no lease. A copy
/// removed mid-walk is read again from the copy left. A walk failure naming no file is reported
/// under `store`. Each copy read asks `rows` for its length, then `each_digest` runs once.
pub fn verify<R: BlobRows>(
    blobs: &BlobStore,
    rows: Option<&R>,
    store: &Path,
    limit: usize,
) -> Result<Verified, R::Error> {
    let mut indexed = rows.map(|_| Indexed::default());
    let mut failures = Failures::new(limit);
    let mut by_encoding: BTreeMap<&'static str, Tally> = BTreeMap::new();
    let mut by_dictionary: BTreeMap<Option<String>, Tally> = BTreeMap::new();
    let (mut digests, mut verified, mut both_copies, mut listing_failed) = (0, 0, 0, 0);
    for streamed in blobs.stream() {
        let streamed = match streamed {
            Ok(streamed) => streamed,
            Err(failure) => {
                let blob = match &failure {
                    BlobError::BlobStray { path } => path.display().to_string(),
                    _ => store.display().to_string(),
                };
                listing_failed += 1;
                failures.add(blob, &failure);
                continue;
            }
        };
        digests += 1;
        let hex = streamed.listed.digest.hex().to_owned();
        let mut copies = vec![streamed.read];
        if streamed.listed.raw && streamed.listed.zstd {
            both_copies += 1;
            copies.push(blobs.read_copy(&streamed.listed.digest, Encoding::Zstd));
        }
        let mut sound = true;
        for copy in copies {
            match copy {
                Ok(read) => {
                    by_encoding
                        .entry(read.encoding.name())
                        .or_default()
                        .add(&read);
                    by_dictionary
                        .entry(read.dictionary.clone())
                        .or_default()
                        .add(&read);
                    if let (Some(rows), Some(indexed)) = (rows, indexed.as_mut()) {
                        if rows.recorded_length(&hex)?.is_some_and(|bytes| {
                            u64::try_from(bytes).ok() != u64::try_from(read.payload.len()).ok()
                        }) {
                            indexed.length_differs += 1;
                        }
                    }
                }
                Err(failure) => {
                    sound = false;
                    failures.add(hex.clone(), &failure);
                }
            }
        }
        if sound {
            verified += 1;
        }
    }
    if let (Some(rows), Some(indexed)) = (rows, indexed.as_mut()) {
        rows.each_digest(&mut |hex| {
            indexed.rows += 1;
            if blobs.named(hex).is_none() {
                indexed.absent += 1;
            }
        })?;
    }
    Ok(Verified {
        blobs: digests,
        verified,
        failed: digests - verified,
        listing_failed,
        by_encoding,
        by_dictionary,
        both_copies,
        staging_leftovers: blobs.staging_leftovers()?,
        indexed,
        failures: failures.into_shown(),
    })
}
