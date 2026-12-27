//! The news part of an attempt row, which the conversation core's `Opened` event does not carry:
//! `docs/design/architecture.md` section 13.7, PR 2.

use canon::{Digest, FileDigest};
use pit::ObservationTime;

use crate::collect::Archive;
use crate::ledger::{AttemptSlot, LedgerError};
use crate::request::{Request, RunId};

/// What a news store writes on an attempt's row as it opens, beside the core's `Opened` event.
/// `non_exhaustive`, so [`open_slot`] is its one constructor outside this crate: none exists
/// without a [`Request`]'s roster digest or holds a `filter_params` computed without it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Opening {
    pub filter_params: Digest,
    pub universe_version: FileDigest,
    pub hosts_version: Option<FileDigest>,
    pub extract_version: Option<Digest>,
    /// The story a Document request fetches, named before the socket so a swept attempt still
    /// says what it was fetching; None for an index or robots request (section 11.1).
    pub story_id: Option<Digest>,
    /// The index attempt whose answer listed this Document's story, by this run or, carried,
    /// by an earlier one: the start of §8 row R22's latency. None for any other request.
    pub listed_by: Option<String>,
}

/// The one way a news attempt opens: reads the news part off `request` and hands it to the
/// archive with the request the core opens ([`Archive::open_described`]). `ordinal` is the
/// attempt's position within its run; `listed_by` the index attempt that listed the request.
pub fn open_slot<A: Archive>(
    archive: &mut A,
    request: &Request,
    story: Option<&Digest>,
    listed_by: Option<&str>,
    run: &RunId,
    ordinal: u32,
    at: ObservationTime,
) -> Result<AttemptSlot, LedgerError> {
    let opening = Opening {
        filter_params: request.filter_params()?,
        universe_version: request.universe_version.clone(),
        hosts_version: request.hosts_version.clone(),
        extract_version: request.extract_version.clone(),
        story_id: story.cloned(),
        listed_by: listed_by.map(str::to_owned),
    };
    archive.open_described(opening, &request.wire(), run, ordinal, at)
}
