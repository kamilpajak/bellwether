//! What a vendor is asked. A header value may be a credential's NAME and there is no variant
//! carrying its value, because a context may write a digest of what it asked into an archive
//! nothing may delete: `docs/design/architecture.md` section 3.2's `filter_params` row.

use crate::provenance::Provenance;

/// The four names a request and its ledger row are keyed by. One macro rather than four identical
/// impl blocks, and four types rather than `String`, because `canon::digest::attempt_id` takes
/// three of them positionally and three `String`s swap silently.
macro_rules! name_type {
    ($($(#[$doc:meta])* $type:ident),* $(,)?) => { $(
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        pub struct $type(String);

        impl $type {
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
    )* };
}

name_type!(
    /// The adapter a request belongs to. `canon` takes a `&str` instead: it may not depend on the
    /// crate that owns this type, because cargo refuses the cycle.
    SourceId,
    /// What was asked for, as the ledger row names it.
    TargetWindow,
    /// One collection run.
    RunId,
    /// A credential by name. There is no type in this workspace that carries both a name and a
    /// value except `wire::Credentials`, which never leaves the process.
    CredentialRef,
);

name_type!(
    /// An HTTP header's name.
    HeaderName,
);

/// A header value, or a request parameter's: the same two shapes under the same rule, so one type
/// and not two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderValue {
    Literal(String),
    /// Substituted inside `Wire::send`, so the plan and the ledger hold the name.
    FromCredential(CredentialRef),
}

/// One parameter a request names. `Wire` sends none: it sends the url and the headers alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub value: HeaderValue,
}

/// Which step of two-phase discovery a request is. A field rather than a url shape or a
/// per-vendor convention, because `Provider::extract` matches on it: a payload read under the
/// wrong parser returns zero rows, which is the empty fallback section 5 row 1 forbids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestPhase {
    /// A listing of the vendor's own rows, which the follow-ups come out of.
    Index,
    /// One document a listing named.
    Document,
}

impl RequestPhase {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Index => "index",
            Self::Document => "document",
        }
    }
}

/// One vendor request. It holds no client and no clock: `Wire` has the client, and the two
/// instants are read either side of the socket by the code that can know them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub source: SourceId,
    pub target_window: TargetWindow,
    pub phase: RequestPhase,
    /// Per REQUEST and not per adapter: the same EDGAR adapter reading today's index is
    /// `live_ingest` and reading a 2024 one is `vendor_archive`. Decided by `Provider::plan`,
    /// which is the only method holding the instant that tells them apart.
    pub provenance: Provenance,
    pub url: String,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub params: Vec<Param>,
}
