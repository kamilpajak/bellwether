//! The session calendar a run plans under: a committed file of the NYSE's full-day closures
//! between a first and a last day (architecture.md section 13.4). A session is a weekday in that
//! range that is no closure; a day after the range is an error, never "no session".

use std::collections::BTreeSet;
use std::path::Path;

use chrono::{Datelike, NaiveDate, Weekday};
use serde_json::Value;

use crate::error::MarketError;

pub const SESSIONS_SCHEMA: &str = "marketvault.sessions/1";
const KEYS: [&str; 5] = ["schema", "first", "last", "holidays", "exceptions"];
const EXCEPTION_KEYS: [&str; 2] = ["day", "source"];
const DAY: &str = "%Y-%m-%d";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Calendar {
    first: NaiveDate,
    last: NaiveDate,
    /// The closures the exchange's holiday rule gives.
    holidays: BTreeSet<NaiveDate>,
    /// Every other full-day closure, each listed with its source.
    exceptions: BTreeSet<NaiveDate>,
    sha256: String,
}

impl Calendar {
    #[must_use]
    pub const fn first(&self) -> NaiveDate {
        self.first
    }

    #[must_use]
    pub const fn last(&self) -> NaiveDate {
        self.last
    }

    /// The digest of the file's bytes: what a run row and a report name the calendar by.
    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Every session up to `day`, oldest first; `calendar_uncovered` when `day` is after the
    /// file's last day, which is the reminder to extend it.
    pub fn sessions_through(&self, day: NaiveDate) -> Result<Vec<NaiveDate>, MarketError> {
        if day > self.last {
            return Err(MarketError::CalendarUncovered {
                day,
                last: self.last,
            });
        }
        Ok(self
            .first
            .iter_days()
            .take_while(|listed| *listed <= day)
            .filter(|listed| !is_weekend(*listed))
            .filter(|listed| !self.holidays.contains(listed) && !self.exceptions.contains(listed))
            .collect())
    }
}

fn is_weekend(day: NaiveDate) -> bool {
    matches!(day.weekday(), Weekday::Sat | Weekday::Sun)
}

/// An absent file is `input_absent`; anything this reader cannot take whole is
/// `input_unparseable`.
pub fn read(path: &Path) -> Result<Calendar, MarketError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            return Err(MarketError::Absent(path.to_path_buf()))
        }
        Err(why) => return Err(why.into()),
    };
    let refused = |why: String| MarketError::Unparseable {
        what: path.display().to_string(),
        why,
    };
    let read: Value = serde_json::from_slice(&bytes).map_err(|why| refused(why.to_string()))?;
    let members = read
        .as_object()
        .ok_or_else(|| refused("not an object".to_owned()))?;
    if let Some(extra) = members.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(refused(format!("unknown key {extra}")));
    }
    if read["schema"] != SESSIONS_SCHEMA {
        return Err(refused(format!("schema is not {SESSIONS_SCHEMA}")));
    }
    let day_of = |listed: &Value| {
        listed
            .as_str()
            .and_then(|text| NaiveDate::parse_from_str(text, DAY).ok())
            .ok_or_else(|| refused(format!("{listed} is not a day")))
    };
    let (first, last) = (day_of(&read["first"])?, day_of(&read["last"])?);
    if first > last {
        return Err(refused(format!("{first} is after {last}")));
    }
    let list = |key: &str| {
        read[key]
            .as_array()
            .ok_or_else(|| refused(format!("{key} is not a list")))
    };
    let (mut holidays, mut exceptions) = (BTreeSet::new(), BTreeSet::new());
    for listed in list("holidays")? {
        let day = day_of(listed)?;
        let refusal = closure_refusal(day, first, last)
            .or_else(|| (!holidays.insert(day)).then_some("is listed twice"));
        if let Some(why) = refusal {
            return Err(refused(format!("the holiday {day} {why}")));
        }
    }
    for listed in list("exceptions")? {
        let entry = listed
            .as_object()
            .ok_or_else(|| refused(format!("{listed} is not an exception")))?;
        if let Some(extra) = entry
            .keys()
            .find(|key| !EXCEPTION_KEYS.contains(&key.as_str()))
        {
            return Err(refused(format!("unknown exception key {extra}")));
        }
        let day = day_of(&listed["day"])?;
        let refusal = closure_refusal(day, first, last).or_else(|| {
            if listed["source"].as_str().is_none_or(str::is_empty) {
                Some("names no source")
            } else if holidays.contains(&day) {
                Some("is a rule holiday")
            } else {
                (!exceptions.insert(day)).then_some("is listed twice")
            }
        });
        if let Some(why) = refusal {
            return Err(refused(format!("the exception {day} {why}")));
        }
    }
    Ok(Calendar {
        first,
        last,
        holidays,
        exceptions,
        sha256: canon::FileDigest::of(&bytes).hex().to_owned(),
    })
}

