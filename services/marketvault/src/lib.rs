//! The market context (architecture.md section 13): its store, its session calendar and its
//! ledgered conversation with the price vendor. It reaches no sibling context, no news adapter and
//! not the news skeleton (section 8 row FV1) and declares no HTTP client (row R4): every request
//! leaves through `vendor_wire::Wire` under an attempt row this crate's sink wrote first.
//! No command prints a price, a volume or a return (section 13.5).

pub mod calendar;
pub mod cli;
pub mod collect;
pub mod error;
pub mod ledger;
pub mod pace_option;
pub mod pack;
pub mod plan;
pub mod snapshot;
pub mod store;
pub mod verify;
