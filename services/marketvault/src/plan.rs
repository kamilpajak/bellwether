//! Which sessions a run asks (architecture.md section 13.4): a pure function of the calendar, the
//! sessions the store has closed and one instant. No clock is read here.

use std::collections::BTreeSet;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};

use crate::calendar::Calendar;
use crate::error::MarketError;

/// The first session of the backfill: served on 2026-12-07 (section 10, Q7).
pub const BACKFILL_START: NaiveDate = match NaiveDate::from_ymd_opt(2025, 1, 15) {
    Some(day) => day,
    None => NaiveDate::MAX,
};
/// A session is asked once this many later sessions have passed: both measured bars had stopped
/// changing by +3 days (section 10, probe A).
pub const SETTLE_SESSIONS: usize = 3;
/// 08:00 UTC on the calendar day after the last of them: at least 78.7 h after the bar is first
/// served, for every session of 2026 and 2027 (section 13.4, computed 2026-12-26).
const EARLIEST_FETCH: NaiveTime = match NaiveTime::from_hms_opt(8, 0, 0) {
    Some(time) => time,
    None => NaiveTime::MIN,
};

/// The first instant a session may be asked, from the last session it waits for.
fn eligible_from(last_waited_for: NaiveDate) -> Option<DateTime<Utc>> {
    Some(
        last_waited_for
            .succ_opt()?
            .and_time(EARLIEST_FETCH)
            .and_utc(),
    )
}

