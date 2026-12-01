//! `filingvault blobs verify`: every blob of the store read back to its digest through
//! `vault_core::verify`, and the log's `blobs` rows compared with the tree (architecture.md section
//! 12.8, step 17). Read-only and lease-free; exit 1 is "the answer is no".

use std::path::Path;

use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use vault_core::blobs::BlobStore;
use vault_core::verify::BlobRows;

use crate::error::FilingsError;
use crate::store::{self, BLOBS, WRITE_POLICY};

pub const VERIFY_SCHEMA: &str = "filingvault.blobs.verify/1";
pub const ANSWER_IS_NO: u8 = 1;

/// The `blobs` rows of `filings.sqlite3`: `bytes` is the payload's length. `stored_bytes` is not
/// compared (section 12.6).
struct LogRows<'a>(&'a Connection);

impl BlobRows for LogRows<'_> {
    type Error = FilingsError;

    fn recorded_length(&self, hex: &str) -> Result<Option<i64>, FilingsError> {
        Ok(self
            .0
            .query_row("SELECT bytes FROM blobs WHERE digest = ?1", [hex], |row| {
                row.get(0)
            })
            .optional()?)
    }

    fn each_digest(&self, visit: &mut dyn FnMut(&str)) -> Result<(), FilingsError> {
        let mut rows = self.0.prepare("SELECT digest FROM blobs ORDER BY digest")?;
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            let hex: String = row.get(0)?;
            visit(&hex);
        }
        Ok(())
    }
}

/// The report and its exit: 0 when every blob reads back, the walk was whole and every row
/// matches the tree; else 1. A store with no log, or a log of another version, is refused.
pub fn run(root: &Path, limit: usize) -> Result<(Value, u8), FilingsError> {
    let db = store::open_read(root)?;
    let blobs = BlobStore::new(root.join(BLOBS), WRITE_POLICY);
    let walked = vault_core::verify::verify(&blobs, Some(&LogRows(&db)), root, limit)?;
    let exit = if walked.is_sound() { 0 } else { ANSWER_IS_NO };
    let report = json!({
        "schema": VERIFY_SCHEMA,
        "store": root.display().to_string(),
        "blobs": walked.blobs,
        "verified": walked.verified,
        "failed": walked.failed,
        "listing_failed": walked.listing_failed,
        "by_encoding": walked.by_encoding,
        "both_copies": walked.both_copies,
        "staging_leftovers": walked.staging_leftovers,
        "indexed": walked.indexed,
        "failures": walked.failures,
        "changed": false,
    });
    Ok((report, exit))
}
