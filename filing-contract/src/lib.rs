//! The filings context's contract over stored bytes (architecture.md section 12.1): pure
//! functions, no clock, socket, store or parsing dependency. `manifest` reads SEC's
//! `<accession>-index-headers.html` page; `manifest_version` names the code that read it.
//! `section` cuts a primary document's business section; `extract_version` names the code and
//! rules that cut it; [`CUT_TRUST`] is the committed trust file, outside `src/section/`.

pub mod manifest;
pub mod section;

pub use manifest::{manifest, manifest_version, Document, Filer, FormerName, Manifest, Refusal};

/// `cut-trust.json` as committed (section 12.4): its rows name an `extract_version`, so it lives
/// outside the files that version covers. Read by `filingvault`, which parses JSON.
pub const CUT_TRUST: &str = include_str!("../cut-trust.json");
