//! The socket's door as a trait, so a driver runs over stored answers with no network. The only
//! implementation in the workspace that opens a socket is [`Wire`].

use chrono::{DateTime, Utc};

use crate::clock::Clock;
use crate::ledger::SendPermit;
use crate::request::Request;
use crate::wire::{
    CappedHold, IfOpen, RawResponse, Reservation, SendFailure, Slowed, Unreserved, Wire,
};

/// One vendor conversation. Behind a trait because the driver is the thing under test and a test
/// may not touch a network; [`Wire`] is the only implementation in the workspace that opens a
/// socket, and `send` consumes the permit either way.
pub trait Exchange {
    /// Asked before the attempt row opens: `Go`, or the slot opens after `deadline` and nothing
    /// was written. An exchange that paces nothing answers `Go`, as a stub does.
    fn reserve(
        &self,
        _request: &Request,
        _clock: &dyn Clock,
        _deadline: Option<DateTime<Utc>>,
    ) -> Result<Reservation, Unreserved> {
        Ok(Reservation::Go)
    }

    /// As `reserve`, but a host slot still closed may be answered `NotYet`, nothing written and
    /// nothing waited; `reserve` is then asked for the earliest once no slot is open. An exchange
    /// that cannot tell waits inside `reserve` at once, as before 2026-12-04.
    fn reserve_if_open(
        &self,
        request: &Request,
        clock: &dyn Clock,
        deadline: Option<DateTime<Utc>>,
    ) -> Result<IfOpen, Unreserved> {
        self.reserve(request, clock, deadline).map(IfOpen::Answered)
    }

    fn send(
        &self,
        permit: SendPermit,
        request: &Request,
        clock: &dyn Clock,
    ) -> Result<RawResponse, SendFailure>;

    /// The answers this exchange held to [`crate::wire::HOLD_CEILING`] (S7-D7), read once a run ends.
    fn capped_holds(&self) -> Vec<CappedHold> {
        Vec::new()
    }

    /// What servers asked of `host` this run (S7-D11), read once a run ends.
    fn slowed(&self, _host: &str) -> Slowed {
        Slowed::default()
    }
}

// Each method calls the inherent one by path, so this impl cannot recurse into itself.
impl Exchange for Wire {
    fn reserve(
        &self,
        request: &Request,
        clock: &dyn Clock,
        deadline: Option<DateTime<Utc>>,
    ) -> Result<Reservation, Unreserved> {
        Wire::reserve(self, request, clock, deadline)
    }

    fn reserve_if_open(
        &self,
        request: &Request,
        clock: &dyn Clock,
        deadline: Option<DateTime<Utc>>,
    ) -> Result<IfOpen, Unreserved> {
        Wire::reserve_if_open(self, request, clock, deadline)
    }

    fn send(
        &self,
        permit: SendPermit,
        request: &Request,
        clock: &dyn Clock,
    ) -> Result<RawResponse, SendFailure> {
        Wire::send(self, permit, request, clock)
    }

    fn capped_holds(&self) -> Vec<CappedHold> {
        Wire::capped_holds(self)
    }

    fn slowed(&self, host: &str) -> Slowed {
        Wire::slowed(self, host)
    }
}
