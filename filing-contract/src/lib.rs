//! The filings context's contract over stored bytes (architecture.md section 12.1): pure
//! functions, no clock, socket, store or parsing dependency. `manifest` reads SEC's
//! `<accession>-index-headers.html` page; `manifest_version` names the code that read it.

pub mod manifest;

pub use manifest::{manifest, manifest_version, Document, Filer, FormerName, Manifest, Refusal};
