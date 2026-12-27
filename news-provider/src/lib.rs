//! The news skeleton over the vendor conversation: the adapter trait ([`Provider`]), the driver
//! ([`collect()`]) and the checks an adapter runs ([`conformance`]). The socket, the ledger's
//! write half and the pace are `vendor-wire`'s and are re-exported here, so `news_provider::Wire`
//! and `vendor_wire::Wire` are one type. That a send needs a permit is the pair of doc tests at
//! the top of `vendor-wire/src/lib.rs`: `docs/design/architecture.md` section 8 row R4.

pub mod attempt;
pub mod collect;
pub mod conformance;
pub mod provider;
pub mod request;

pub use vendor_wire::{budget, clock, contact, lag_policy, ledger, pace_root, robots, wire};

pub use attempt::{open_slot, Opening};
pub use budget::{host_of, BudgetError, BudgetScope, Hold, HostKey, Pace, RequestBudget, Reserved};
pub use clock::{Clock, Sleeper, SystemClock, ThreadSleeper};
pub use collect::{
    collect, Archive, ArchiveError, AttemptRow, Carried, CarryTally, Closing, CollectError,
    Collected, Committed, DeferReason, Deferred, Exchange, Exit, FollowedFrom, HostBusy,
    NotPlannedRow, OpenDeferred, Payload, ReleasedCut, Relisted, Run, SourceTally, Tally,
    CARRY_LIMIT, EXITS, MAX_TRANSIENT_RETRIES,
};
pub use lag_policy::{LagPolicy, LagPolicyError, LAG_POLICY_SCHEMA};
pub use ledger::{
    abandon, AttemptEvent, AttemptId, AttemptReceipt, AttemptSlot, Baseline, Cost, Counts,
    LedgerError, Outcome, OutcomeKind, SendPermit, Sink, Verdict,
};
pub use pace_root::{PaceRoot, PaceRootError};
pub use provider::{
    listed_sessions, precision_of, probed_lag, stamp_of, BodyState, Cadence, Calendar,
    CalendarError, CollectedItem, DecidedBy, Extracted, ExtractedBody, Listing, NotPlanned, Plan,
    PlanRefusal, Provenance, Provider, RawBlob, UnusableReason, UnusableRow, ValidPrecision,
    ValidSource,
};
pub use request::{
    days_of, CredentialRef, HeaderName, HeaderValue, Param, Request, RequestPhase, RunId, SourceId,
    TargetWindow, WireRequest,
};
pub use wire::{
    received, CappedHold, Credentials, Headers, IfOpen, RawResponse, Received, Reservation,
    SendFailure, Slowed, Timeouts, TransportError, TransportKind, TransportProfile, Unreserved,
    Wire, HOLD_CEILING, LOOPBACK_ONLY_REFUSAL,
};
