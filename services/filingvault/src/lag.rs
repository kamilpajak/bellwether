//! The observation lag a filing is dated by: the (`edgar_filings`, `vendor_archive`) entry of
//! `services/filingvault/policy/observation-lag.json`, read by `news-provider`'s `LagPolicy`
//! (architecture.md section 12.3). Read before the store or the network, dry run included.

use std::path::Path;

use news_provider::lag_policy::LagPolicy;
use news_provider::{Provenance, SourceId};
use pit::MeasuredLag;

use crate::discover::SOURCE;
use crate::error::FilingsError;

/// An absent file is `input_absent`; a file `LagPolicy` refuses, one naming no lag for this
/// source's archive reads, or a negative lag, is `input_unparseable`. Never a lag of 0.
pub fn read(path: &Path) -> Result<MeasuredLag, FilingsError> {
    read_versioned(path).map(|(lag, _)| lag)
}

/// [`read`] and the sha256 of the file's bytes, which `filings show` prints.
pub fn read_versioned(path: &Path) -> Result<(MeasuredLag, String), FilingsError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            return Err(FilingsError::Absent(path.to_path_buf()))
        }
        Err(why) => return Err(why.into()),
    };
    let refused = |why: String| FilingsError::Unparseable {
        what: path.display().to_string(),
        why,
    };
    let policy = LagPolicy::read(&bytes).map_err(|why| refused(why.to_string()))?;
    let lag = policy
        .lag(&SourceId::new(SOURCE), Provenance::VendorArchive)
        .cloned()
        .ok_or_else(|| refused(format!("no lag for {SOURCE} vendor_archive")))?;
    if lag.seconds < 0 {
        return Err(refused(format!("a negative lag of {} s", lag.seconds)));
    }
    Ok((lag, canon::FileDigest::of(&bytes).hex().to_owned()))
}
