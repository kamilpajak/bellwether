//! The one clock this seam reads, injected, and every wait it takes (`Sleeper`): the wait a pace
//! or a stamp owes, and the bounded wait for a send gate's lock.
//! `Utc::now` is called here and nowhere else in the crate: `Wire::send` is handed a `&dyn Clock`
//! and no other method takes one, so a provider cannot read an instant even by accident.

use std::sync::mpsc::Receiver;
use std::time::Duration;

use chrono::{DateTime, Utc};

use crate::budget::GateLock;

pub trait Clock {
    fn now(&self) -> DateTime<Utc>;
}

/// The process clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Who pays a pace wait, injected for the reason the clock is: a suite that waited in real time
/// would spend `Pace`'s interval on every send. `Wire::send` is the only caller.
pub trait Sleeper: std::fmt::Debug {
    fn sleep(&self, how_long: Duration);

    /// The lock a thread is queued for in `queued`, waited for at most `limit`; `None` when it
    /// was not granted by then. A timed wait inside std, which reads std's monotonic clock.
    fn granted(&self, queued: &Receiver<LockAnswer>, limit: Duration) -> Option<LockAnswer>;
}

/// What a thread queued for a gate file's lock sends back: the lock.
pub type LockAnswer = std::io::Result<GateLock>;

/// The process sleeper.
#[derive(Debug, Clone, Copy, Default)]
pub struct ThreadSleeper;

impl Sleeper for ThreadSleeper {
    fn sleep(&self, how_long: Duration) {
        std::thread::sleep(how_long);
    }

    fn granted(&self, queued: &Receiver<LockAnswer>, limit: Duration) -> Option<LockAnswer> {
        queued.recv_timeout(limit).ok()
    }
}

/// This file's ONE `#[cfg(test)]` item, above the test clocks: the CI size step counts the lines
/// before a file's first `#[cfg(test)]` as source and the rest as test, so the clocks count as test.
#[cfg(test)]
mod tests {
    use super::{Clock, Sleeper, SystemClock, ThreadSleeper};
    use chrono::{DateTime, Utc};
    use std::time::Duration;

    /// Any instant safely in the past of every run of this suite.
    const BEFORE_THIS_PROJECT_EXISTED: &str = "2026-01-01T00:00:00Z";
    /// Short enough that the suite pays it once, long enough to outlive scheduler noise.
    const A_WAIT_THIS_SUITE_CAN_AFFORD: Duration = Duration::from_millis(10);

    /// `SystemClock` is the only production `Clock` and nothing constructed it, so
    /// `now()` returning `DateTime::UNIX_EPOCH` left the whole suite green - measured 2026-11-13.
    #[test]
    fn the_process_clock_answers_with_the_present_and_not_with_the_epoch() {
        let floor: DateTime<Utc> = BEFORE_THIS_PROJECT_EXISTED
            .parse()
            .unwrap_or(DateTime::UNIX_EPOCH);
        assert!(SystemClock.now() > floor);
    }

    /// The same hole as the clock's, one layer over: every pace test injects a recorder, so a
    /// `ThreadSleeper::sleep` with an empty body would leave the whole suite green and every real
    /// collect unpaced.
    #[test]
    fn the_process_sleeper_actually_waits() {
        let started = std::time::Instant::now();
        ThreadSleeper.sleep(A_WAIT_THIS_SUITE_CAN_AFFORD);
        assert!(started.elapsed() >= A_WAIT_THIS_SUITE_CAN_AFFORD);
    }
}

/// The test clocks. Under `loopback-only` they are public, for `news-provider`'s tests over a real
/// `Wire` (architecture.md section 13.7); row N1 keeps that feature out of every release build.
#[cfg(any(test, feature = "loopback-only"))]
pub mod testing {
    use super::{Clock, LockAnswer, Sleeper};
    use chrono::{DateTime, TimeDelta, Utc};
    use std::sync::mpsc::Receiver;
    use std::time::Duration;

    /// A clock handing out a stated sequence, so a test can say which read got which instant.
    /// Shared between this crate's test modules rather than written twice.
    #[derive(Debug)]
    pub struct StepClock {
        instants: Vec<DateTime<Utc>>,
        read: std::cell::Cell<usize>,
    }

    impl StepClock {
        pub fn over(instants: &[&str]) -> Self {
            Self {
                instants: instants
                    .iter()
                    .map(|text| text.parse().unwrap_or(DateTime::UNIX_EPOCH))
                    .collect(),
                read: std::cell::Cell::new(0),
            }
        }

        pub fn reads(&self) -> usize {
            self.read.get()
        }
    }

    impl Clock for StepClock {
        /// Past the end of the sequence it keeps answering, with the epoch: a test that reads more
        /// instants than it stated fails on the value rather than on a panic.
        fn now(&self) -> DateTime<Utc> {
            let index = self.read.get();
            self.read.set(index + 1);
            self.instants
                .get(index)
                .copied()
                .unwrap_or(DateTime::UNIX_EPOCH)
        }
    }

    /// Every wait a test's `Wire` was asked for, in order, so "it waited" is a value and not a
    /// stopwatch. Cloned into the `Wire` while the test keeps the handle to read.
    #[derive(Debug, Clone, Default)]
    pub struct WaitRecorder(std::rc::Rc<std::cell::RefCell<Vec<Duration>>>);

    impl WaitRecorder {
        pub fn waits(&self) -> Vec<Duration> {
            self.0.borrow().clone()
        }
    }

    impl Sleeper for WaitRecorder {
        fn sleep(&self, how_long: Duration) {
            self.0.borrow_mut().push(how_long);
        }

        /// Recorded as a wait and not taken: a lock not granted yet is not granted.
        fn granted(&self, queued: &Receiver<LockAnswer>, limit: Duration) -> Option<LockAnswer> {
            self.sleep(limit);
            queued.try_recv().ok()
        }
    }

    /// A clock its own waits advance, so each read sees the instant the waits before it left.
    #[derive(Debug, Clone)]
    pub struct WaitedClock {
        now: std::rc::Rc<std::cell::Cell<DateTime<Utc>>>,
        waits: WaitRecorder,
    }

    impl WaitedClock {
        pub fn at(instant: &str) -> Result<Self, chrono::ParseError> {
            Ok(Self {
                now: std::rc::Rc::new(std::cell::Cell::new(instant.parse()?)),
                waits: WaitRecorder::default(),
            })
        }

        pub fn elapse(&self, how_long: Duration) {
            if let Some(later) = TimeDelta::from_std(how_long)
                .ok()
                .and_then(|step| self.now.get().checked_add_signed(step))
            {
                self.now.set(later);
            }
        }

        pub fn waits(&self) -> Vec<Duration> {
            self.waits.waits()
        }
    }

    impl Clock for WaitedClock {
        fn now(&self) -> DateTime<Utc> {
            self.now.get()
        }
    }

    impl Sleeper for WaitedClock {
        fn sleep(&self, how_long: Duration) {
            self.waits.sleep(how_long);
            self.elapse(how_long);
        }

        fn granted(&self, queued: &Receiver<LockAnswer>, limit: Duration) -> Option<LockAnswer> {
            self.sleep(limit);
            queued.try_recv().ok()
        }
    }
}
