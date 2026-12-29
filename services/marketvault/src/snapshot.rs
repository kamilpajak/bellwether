//! `marketvault snapshot --out <file>`: one consistent copy of `market.sqlite3` for the daily
//! backup (architecture.md section 13.6), taken under the store's lease through
//! `vault_core::log_copy`, as `filingvault snapshot` takes the filings store's. The copy holds
//! no vendor body: those are the blob tree's.

use std::path::PathBuf;

use serde_json::{json, Value};
use vault_core::log_copy::LogCopy;

use crate::error::MarketError;
use crate::store::{LOCK, LOG};

pub const SNAPSHOT_SCHEMA: &str = "marketvault.snapshot/1";

#[derive(Debug, Clone)]
pub struct Ask {
    pub store: PathBuf,
    pub out: PathBuf,
    pub dry_run: bool,
}

/// The copy's own `user_version` and size, or, for a dry run, the source's after the refusals.
pub fn run(ask: &Ask) -> Result<Value, MarketError> {
    let log = ask.store.join(LOG);
    let refused = |failure| MarketError::of_copy(failure, &log);
    let copy = LogCopy::open(&ask.store.join(LOCK), &log, &ask.out).map_err(refused)?;
    let state = if ask.dry_run {
        copy.source_state()
    } else {
        copy.write()
    }
    .map_err(refused)?;
    Ok(json!({
        "schema": SNAPSHOT_SCHEMA,
        "store": ask.store.display().to_string(),
        "out": ask.out.display().to_string(),
        "user_version": state.user_version,
        "bytes": state.bytes,
        "dry_run": ask.dry_run,
        "changed": !ask.dry_run,
    }))
}
