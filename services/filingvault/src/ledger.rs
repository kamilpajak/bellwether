//! `filingvault ledger check --at`: which index days were asked and are complete, and which
//! filings are open, as of an instant (architecture.md section 12.2, "What complete means").
//! Read-only and lease-free. Exit 1 is "the answer is no": a forward day is not asked, not yet
//! listed, rewritten since it was read, or open; no collect run had started by `--at`; or no
//! usable listing was held by it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Datelike, Days, NaiveDate, Utc, Weekday};
use rusqlite::Connection;
use sec_edgar::{listed_writes, Quarter};
use serde_json::{json, Value};
use vault_core::blobs::BlobStore;

use crate::collect::{instant, merge, Writes};
use crate::discover::{day_states, rewritten_days, DayState, BODY_LIMIT};
use crate::error::FilingsError;
use crate::holidays::Holidays;
use crate::rules::Rules;
use crate::store;

pub const LEDGER_SCHEMA: &str = "filingvault.ledger/1";
/// A forward day is owed once this many days have passed after it (section 12.2's metric).
pub const FORWARD_GRACE_DAYS: u64 = 3;
pub const ANSWER_IS_NO: u8 = 1;

#[derive(Debug, Clone)]
pub struct Asked {
    pub at: DateTime<Utc>,
    pub store: PathBuf,
    pub rules: Rules,
    /// The weekdays SEC writes no index on; a forward day outside its years is an error.
    pub holidays: Holidays,
    /// How many open filings the report lists; `open_filings.count` counts them all.
    pub limit: usize,
}

#[derive(Debug)]
pub struct Checked {
    pub report: Value,
    pub exit: u8,
}

/// Per day: the listings rows first listed by an attempt closed by `at`.
#[derive(Debug, Default)]
struct Rows {
    listed: u32,
    by_form: BTreeMap<String, u32>,
    late: u32,
    listed_later: u32,
    accessions: BTreeSet<String>,
}

/// The first and the last day of the unbroken run of complete days ending at the newest listed
/// one, or `None` when that day is not complete. `days` is oldest first.
fn complete_run(days: &[(NaiveDate, bool)]) -> Option<(NaiveDate, NaiveDate)> {
    let (through, _) = days.last().filter(|(_, complete)| *complete)?;
    let (from, _) = days
        .iter()
        .rev()
        .take_while(|(_, complete)| *complete)
        .last()?;
    Some((*from, *through))
}

