//! The holiday list `ledger check` reads: the federal holidays of 5 U.S.C. 6103(a) on the days
//! they are observed, for the years the file names (architecture.md section 12.2, "unlisted").
//! A day outside those years is an error, never "no holiday". Since schema 2 the file also lists
//! closures by executive order, each with its source; `ledger check` counts a forward weekday
//! that is a closure in `forward_closed`, not in `forward_unlisted` (section 12.2).

use std::collections::BTreeSet;
use std::path::Path;

use chrono::{Datelike, NaiveDate, Weekday};
use serde_json::Value;

use crate::error::FilingsError;

pub const HOLIDAYS_SCHEMA: &str = "filingvault.holidays/2";
const KEYS: [&str; 5] = ["schema", "first_year", "last_year", "days", "closures"];
const CLOSURE_KEYS: [&str; 2] = ["day", "source"];
const DAY: &str = "%Y-%m-%d";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holidays {
    first_year: i32,
    last_year: i32,
    days: BTreeSet<NaiveDate>,
    closures: BTreeSet<NaiveDate>,
}

impl Holidays {
    /// Whether `day` is a listed closure by executive order. Read only after [`Self::holds`]
    /// answered for the same day, so a year the file does not cover has already aborted.
    #[must_use]
    pub fn closed(&self, day: NaiveDate) -> bool {
        self.closures.contains(&day)
    }

    /// Whether `day` is a listed holiday; `holidays_uncovered` for a day of a year the file does
    /// not cover, which is the reminder to extend it.
    pub fn holds(&self, day: NaiveDate) -> Result<bool, FilingsError> {
        if (self.first_year..=self.last_year).contains(&day.year()) {
            Ok(self.days.contains(&day))
        } else {
            Err(FilingsError::HolidaysUncovered {
                day,
                first_year: self.first_year,
                last_year: self.last_year,
            })
        }
    }
}

