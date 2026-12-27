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

#[cfg(test)]
mod tests {
    use super::Exchange;
    use crate::budget::{BudgetError, Hold, HostKey};
    use crate::clock::testing::WaitedClock;
    use crate::clock::Clock;
    use crate::ledger::SendPermit;
    use crate::request::{Request, SourceId};
    use crate::wire::testing::with_sleeper;
    use crate::wire::tests::{held, polite_profile, request};
    use crate::wire::{IfOpen, RawResponse, Reservation, SendFailure, Slowed, Unreserved};
    use chrono::{DateTime, Utc};

    type Checked = Result<(), Box<dyn std::error::Error>>;

    const NOW: &str = "2026-11-10T13:00:00Z";
    const FIVE_MINUTES_ON: &str = "2026-11-10T13:05:00Z";
    const SOURCE: &str = "edgar_press";
    /// The host of `request()`'s url.
    const HOST: &str = "127.0.0.1";

    /// States `reserve` and `send` alone, as an exchange that cannot tell an open slot does.
    struct ReservesOnly(Reservation);

    impl Exchange for ReservesOnly {
        fn reserve(
            &self,
            _request: &Request,
            _clock: &dyn Clock,
            _deadline: Option<DateTime<Utc>>,
        ) -> Result<Reservation, Unreserved> {
            Ok(self.0)
        }

        fn send(
            &self,
            _permit: SendPermit,
            _request: &Request,
            _clock: &dyn Clock,
        ) -> Result<RawResponse, SendFailure> {
            Err(SendFailure::Budget(BudgetError::NoPace))
        }
    }

    /// The default `reserve_if_open` asks `reserve`, so a request `reserve` stops is not `Go`.
    #[test]
    fn an_exchange_stating_no_reserve_if_open_answers_it_with_its_own_reserve() -> Checked {
        let stopped = Reservation::PastDeadline {
            go_at: FIVE_MINUTES_ON.parse()?,
            by_server: true,
        };
        let clock = WaitedClock::at(NOW)?;
        let answered = ReservesOnly(stopped).reserve_if_open(&request(), &clock, None);
        assert_eq!(answered, Ok(IfOpen::Answered(stopped)));
        Ok(())
    }

    /// `impl Exchange for Wire`: the trait's `slowed` is the `Wire`'s own and not the default.
    #[test]
    fn a_wire_asked_through_the_trait_reports_the_hold_it_read_for_a_host() -> Checked {
        let store = tempfile::tempdir()?;
        let held_until: DateTime<Utc> = FIVE_MINUTES_ON.parse()?;
        Hold::beside_the_store(store.path(), &HostKey::new(HOST)?).raise(held_until)?;
        let clock = WaitedClock::at(NOW)?;
        let wire = with_sleeper(
            polite_profile(),
            held(),
            store.path(),
            &SourceId::new(SOURCE),
            Box::new(clock.clone()),
        );
        let exchange: &dyn Exchange = &wire;
        exchange.reserve(&request(), &clock, None)?;
        assert_eq!(
            exchange.slowed(HOST),
            Slowed {
                doublings: 0,
                held_until: Some(held_until)
            }
        );
        Ok(())
    }
}
