//! `vault_core::verify` over a store that is not the news store: a plain-policy blob root and rows
//! of its own shape, held in a map (architecture.md section 12.8, step 16). The news store's walk
//! is read through its binary by `services/newsvault/tests/blobs.rs` and `verify_golden.rs`.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::PathBuf;

use tempfile::TempDir;
use vault_core::blobs::{BlobStore, WritePolicy};
use vault_core::verify::{self, BlobRows, Indexed, Tally, Verified};
use vault_core::BlobError;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const RUN: &str = "verify-test";

/// A store's rows as a map from digest to the length it records.
struct Rows(BTreeMap<String, i64>);

impl BlobRows for Rows {
    type Error = BlobError;

    fn recorded_length(&self, hex: &str) -> Result<Option<i64>, BlobError> {
        Ok(self.0.get(hex).copied())
    }

    fn each_digest(&self, visit: &mut dyn FnMut(&str)) -> Result<(), BlobError> {
        self.0.keys().for_each(|hex| visit(hex));
        Ok(())
    }
}

/// Rows that cannot be read, whichever question is asked; each answer names its question.
struct Unreadable;

impl BlobRows for Unreadable {
    type Error = BlobError;

    fn recorded_length(&self, _hex: &str) -> Result<Option<i64>, BlobError> {
        Err(std::io::Error::other("the lengths cannot be read").into())
    }

    fn each_digest(&self, _visit: &mut dyn FnMut(&str)) -> Result<(), BlobError> {
        Err(std::io::Error::other("the digests cannot be read").into())
    }
}

/// A plain-policy root holding three payloads, each with the row of its length, and their tally.
fn plain_store() -> TestResult<(TempDir, BlobStore, Rows, Tally)> {
    let root = TempDir::new()?;
    let blobs = BlobStore::new(root.path().join("blobs"), WritePolicy::PlainZstd);
    let (mut rows, mut tally) = (BTreeMap::new(), Tally::default());
    for index in 0..3 {
        let payload = format!("payload {index} of a store that is not the news store").repeat(9);
        let stored = blobs.put(RUN, payload.as_bytes())?;
        rows.insert(
            stored.digest.hex().to_owned(),
            i64::try_from(payload.len())?,
        );
        tally.blobs += 1;
        tally.logical_bytes += u64::try_from(payload.len())?;
        tally.stored_bytes += stored.stored_bytes;
    }
    Ok((root, blobs, Rows(rows), tally))
}

#[test]
fn a_plain_store_with_rows_of_its_own_verifies_every_blob_and_every_row() -> TestResult {
    let (root, blobs, rows, tally) = plain_store()?;
    let walked = verify::verify(&blobs, Some(&rows), root.path(), 20)?;
    let expected = Verified {
        blobs: 3,
        verified: 3,
        failed: 0,
        listing_failed: 0,
        by_encoding: BTreeMap::from([("zstd", tally)]),
        by_dictionary: BTreeMap::from([(None, tally)]),
        both_copies: 0,
        staging_leftovers: 0,
        indexed: Some(Indexed {
            rows: 3,
            absent: 0,
            length_differs: 0,
        }),
        failures: Vec::new(),
    };
    assert_eq!(walked, expected);
    Ok(())
}

/// The store with no blob asks no length, so its walk reaches `each_digest` first.
#[test]
fn a_failing_row_reader_stops_the_walk_with_its_error_whichever_question_it_asks() -> TestResult {
    let (root, blobs, _, _) = plain_store()?;
    let empty = TempDir::new()?;
    let none = BlobStore::new(empty.path().join("blobs"), WritePolicy::PlainZstd);
    let error = |walked: Result<Verified, BlobError>| match walked {
        Err(BlobError::Io(why)) => why.to_string(),
        other => format!("{other:?}"),
    };
    assert_eq!(
        (
            error(verify::verify(&blobs, Some(&Unreadable), root.path(), 20)),
            error(verify::verify(&none, Some(&Unreadable), empty.path(), 20)),
        ),
        (
            "the lengths cannot be read".to_owned(),
            "the digests cannot be read".to_owned(),
        )
    );
    Ok(())
}

#[test]
fn no_rows_is_no_comparison_and_not_zero_rows() -> TestResult {
    let (root, blobs, _, _) = plain_store()?;
    let without = verify::verify::<Rows>(&blobs, None, root.path(), 20)?;
    let empty = verify::verify(&blobs, Some(&Rows(BTreeMap::new())), root.path(), 20)?;
    assert_eq!(
        (without.indexed, empty.indexed),
        (None, Some(Indexed::default()))
    );
    Ok(())
}

#[test]
fn every_blob_failure_has_its_code() {
    let named = |text: &str| text.to_owned();
    let failures = [
        BlobError::BlobAbsent { digest: named("a") },
        BlobError::BlobAltered {
            digest: named("a"),
            found: named("b"),
        },
        BlobError::BlobUndecodable {
            digest: named("a"),
            why: named("no frame"),
        },
        BlobError::BlobStray {
            path: PathBuf::from("stray"),
        },
        BlobError::DictionaryAbsent {
            dictionary: named("d"),
        },
        BlobError::DictionaryAltered {
            dictionary: named("d"),
            found: named("e"),
        },
        BlobError::Io(std::io::Error::other("io")),
    ];
    let codes: Vec<&str> = failures.iter().map(verify::failure_code).collect();
    assert_eq!(
        codes,
        [
            "io_failed",
            "blob_altered",
            "blob_undecodable",
            "blob_stray",
            "dictionary_absent",
            "dictionary_altered",
            "io_failed",
        ]
    );
}