/// An absent file is `input_absent`; anything this reader cannot take whole, a day outside the
/// years named included, is `input_unparseable`.
pub fn read(path: &Path) -> Result<Holidays, FilingsError> {
    let text = match std::fs::read(path) {
        Ok(text) => text,
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            return Err(FilingsError::Absent(path.to_path_buf()))
        }
        Err(why) => return Err(why.into()),
    };
    let refused = |why: String| FilingsError::Unparseable {
        what: path.display().to_string(),
        why,
    };
    let read: Value = serde_json::from_slice(&text).map_err(|why| refused(why.to_string()))?;
    let object = read
        .as_object()
        .ok_or_else(|| refused("not an object".to_owned()))?;
    if let Some(extra) = object.keys().find(|key| !KEYS.contains(&key.as_str())) {
        return Err(refused(format!("unknown key {extra}")));
    }
    if read["schema"] != HOLIDAYS_SCHEMA {
        return Err(refused(format!("schema is not {HOLIDAYS_SCHEMA}")));
    }
    let year = |key: &str| {
        read[key]
            .as_i64()
            .and_then(|year| i32::try_from(year).ok())
            .ok_or_else(|| refused(format!("{key} is not a year")))
    };
    let (first_year, last_year) = (year("first_year")?, year("last_year")?);
    if first_year > last_year {
        return Err(refused(format!("{first_year} is after {last_year}")));
    }
    let mut days = BTreeSet::new();
    for listed in read["days"]
        .as_array()
        .ok_or_else(|| refused("days is not a list".to_owned()))?
    {
        let day = listed
            .as_str()
            .and_then(|text| NaiveDate::parse_from_str(text, DAY).ok())
            .ok_or_else(|| refused(format!("{listed} is not a day")))?;
        if !(first_year..=last_year).contains(&day.year()) {
            return Err(refused(format!(
                "{day} is outside {first_year} to {last_year}"
            )));
        }
        days.insert(day);
    }
    let mut closures = BTreeSet::new();
    for listed in read["closures"]
        .as_array()
        .ok_or_else(|| refused("closures is not a list".to_owned()))?
    {
        let entry = listed
            .as_object()
            .ok_or_else(|| refused(format!("{listed} is not a closure")))?;
        if let Some(extra) = entry
            .keys()
            .find(|key| !CLOSURE_KEYS.contains(&key.as_str()))
        {
            return Err(refused(format!("unknown closure key {extra}")));
        }
        let day = listed["day"]
            .as_str()
            .and_then(|text| NaiveDate::parse_from_str(text, DAY).ok())
            .ok_or_else(|| refused(format!("{listed} names no day")))?;
        if listed["source"].as_str().is_none_or(str::is_empty) {
            return Err(refused(format!("the closure {day} names no source")));
        }
        let refusal = if !(first_year..=last_year).contains(&day.year()) {
            Some("is outside the file's years")
        } else if matches!(day.weekday(), Weekday::Sat | Weekday::Sun) {
            Some("is a weekend day")
        } else if days.contains(&day) {
            Some("is a statute holiday")
        } else if !closures.insert(day) {
            Some("is listed twice")
        } else {
            None
        };
        if let Some(why) = refusal {
            return Err(refused(format!("the closure {day} {why}")));
        }
    }
    Ok(Holidays {
        first_year,
        last_year,
        days,
        closures,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMITTED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/rules/holidays.json");

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, DAY).unwrap_or_default()
    }

    fn nth(year: i32, month: u32, weekday: Weekday, n: u8) -> Option<NaiveDate> {
        NaiveDate::from_weekday_of_month_opt(year, month, weekday, n)
    }

    /// 5 U.S.C. 6103(a), a Saturday observed on the Friday before and a Sunday on the Monday
    /// after (6103(b) and Executive Order 11582).
    fn of_year(year: i32) -> Vec<NaiveDate> {
        let observed = |month, on| {
            NaiveDate::from_ymd_opt(year, month, on).and_then(|day| match day.weekday() {
                Weekday::Sat => day.pred_opt(),
                Weekday::Sun => day.succ_opt(),
                _ => Some(day),
            })
        };
        let last_monday_of_may =
            nth(year, 5, Weekday::Mon, 5).or_else(|| nth(year, 5, Weekday::Mon, 4));
        [
            observed(1, 1),
            nth(year, 1, Weekday::Mon, 3),
            nth(year, 2, Weekday::Mon, 3),
            last_monday_of_may,
            observed(6, 19),
            observed(7, 4),
            nth(year, 9, Weekday::Mon, 1),
            nth(year, 10, Weekday::Mon, 2),
            observed(11, 11),
            nth(year, 11, Weekday::Thu, 4),
            observed(12, 25),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// The committed list is the statute's for every year it names, and holds the two weekdays
    /// SEC wrote no index on in 2026 Q4 to 11-12 (`probes/observation_lag/quarter_index.2026Q4.json`).
    /// Mutation 2026-11-27, 2027-12-31 dropped from the file: red here.
    #[test]
    fn the_committed_list_is_the_statutes_and_holds_the_measured_days() {
        let read = read(Path::new(COMMITTED));
        let built: BTreeSet<NaiveDate> = (2024..=2029)
            .flat_map(of_year)
            .filter(|day| (2025..=2028).contains(&day.year()))
            .collect();
        let held = |text: &str| read.as_ref().ok().map(|list| list.holds(day(text)).ok());
        assert_eq!(
            (
                read.as_ref().ok().map(|list| list.days.clone()),
                held("2026-10-12"),
                held("2026-11-11"),
                held("2027-12-31"),
            ),
            (
                Some(built),
                Some(Some(true)),
                Some(Some(true)),
                Some(Some(true))
            )
        );
    }

    /// A missing file, a file this reader cannot take, a listed day outside its years, and a day
    /// asked outside them each abort with a named code, never "no holiday" (R6). Mutations
    /// 2026-11-27, each red here: the year check of `holds` dropped; that of `read` dropped.
    #[test]
    fn a_missing_unreadable_or_uncovered_list_is_a_named_error() -> Result<(), std::io::Error> {
        let temp = tempfile::TempDir::new()?;
        let write = |name: &str, text: &str| -> Result<std::path::PathBuf, std::io::Error> {
            let path = temp.path().join(name);
            std::fs::write(&path, text)?;
            Ok(path)
        };
        let head =
            format!(r#""schema": "{HOLIDAYS_SCHEMA}", "first_year": 2026, "last_year": 2026"#);
        let outside = write(
            "outside.json",
            &format!(r#"{{{head}, "days": ["2027-01-01"], "closures": []}}"#),
        )?;
        let unread = write(
            "unread.json",
            &format!(r#"{{{head}, "days": ["2026-1-x"], "closures": []}}"#),
        )?;
        let good = write(
            "good.json",
            &format!(r#"{{{head}, "days": ["2026-01-01"], "closures": []}}"#),
        )?;
        let code = |read: Result<Holidays, FilingsError>| read.err().map(|why| why.code().name());
        let asked = read(&good).map(|list| list.holds(day("2027-01-01")).map_err(|why| why.code()));
        assert_eq!(
            (
                code(read(&temp.path().join("absent.json"))),
                code(read(&unread)),
                code(read(&outside)),
                asked
                    .ok()
                    .map(|held| held.map_err(crate::error::ErrorCode::name)),
            ),
            (
                Some("input_absent"),
                Some("input_unparseable"),
                Some("input_unparseable"),
                Some(Err("holidays_uncovered"))
            )
        );
        Ok(())
    }

    /// An unknown key, another schema, years out of order and a missing year each refuse the
    /// list. Mutations 2026-11-27, each check dropped alone, and the missing year read as 2026:
    /// red here.
    #[test]
    fn a_list_of_another_shape_is_unparseable() -> Result<(), std::io::Error> {
        let temp = tempfile::TempDir::new()?;
        let head = format!(r#""schema": "{HOLIDAYS_SCHEMA}""#);
        let bodies = [
            format!(r#"{{{head}, "first_year": 2026, "last_year": 2026, "days": [], "closures": [], "extra": 1}}"#),
            r#"{"schema": "filingvault.holidays/9", "first_year": 2026, "last_year": 2026, "days": [], "closures": []}"#.to_owned(),
            format!(r#"{{{head}, "first_year": 2027, "last_year": 2026, "days": [], "closures": []}}"#),
            format!(r#"{{{head}, "last_year": 2026, "days": [], "closures": []}}"#),
            r#"{"schema": "filingvault.holidays/1", "first_year": 2026, "last_year": 2026, "days": []}"#.to_owned(),
            format!(r#"{{{head}, "first_year": 2026, "last_year": 2026, "days": []}}"#),
        ];
        let mut codes = Vec::new();
        for (n, body) in bodies.iter().enumerate() {
            let path = temp.path().join(format!("{n}.json"));
            std::fs::write(&path, body)?;
            codes.push(read(&path).err().map(|why| why.code().name()));
        }
        assert_eq!(codes, vec![Some("input_unparseable"); 6]);
        Ok(())
    }

    /// The committed closures are the days of section 12.2's citations that fall in the file's
    /// years: 2024-12-24 is before 2025.
    #[test]
    fn the_committed_closures_are_the_cited_orders_days() {
        let read = read(Path::new(COMMITTED));
        assert_eq!(
            read.ok().map(|list| list.closures),
            Some(["2025-01-09", "2025-12-24", "2025-12-26"].map(day).into())
        );
    }

    /// A closure on a weekend, on a statute day, outside the years, twice, with no source, or
    /// with a key the schema does not name refuses the list whole, never "no closure"; a good
    /// one is read. Mutations 2026-12-01, each check of `read` dropped alone: red here.
    #[test]
    fn a_closure_the_reader_cannot_take_refuses_the_list() -> Result<(), std::io::Error> {
        let temp = tempfile::TempDir::new()?;
        let head = format!(
            r#""schema": "{HOLIDAYS_SCHEMA}", "first_year": 2026, "last_year": 2026, "days": ["2026-12-25"]"#
        );
        let source = r#""source": "https://www.federalregister.gov/d/x""#;
        let closures = [
            format!(r#"{{"day": "2026-12-26", {source}}}"#),
            format!(r#"{{"day": "2026-12-25", {source}}}"#),
            format!(r#"{{"day": "2027-01-04", {source}}}"#),
            format!(r#"{{"day": "2026-12-24", {source}}}, {{"day": "2026-12-24", {source}}}"#),
            r#"{"day": "2026-12-24"}"#.to_owned(),
            r#"{"day": "2026-12-24", "source": ""}"#.to_owned(),
            format!(r#"{{"day": "2026-12-24", {source}, "note": 1}}"#),
            format!(r#"{{"day": "2026-12-24", {source}}}"#),
        ];
        let mut read_back = Vec::new();
        for (n, listed) in closures.iter().enumerate() {
            let path = temp.path().join(format!("{n}.json"));
            std::fs::write(&path, format!(r#"{{{head}, "closures": [{listed}]}}"#))?;
            read_back.push(match read(&path) {
                Ok(list) => Ok(list.closed(day("2026-12-24"))),
                Err(why) => Err(why.code().name()),
            });
        }
        let mut expected = vec![Err("input_unparseable"); 7];
        expected.push(Ok(true));
        assert_eq!(read_back, expected);
        Ok(())
    }
}