/// Why a listed closure cannot be one: it is outside the file's range or no weekday.
fn closure_refusal(day: NaiveDate, first: NaiveDate, last: NaiveDate) -> Option<&'static str> {
    if day < first || day > last {
        Some("is outside the file's range")
    } else if is_weekend(day) {
        Some("is a weekend day")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMITTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/sessions.json");
    /// Sessions of the committed file, 2025-01-02 to 2027-12-31: 782 weekdays less 29 rule
    /// holidays and 1 exception, counted 2026-12-27 by the step's plan and again by this test.
    const COMMITTED_SESSIONS: usize = 752;
    /// The 9 days section 10's probes measured with rows.
    const MEASURED_SESSIONS: [&str; 9] = [
        "2025-01-15",
        "2025-05-30",
        "2026-11-30",
        "2026-12-01",
        "2026-12-02",
        "2026-12-03",
        "2026-12-04",
        "2026-12-07",
        "2026-12-08",
    ];

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, DAY).unwrap_or_default()
    }

    fn nth(year: i32, month: u32, weekday: Weekday, n: u8) -> Option<NaiveDate> {
        NaiveDate::from_weekday_of_month_opt(year, month, weekday, n)
    }

    /// Easter Sunday of the Gregorian calendar, by the anonymous (Meeus/Jones/Butcher) algorithm.
    fn easter(year: i32) -> Option<NaiveDate> {
        let (a, b, c) = (year % 19, year / 100, year % 100);
        let (d, e) = (b / 4, b % 4);
        let g = (b - (b + 8) / 25 + 1) / 3;
        let h = (19 * a + b - d - g + 15) % 30;
        let l = (32 + 2 * e + 2 * (c / 4) - h - c % 4) % 7;
        let m = (a + 11 * h + 22 * l) / 451;
        let month = u32::try_from((h + l - 7 * m + 114) / 31).ok()?;
        let on = u32::try_from((h + l - 7 * m + 114) % 31 + 1).ok()?;
        NaiveDate::from_ymd_opt(year, month, on)
    }

    /// The exchange's holiday rule: a Saturday holiday closes the Friday before unless that Friday
    /// ends a month, a Sunday holiday the Monday after. Its days of 2025 to 2027 equal the exchange's
    /// own releases, read 2026-12-28 (architecture.md section 13.8, "Step 3a-2 as built").
    fn of_year(year: i32) -> Vec<NaiveDate> {
        let observed = |month, on| {
            let day = NaiveDate::from_ymd_opt(year, month, on)?;
            match day.weekday() {
                Weekday::Sat => day.pred_opt().filter(|friday| friday.month() == month),
                Weekday::Sun => day.succ_opt(),
                _ => Some(day),
            }
        };
        let last_monday_of_may =
            nth(year, 5, Weekday::Mon, 5).or_else(|| nth(year, 5, Weekday::Mon, 4));
        let good_friday = easter(year).and_then(|sunday| sunday.pred_opt()?.pred_opt());
        [
            observed(1, 1),
            nth(year, 1, Weekday::Mon, 3),
            nth(year, 2, Weekday::Mon, 3),
            good_friday,
            last_monday_of_may,
            observed(6, 19),
            observed(7, 4),
            nth(year, 9, Weekday::Mon, 1),
            nth(year, 11, Weekday::Thu, 4),
            observed(12, 25),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// Mutations 2026-12-28, each red here: a holiday removed from the file; a weekday added;
    /// 2027-12-31 added; Good Friday 2026 moved a week; 2026-12-07, a measured session, listed;
    /// in the rule, a Saturday New Year's Day closing the Friday before, and no Good Friday.
    #[test]
    fn the_committed_holidays_are_the_nyse_rules_days_and_hold_the_measured_sessions() {
        let read = read(Path::new(COMMITTED));
        let sessions = read
            .as_ref()
            .ok()
            .and_then(|calendar| calendar.sessions_through(calendar.last()).ok())
            .unwrap_or_default();
        let built: Option<BTreeSet<NaiveDate>> = read.as_ref().ok().map(|calendar| {
            (2024..=2028)
                .flat_map(of_year)
                .filter(|day| (calendar.first()..=calendar.last()).contains(day))
                .collect()
        });
        assert_eq!(
            (
                read.as_ref().ok().map(|calendar| calendar.holidays.clone()),
                MEASURED_SESSIONS.map(|text| sessions.contains(&day(text))),
                sessions.len(),
            ),
            (built, [true; 9], COMMITTED_SESSIONS)
        );
    }

    /// Section 13.4's one listed exception. Mutation 2026-12-28, the exception dropped from the
    /// file: red here and in the test above, by its count.
    #[test]
    fn the_committed_exception_is_the_day_of_mourning_and_is_no_session() {
        let read = read(Path::new(COMMITTED));
        let closed = read.as_ref().ok().and_then(|calendar| {
            let sessions = calendar.sessions_through(day("2025-01-10")).ok()?;
            Some(!sessions.contains(&day("2025-01-09")) && sessions.contains(&day("2025-01-10")))
        });
        assert_eq!(
            (read.ok().map(|calendar| calendar.exceptions), closed),
            (Some([day("2025-01-09")].into()), Some(true))
        );
    }

    /// A good file is read; an absent one is `input_absent`; each other shape is refused whole.
    /// Mutations 2026-12-28, each of the 11 checks of `read` dropped alone, and an absent file
    /// read as `io_failed`: red here.
    #[test]
    fn a_calendar_the_reader_cannot_take_whole_is_refused() -> Result<(), std::io::Error> {
        let temp = tempfile::TempDir::new()?;
        let head = format!(
            r#""schema": "{SESSIONS_SCHEMA}", "first": "2026-12-01", "last": "2026-12-31""#
        );
        let source = r#""source": "an announcement""#;
        let closures = [
            r#""holidays": ["2026-12-25"], "exceptions": [], "extra": 1"#.to_owned(),
            r#""holidays": ["2027-01-01"], "exceptions": []"#.to_owned(),
            r#""holidays": ["2026-12-26"], "exceptions": []"#.to_owned(),
            r#""holidays": ["2026-12-25", "2026-12-25"], "exceptions": []"#.to_owned(),
            r#""holidays": ["2026-12-x"], "exceptions": []"#.to_owned(),
            r#""holidays": ["2026-12-25"]"#.to_owned(),
            r#""holidays": ["2026-12-25"], "exceptions": [{"day": "2026-12-24"}]"#.to_owned(),
            r#""holidays": ["2026-12-25"], "exceptions": [{"day": "2026-12-24", "source": ""}]"#
                .to_owned(),
            format!(
                r#""holidays": ["2026-12-25"], "exceptions": [{{"day": "2026-12-25", {source}}}]"#
            ),
            format!(
                r#""holidays": [], "exceptions": [{{"day": "2026-12-24", {source}}}, {{"day": "2026-12-24", {source}}}]"#
            ),
            format!(r#""holidays": [], "exceptions": [{{"day": "2026-12-27", {source}}}]"#),
            format!(r#""holidays": [], "exceptions": [{{"day": "2026-11-30", {source}}}]"#),
            format!(
                r#""holidays": [], "exceptions": [{{"day": "2026-12-24", {source}, "note": 1}}]"#
            ),
        ];
        let mut bodies: Vec<String> = closures
            .iter()
            .map(|closures| format!("{{{head}, {closures}}}"))
            .collect();
        bodies.push(r#"{"schema": "marketvault.sessions/9", "first": "2026-12-01", "last": "2026-12-31", "holidays": [], "exceptions": []}"#.to_owned());
        bodies.push(format!(r#"{{"schema": "{SESSIONS_SCHEMA}", "first": "2026-12-31", "last": "2026-12-01", "holidays": [], "exceptions": []}}"#));
        bodies.push("[]".to_owned());
        bodies.push(format!(r#"{{{head}, "holidays": ["2026-12-25"], "exceptions": [{{"day": "2026-12-24", {source}}}]}}"#));
        let mut codes = Vec::new();
        for (n, body) in bodies.iter().enumerate() {
            let path = temp.path().join(format!("{n}.json"));
            std::fs::write(&path, body)?;
            codes.push(read(&path).err().map(|why| why.code().name()));
        }
        codes.push(
            read(&temp.path().join("absent.json"))
                .err()
                .map(|why| why.code().name()),
        );
        let mut expected = vec![Some("input_unparseable"); 16];
        expected.extend([None, Some("input_absent")]);
        assert_eq!(codes, expected);
        Ok(())
    }

    /// R6. Mutation 2026-12-28, a day after the last read as "no session": red here.
    #[test]
    fn a_day_after_the_files_last_is_calendar_uncovered_and_never_no_session() {
        let read = read(Path::new(COMMITTED));
        let through = |text: &str| {
            read.as_ref().ok().map(|calendar| {
                calendar
                    .sessions_through(day(text))
                    .map(|sessions| sessions.len())
                    .map_err(|why| why.code().name())
            })
        };
        assert_eq!(
            (
                through("2027-12-31"),
                through("2028-01-01"),
                through("2025-01-01")
            ),
            (
                Some(Ok(COMMITTED_SESSIONS)),
                Some(Err("calendar_uncovered")),
                Some(Ok(0))
            )
        );
    }
}
