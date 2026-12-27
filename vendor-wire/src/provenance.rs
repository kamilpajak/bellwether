//! How an answer reached us. Every [`crate::Request`] states one and every attempt row stores it.

/// How an item reached us, which is architecture.md section 3.1's own enum: two sources with
/// different retrieval models are two populations and must never be silently pooled (R10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    LiveIngest,
    VendorArchive,
    /// No producer here. It stays because the enum is architecture.md section 3.1's contract and
    /// not this crate's; the first bulk dataset is its producer.
    BulkDataset,
}

impl Provenance {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LiveIngest => "live_ingest",
            Self::VendorArchive => "vendor_archive",
            Self::BulkDataset => "bulk_dataset",
        }
    }
}