pub fn check(asked: &Asked, now: DateTime<Utc>) -> Result<Checked, FilingsError> {
    if asked.at > now {
        return Err(FilingsError::Usage(format!(
            "--at {} is after now, {}",
            store::stamp(asked.at),
            store::stamp(now)
        )));
    }
    let db = store::open_read(&asked.store)?;
    let blobs = BlobStore::new(asked.store.join(store::BLOBS), store::WRITE_POLICY);
    let until = store::stamp(asked.at);
    let at_date = asked.at.date_naive();
    let forward_from = match store::collect_starts(&db, Some(&until))?.first() {
        Some(started) => Some(instant(started)?.date_naive()),
        None => None,
    };
    let mut listed: BTreeMap<NaiveDate, String> = BTreeMap::new();
    let mut newest_named: BTreeMap<String, NaiveDate> = BTreeMap::new();
    let mut usable_listings = 0_u32;
    let mut writes = Writes::new();
    for held in store::held_listings(&db, Some(&until))? {
        usable_listings += u32::from(held.usable);
        let days = listed_writes(&store::read_blob(&blobs, &held.blob)?).map_err(|why| {
            FilingsError::Unparseable {
                what: format!("the stored listing of {}", held.quarter),
                why: why.to_string(),
            }
        })?;
        for (day, _) in &days {
            let day = *day;
            let newest = newest_named.entry(held.quarter.clone()).or_insert(day);
            *newest = (*newest).max(day);
            if day < at_date {
                listed.insert(day, held.quarter.clone());
            }
        }
        merge(&mut writes, days);
    }
    let attempts = store::index_attempts(&db, Some(&until))?;
    let states = day_states(&attempts, &asked.rules.forms, BODY_LIMIT);
    let rewritten = rewritten_days(&writes, &attempts)?;
    let rows = rows_by_day(&db, &until, &attempts)?;
    let closed = store::closed_filings_at(&db, &until)?;
    let owed = |day: NaiveDate| {
        forward_from
            .is_some_and(|from| day >= from && day + Days::new(FORWARD_GRACE_DAYS) < at_date)
    };
    let unlisted = |day: NaiveDate| -> Result<bool, FilingsError> {
        let holiday = asked.holidays.holds(day)?;
        Ok(!matches!(day.weekday(), Weekday::Sat | Weekday::Sun)
            && !listed.contains_key(&day)
            && newest_named
                .get(&Quarter::of(day).label())
                .is_none_or(|named| *named < day)
            && !holiday)
    };
    let mut forward_unlisted = 0_u32;
    for day in forward_from
        .iter()
        .flat_map(|from| from.iter_days().take_while(|day| owed(*day)))
    {
        forward_unlisted += u32::from(unlisted(day)?);
    }
    let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
    let mut forward_unasked = 0_u32;
    let mut forward_rewritten = 0_u32;
    let mut data_day_mismatch = 0_u32;
    let (mut complete_days, mut open_days, mut forward_open) = (0_u32, 0_u32, 0_u32);
    let mut completeness = Vec::with_capacity(listed.len());
    let mut day_rows = Vec::with_capacity(listed.len());
    for (day, quarter) in &listed {
        let state = states.get(day).copied().unwrap_or(DayState::Unasked);
        *counts.entry(state.name()).or_default() += 1;
        let forward = owed(*day);
        if forward && state != DayState::Asked {
            forward_unasked += 1;
        }
        if forward && state == DayState::Asked && rewritten.contains(day) {
            forward_rewritten += 1;
        }
        let none = Rows::default();
        let held = rows.get(day).unwrap_or(&none);
        let open = held
            .accessions
            .iter()
            .filter(|accession| !closed.contains(*accession))
            .count();
        let is_asked = state == DayState::Asked;
        let complete = is_asked && !rewritten.contains(day) && open == 0;
        let is_open = is_asked && open > 0;
        complete_days += u32::from(complete);
        open_days += u32::from(is_open);
        forward_open += u32::from(forward && is_open);
        completeness.push((*day, complete));
        let of_day: Vec<&store::IndexAttempt> = attempts
            .iter()
            .filter(|attempt| attempt.day == *day)
            .collect();
        let last = of_day.last();
        let answered = of_day
            .iter()
            .rev()
            .find(|attempt| matches!(attempt.verdict.as_deref(), Some("usable" | "empty")));
        if answered.is_some_and(|attempt| attempt.data_day != Some(*day)) {
            data_day_mismatch += 1;
        }
        day_rows.push(json!({
            "index_day": store::day_text(*day),
            "quarter": quarter,
            "state": state.name(),
            "complete": complete,
            "open_filings": open,
            "forward": forward,
            "rewritten": rewritten.contains(day),
            "attempts": of_day.len(),
            "last_attempt": last.map(|attempt| json!({
                "outcome": attempt.outcome,
                "verdict": attempt.verdict,
                "status": attempt.status,
            })),
            "last_modified": match last {
                Some(attempt) => store::stored_last_modified(attempt.headers.as_deref())?,
                None => None,
            },
            "last_data_received": answered.and_then(|attempt| attempt.data_day.map(store::day_text)),
            "listed_rows": held.listed,
            "by_form": held.by_form,
            "late": held.late,
            "listed_later": held.listed_later,
        }));
    }
    let by_state: BTreeMap<&str, u32> = DayState::ALL
        .map(|state| (state.name(), counts.get(state.name()).copied().unwrap_or(0)))
        .into_iter()
        .collect();
    let (raw, stored): (Option<i64>, Option<i64>) = db.query_row(
        "SELECT sum(bytes), sum(stored_bytes) FROM blobs
          WHERE digest IN (SELECT raw_blob FROM attempts WHERE closed_at <= ?1)",
        [&until],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let last_run = store::last_run(&db, &until)?;
    let open = store::open_filings_at(&db, &until, &closed)?;
    let mut listed_open = Vec::with_capacity(open.len().min(asked.limit));
    for filing in open.iter().take(asked.limit) {
        listed_open.push(json!({
            "accession": filing.accession,
            "index_day": filing.index_day,
            "form": filing.form,
            "lowest_cik": filing.lowest_cik,
            "manifest_attempt": store::last_manifest_attempt(&db, &filing.accession, &until)?,
            "manifest": store::filed_at(&db, &filing.accession, &until)?,
        }));
    }
    let exit = if forward_from.is_none()
        || usable_listings == 0
        || forward_unasked > 0
        || forward_rewritten > 0
        || forward_unlisted > 0
        || forward_open > 0
    {
        ANSWER_IS_NO
    } else {
        0
    };
    let window = complete_run(&completeness);
    let report = json!({
        "schema": LEDGER_SCHEMA,
        "at": until,
        "forms": asked.rules.forms,
        "forward_from": forward_from.map(store::day_text),
        "days": by_state,
        "forward_unasked": forward_unasked,
        "forward_unlisted": forward_unlisted,
        "forward_rewritten": forward_rewritten,
        "forward_open": forward_open,
        "complete_days": complete_days,
        "open_days": open_days,
        "complete_from": window.map(|(from, _)| store::day_text(from)),
        "complete_through": window.map(|(_, through)| store::day_text(through)),
        "usable_listings": usable_listings,
        "last_data_received_mismatch": data_day_mismatch,
        "listed_rows": rows.values().map(|held| held.listed).sum::<u32>(),
        "per_day": day_rows,
        "blob_raw_bytes": raw.unwrap_or(0),
        "blob_stored_bytes": stored.unwrap_or(0),
        "last_run": last_run,
        "open_filings": {"count": open.len(), "limit": asked.limit, "filings": listed_open},
        "exit": exit,
    });
    Ok(Checked { report, exit })
}

/// The listings rows first listed by an attempt closed by `until`, counted per day; a row is
/// `listed_later` when its first attempt came after the day's first usable one.
fn rows_by_day(
    db: &Connection,
    until: &str,
    attempts: &[store::IndexAttempt],
) -> Result<BTreeMap<NaiveDate, Rows>, FilingsError> {
    let mut first_usable: BTreeMap<NaiveDate, i64> = BTreeMap::new();
    for attempt in attempts
        .iter()
        .filter(|attempt| attempt.verdict.as_deref() == Some("usable"))
    {
        first_usable.entry(attempt.day).or_insert(attempt.seq);
    }
    let mut statement = db.prepare(
        "SELECT l.index_day, l.form, l.filed_day, l.first_seq, l.accession
           FROM listings l JOIN attempts a ON a.seq = l.first_seq
          WHERE a.closed_at <= ?1",
    )?;
    let found = statement
        .query_map([until], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut by_day: BTreeMap<NaiveDate, Rows> = BTreeMap::new();
    for (day, form, filed, first_seq, accession) in found {
        let day = store::day_of(&day)?;
        let held = by_day.entry(day).or_default();
        held.listed += 1;
        held.accessions.insert(accession);
        *held.by_form.entry(form).or_default() += 1;
        if store::day_of(&filed)? != day {
            held.late += 1;
        }
        if first_usable
            .get(&day)
            .is_some_and(|first| first_seq > *first)
        {
            held.listed_later += 1;
        }
    }
    Ok(by_day)
}