/// Every session from [`BACKFILL_START`] that may be asked at `now` and is not `closed`, oldest
/// first. `calendar_uncovered` when the day before `now` is after the calendar's last day: every
/// day the answer depends on is at or before that day. The same code when the calendar starts
/// after [`BACKFILL_START`]: the sessions before its first day would be skipped unsaid.
pub fn missing(
    calendar: &Calendar,
    closed: &BTreeSet<NaiveDate>,
    now: DateTime<Utc>,
) -> Result<Vec<NaiveDate>, MarketError> {
    if calendar.first() > BACKFILL_START {
        return Err(MarketError::CalendarStartsLate {
            first: calendar.first(),
            start: BACKFILL_START,
        });
    }
    let today = now.date_naive();
    let sessions = calendar.sessions_through(today.pred_opt().unwrap_or(today))?;
    Ok(sessions
        .iter()
        .zip(sessions.iter().skip(SETTLE_SESSIONS))
        .filter(|(session, _)| **session >= BACKFILL_START && !closed.contains(session))
        .filter(|(_, last_waited_for)| {
            eligible_from(**last_waited_for).is_some_and(|from| from <= now)
        })
        .map(|(session, _)| *session)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const COMMITTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/sessions.json");
    const DAY: &str = "%Y-%m-%d";

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, DAY).unwrap_or_default()
    }

    /// The newest session that may be asked at `now`, under the committed calendar.
    fn newest_at(now: &str) -> Result<Option<String>, Box<dyn std::error::Error>> {
        let calendar = crate::calendar::read(Path::new(COMMITTED))?;
        let asked = missing(&calendar, &BTreeSet::new(), now.parse()?)?;
        Ok(asked.last().map(|day| day.format(DAY).to_string()))
    }

    /// Monday 2026-12-14 waits for the 15th, 16th and 17th; Thursday the 17th for a weekend;
    /// Monday 2026-11-23 for Thanksgiving, so it opens on a Saturday. Mutations 2026-12-28, each
    /// red here: `<=` made `<` at 08:00; `SETTLE_SESSIONS` 2; the fetch hour 9.
    #[test]
    fn a_session_may_be_asked_from_0800_utc_the_day_after_its_third_later_session() -> TestResult {
        assert_eq!(
            [
                newest_at("2026-12-18T07:59:59.999999Z")?,
                newest_at("2026-12-18T08:00:00Z")?,
                newest_at("2026-12-23T07:59:59Z")?,
                newest_at("2026-12-23T08:00:00Z")?,
                newest_at("2026-11-28T07:59:59Z")?,
                newest_at("2026-11-28T08:00:00Z")?,
            ]
            .map(Option::unwrap_or_default),
            [
                "2026-12-11",
                "2026-12-14",
                "2026-12-16",
                "2026-12-17",
                "2026-11-20",
                "2026-11-23"
            ]
        );
        Ok(())
    }

    /// 486 sessions may be asked at 2026-12-27T10:10Z (the step's plan, counted 2026-12-27).
    /// Mutations 2026-12-28, each red here: a closed session kept; the list newest first.
    #[test]
    fn what_is_missing_is_every_session_that_may_be_asked_and_is_not_closed_oldest_first(
    ) -> TestResult {
        let calendar = crate::calendar::read(Path::new(COMMITTED))?;
        let now: DateTime<Utc> = "2026-12-27T10:10:00Z".parse()?;
        let all = missing(&calendar, &BTreeSet::new(), now)?;
        let closed: BTreeSet<NaiveDate> = [day("2025-01-15"), day("2026-12-18")].into();
        let left = missing(&calendar, &closed, now)?;
        assert_eq!(
            (
                all.len(),
                all.is_sorted(),
                all.last().copied(),
                left.len(),
                left.first().copied(),
                left.last().copied()
            ),
            (
                486,
                true,
                Some(day("2026-12-21")),
                484,
                Some(day("2025-01-16")),
                Some(day("2026-12-21"))
            )
        );
        Ok(())
    }

    /// The calendar holds 8 sessions before the start. Mutation 2026-12-28, the start ignored:
    /// red here.
    #[test]
    fn no_session_before_the_backfills_start_is_asked() -> TestResult {
        let calendar = crate::calendar::read(Path::new(COMMITTED))?;
        let before = missing(&calendar, &BTreeSet::new(), "2025-01-18T08:00:00Z".parse()?)?;
        let asked = missing(&calendar, &BTreeSet::new(), "2025-01-22T08:00:00Z".parse()?)?;
        assert_eq!((before, asked), (Vec::new(), vec![day("2025-01-15")]));
        Ok(())
    }

    /// A calendar from the start plans its first session; one from the session after it would
    /// plan that one alone and exit 0. Mutation 2026-12-28, the first day not asked: red here.
    #[test]
    fn a_calendar_that_starts_after_the_backfills_start_is_refused() -> TestResult {
        let temp = tempfile::TempDir::new()?;
        let mut read = Vec::new();
        for first in ["2025-01-15", "2025-01-16"] {
            let path = temp.path().join(first);
            std::fs::write(
                &path,
                format!(
                    r#"{{"schema": "marketvault.sessions/1", "first": "{first}", "last": "2025-12-31", "holidays": [], "exceptions": []}}"#
                ),
            )?;
            let calendar = crate::calendar::read(&path)?;
            read.push(
                missing(&calendar, &BTreeSet::new(), "2025-01-24T10:10:00Z".parse()?)
                    .map(|asked| asked.first().copied())
                    .map_err(|why| (why.code().name(), why.to_string())),
            );
        }
        assert_eq!(
            read,
            vec![
                Ok(Some(day("2025-01-15"))),
                Err((
                    "calendar_uncovered",
                    "the session calendar starts 2025-01-16, after the backfill's start \
                     2025-01-15: pass one that starts by then"
                        .to_owned()
                ))
            ]
        );
        Ok(())
    }

    /// The first run that stops is the one of 2028-01-02. Mutations 2026-12-28, each red here:
    /// `calendar_uncovered` read as "no session"; the day itself asked of the calendar, not the
    /// day before.
    #[test]
    fn a_run_that_needs_a_day_past_the_calendar_is_calendar_uncovered() -> TestResult {
        let calendar = crate::calendar::read(Path::new(COMMITTED))?;
        let at = |now: &str| -> Result<Result<usize, &'static str>, chrono::ParseError> {
            Ok(missing(&calendar, &BTreeSet::new(), now.parse()?)
                .map(|asked| asked.len())
                .map_err(|why| why.code().name()))
        };
        assert_eq!(
            (at("2028-01-01T23:59:59Z")?, at("2028-01-02T00:00:00Z")?),
            (Ok(741), Err("calendar_uncovered"))
        );
        Ok(())
    }
}
