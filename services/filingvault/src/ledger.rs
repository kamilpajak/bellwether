//! `filingvault ledger check --at`: which index days were asked and are complete, and which
//! filings are open, as of an instant (architecture.md section 12.2, "What complete means").
//! Read-only and lease-free. Exit 1 is "the answer is no": a forward day is not asked, not yet
//! listed, rewritten since it was read, or open; no collect run had started by `--at`; or no
//! usable listing was held by it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Datelike, Days, NaiveDate, Utc, Weekday};
use rusqlite::Connection;
use sec_edgar::{listed_writes, named_days, Quarter};
use serde_json::{json, Value};
use vault_core::blobs::BlobStore;

use crate::collect::{fill_start, instant, merge, Writes};
use crate::discover::{
    day_states, first_complete_reads, rewritten_days, DayState, BODY_LIMIT, DAILY_INDEX,
};
use crate::error::FilingsError;
use crate::holidays::Holidays;
use crate::rules::Rules;
use crate::store::{self, Known};

/// `/2` since 2026-12-02: `backfill_days_not_complete` is null with no collect run by `--at`.
pub const LEDGER_SCHEMA: &str = "filingvault.ledger/2";
/// `ledger check --format prometheus`: the gauges node-exporter reads (section 12.2's alerts).
pub const PROM_SCHEMA: &str = "filingvault.prom/1";
/// Each gauge is the report field of the same name, prefixed `filingvault_`.
pub const GAUGES: [&str; 8] = [
    "forward_days_not_complete",
    "listing_days_without_form_index",
    "forward_closed",
    "backfill_days_not_complete",
    "blob_raw_bytes",
    "blob_stored_bytes",
    "sections_cut_through_timestamp_seconds",
    "open_filings_failed_again",
];
/// An open filing counts in `open_filings_failed_again` once this many collect runs each closed a
/// `transient_failure` on it: one run asks every open filing again (section 12.2's alerts).
pub const FAILED_RUNS_AGAIN: u64 = 2;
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

/// What `ledger check` and `filings show` read of the listed days under one knowledge bound:
/// the one walk both take the window from (section 12.2, "What complete means").
struct Listed {
    /// The listed days the caller admits, each with its quarter.
    listed: BTreeMap<NaiveDate, String>,
    newest_named: BTreeMap<String, NaiveDate>,
    /// Every day a held listing names a file of, whatever the kind (`sec_edgar::named_days`).
    named: BTreeSet<NaiveDate>,
    usable_listings: u32,
    attempts: Vec<store::IndexAttempt>,
    states: BTreeMap<NaiveDate, DayState>,
    rewritten: BTreeSet<NaiveDate>,
    /// Per day, the `closed_at` from which its reads first made it asked and not rewritten.
    first_complete: BTreeMap<NaiveDate, String>,
    rows: BTreeMap<NaiveDate, Rows>,
    /// Each closed accession with the `closed_at` of its close.
    closed: BTreeMap<String, String>,
}

/// `[complete_from, complete_through]` and `known_at`, the instant every window day was first
/// complete: per day, the first read that made it asked and not rewritten, and the first close
/// of each filing counted on it (section 12.2's window row).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub from: NaiveDate,
    pub through: NaiveDate,
    pub known_at: Option<String>,
}

impl Listed {
    fn read(
        db: &Connection,
        blobs: &BlobStore,
        known: Known,
        forms: &[String],
        admits: impl Fn(NaiveDate) -> bool,
        counts: impl Fn(&str, Option<DateTime<Utc>>) -> bool,
    ) -> Result<Self, FilingsError> {
        let mut listed: BTreeMap<NaiveDate, String> = BTreeMap::new();
        let mut newest_named: BTreeMap<String, NaiveDate> = BTreeMap::new();
        let mut named = BTreeSet::new();
        let mut usable_listings = 0_u32;
        let mut writes = Writes::new();
        for held in store::held_listings(db, known)? {
            usable_listings += u32::from(held.usable);
            let blob = store::read_blob(blobs, &held.blob)?;
            let unreadable = |why: sec_edgar::ListingUnparseable| FilingsError::Unparseable {
                what: format!("the stored listing of {}", held.quarter),
                why: why.to_string(),
            };
            let days = listed_writes(&blob, DAILY_INDEX).map_err(unreadable)?;
            named.extend(named_days(&blob).map_err(unreadable)?);
            for (day, _) in &days {
                let day = *day;
                let newest = newest_named.entry(held.quarter.clone()).or_insert(day);
                *newest = (*newest).max(day);
                if admits(day) {
                    listed.insert(day, held.quarter.clone());
                }
            }
            merge(&mut writes, days);
        }
        let attempts = store::index_attempts(db, known)?;
        Ok(Self {
            states: day_states(&attempts, forms, BODY_LIMIT),
            rewritten: rewritten_days(&writes, &attempts)?,
            first_complete: first_complete_reads(&writes, &attempts, forms)?,
            rows: rows_by_day(db, known, &attempts, counts)?,
            closed: store::closed_filings_at(db, known)?,
            listed,
            newest_named,
            named,
            usable_listings,
            attempts,
        })
    }

    fn state(&self, day: NaiveDate) -> DayState {
        self.states.get(&day).copied().unwrap_or(DayState::Unasked)
    }

    fn open(&self, day: NaiveDate) -> usize {
        self.rows.get(&day).map_or(0, |held| {
            held.accessions
                .iter()
                .filter(|accession| !self.closed.contains_key(*accession))
                .count()
        })
    }

    fn complete(&self, day: NaiveDate) -> bool {
        self.state(day) == DayState::Asked && !self.rewritten.contains(&day) && self.open(day) == 0
    }

    fn window(&self) -> Option<(NaiveDate, NaiveDate)> {
        let days: Vec<(NaiveDate, bool)> = self
            .listed
            .keys()
            .map(|day| (*day, self.complete(*day)))
            .collect();
        complete_run(&days)
    }

    fn known(&self) -> Option<Window> {
        let (from, through) = self.window()?;
        let reads = self.first_complete.range(from..=through).map(|(_, at)| at);
        let closes = self
            .rows
            .range(from..=through)
            .flat_map(|(_, held)| held.accessions.iter())
            .filter_map(|accession| self.closed.get(accession));
        let known_at = reads.chain(closes).max().cloned();
        Some(Window {
            from,
            through,
            known_at,
        })
    }
}

/// The [`Window`] over the listed days `admits` keeps and the rows `counts` keeps, under
/// `known`. `counts` gets a row's accession and, for a `listed_later` row, the `received_at` of
/// the attempt that first listed it.
pub fn window(
    db: &Connection,
    blobs: &BlobStore,
    known: Known,
    forms: &[String],
    admits: impl Fn(NaiveDate) -> bool,
    counts: impl Fn(&str, Option<DateTime<Utc>>) -> bool,
) -> Result<Option<Window>, FilingsError> {
    Ok(Listed::read(db, blobs, known, forms, admits, counts)?.known())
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
    let fill_start = forward_from
        .map(|from| fill_start(from, asked.rules.fill_days))
        .transpose()?;
    let days = Listed::read(
        &db,
        &blobs,
        Known::ClosedBy(&until),
        &asked.rules.forms,
        |day| day < at_date,
        |_, _| true,
    )?;
    let Listed {
        listed,
        newest_named,
        named,
        usable_listings,
        attempts,
        rewritten,
        rows,
        ..
    } = &days;
    let usable_listings = *usable_listings;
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
    let (mut forward_unlisted, mut forward_closed) = (0_u32, 0_u32);
    let mut not_complete: BTreeSet<NaiveDate> = BTreeSet::new();
    for day in forward_from
        .iter()
        .flat_map(|from| from.iter_days().take_while(|day| owed(*day)))
    {
        if unlisted(day)? {
            if asked.holidays.closed(day) {
                forward_closed += 1;
            } else {
                forward_unlisted += 1;
                not_complete.insert(day);
            }
        }
    }
    let mut without_index = Vec::new();
    for day in fill_start
        .iter()
        .flat_map(|start| named.range(*start..at_date))
    {
        let weekend = matches!(day.weekday(), Weekday::Sat | Weekday::Sun);
        if !listed.contains_key(day)
            && !weekend
            && !asked.holidays.holds(*day)?
            && !asked.holidays.closed(*day)
        {
            without_index.push(store::day_text(*day));
        }
    }
    let mut backfill_not_complete = fill_start.map(|_| 0_u32);
    let mut counts: BTreeMap<&str, u32> = BTreeMap::new();
    let mut forward_unasked = 0_u32;
    let mut forward_rewritten = 0_u32;
    let mut data_day_mismatch = 0_u32;
    let (mut complete_days, mut open_days, mut forward_open) = (0_u32, 0_u32, 0_u32);
    let mut day_rows = Vec::with_capacity(listed.len());
    for (day, quarter) in listed {
        let state = days.state(*day);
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
        let open = days.open(*day);
        let complete = days.complete(*day);
        let is_open = state == DayState::Asked && open > 0;
        complete_days += u32::from(complete);
        open_days += u32::from(is_open);
        forward_open += u32::from(forward && is_open);
        if forward && (state != DayState::Asked || rewritten.contains(day) || is_open) {
            not_complete.insert(*day);
        }
        if let (Some(count), Some(start), Some(from)) =
            (backfill_not_complete.as_mut(), fill_start, forward_from)
        {
            *count += u32::from(!complete && start <= *day && *day < from);
        }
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
    let open = store::open_filings_at(&db, &until, &days.closed)?;
    let failed_runs = store::transient_failure_runs_at(&db, &until)?;
    let failed_again = open
        .iter()
        .filter(|filing| {
            failed_runs
                .get(&filing.accession)
                .is_some_and(|runs| *runs >= FAILED_RUNS_AGAIN)
        })
        .count();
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
    let window = days.known();
    // Sections rows carry no time, so both are the store as read, not as of `--at`.
    let (extract_version, section_rules) = crate::sections::version_and_rules()?;
    let waiting = store::documents_to_cut(&db, &extract_version, &section_rules)?;
    let sections_waiting = waiting.len();
    let cut_through = cut_through(
        waiting
            .iter()
            .filter_map(|cut| cut.closed_at.as_deref())
            .min(),
        asked.at.timestamp(),
    )?;
    let report = json!({
        "schema": LEDGER_SCHEMA,
        "at": until,
        "forms": asked.rules.forms,
        "forward_from": forward_from.map(store::day_text),
        "fill_start": fill_start.map(store::day_text),
        "days": by_state,
        "forward_unasked": forward_unasked,
        "forward_unlisted": forward_unlisted,
        "forward_rewritten": forward_rewritten,
        "forward_open": forward_open,
        "forward_closed": forward_closed,
        "forward_days_not_complete": not_complete.len(),
        "backfill_days_not_complete": backfill_not_complete,
        "listing_days_without_form_index": fill_start.map(|_| without_index.len()),
        "days_without_form_index": without_index,
        "complete_days": complete_days,
        "open_days": open_days,
        "complete_from": window.as_ref().map(|window| store::day_text(window.from)),
        "complete_through": window.as_ref().map(|window| store::day_text(window.through)),
        "known_at": window.and_then(|window| window.known_at),
        "usable_listings": usable_listings,
        "last_data_received_mismatch": data_day_mismatch,
        "listed_rows": rows.values().map(|held| held.listed).sum::<u32>(),
        "per_day": day_rows,
        "blob_raw_bytes": raw.unwrap_or(0),
        "blob_stored_bytes": stored.unwrap_or(0),
        "sections_waiting": sections_waiting,
        "sections_cut_through_timestamp_seconds": cut_through,
        "last_run": last_run,
        "open_filings": {"count": open.len(), "limit": asked.limit, "filings": listed_open},
        "open_filings_failed_again": failed_again,
        "exit": exit,
    });
    Ok(Checked { report, exit })
}

/// The instant every primary closed before it has its cut: the first waiting primary's
/// `closed_at`, or `until` when none closed earlier waits; whole seconds, rounded down.
fn cut_through(first_waiting: Option<&str>, until: i64) -> Result<i64, FilingsError> {
    let Some(closed) = first_waiting else {
        return Ok(until);
    };
    let closed = DateTime::parse_from_rfc3339(closed).map_err(|why| FilingsError::Unparseable {
        what: format!("closed_at {closed:?}"),
        why: why.to_string(),
    })?;
    Ok(closed.timestamp().min(until))
}

/// `checked` when its report holds a fill start, or `NoFillStart`: before the store's first collect
/// run the backfill gauge has no value, and a gauge is never written as a 0 (section 8 row R6).
pub fn gauged(checked: Checked) -> Result<Checked, FilingsError> {
    if checked.report["fill_start"].is_null() {
        return Err(FilingsError::NoFillStart {
            at: checked.report["at"].clone(),
        });
    }
    Ok(checked)
}

/// The report as node-exporter textfile gauges: the instant it answers as of, then [`GAUGES`].
/// A field the report lacks is an error, never a 0 (section 8 row R6).
pub fn prometheus(report: &Value, out: &mut dyn std::io::Write) -> std::io::Result<()> {
    let absent = |name: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the report holds no {name}"),
        )
    };
    let at = report["at"]
        .as_str()
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .ok_or_else(|| absent("at"))?;
    writeln!(out, "# TYPE filingvault_ledger_at_timestamp_seconds gauge")?;
    writeln!(
        out,
        "filingvault_ledger_at_timestamp_seconds{{schema=\"{PROM_SCHEMA}\"}} {}",
        at.timestamp()
    )?;
    for name in GAUGES {
        let value = report[name].as_u64().ok_or_else(|| absent(name))?;
        writeln!(out, "# TYPE filingvault_{name} gauge")?;
        writeln!(out, "filingvault_{name} {value}")?;
    }
    Ok(())
}

/// The `seq` of each day's first usable index attempt: a listings row whose `first_seq` is
/// above it is `listed_later`, a row SEC added after the day was first read (section 12.3).
pub fn first_usable(attempts: &[store::IndexAttempt]) -> BTreeMap<NaiveDate, i64> {
    let mut first: BTreeMap<NaiveDate, i64> = BTreeMap::new();
    for attempt in attempts
        .iter()
        .filter(|attempt| attempt.verdict.as_deref() == Some("usable"))
    {
        first.entry(attempt.day).or_insert(attempt.seq);
    }
    first
}

/// The listings rows first listed by an attempt `known` holds and `counts` keeps, per day.
fn rows_by_day(
    db: &Connection,
    known: Known,
    attempts: &[store::IndexAttempt],
    counts: impl Fn(&str, Option<DateTime<Utc>>) -> bool,
) -> Result<BTreeMap<NaiveDate, Rows>, FilingsError> {
    let first_usable = first_usable(attempts);
    let mut statement = db.prepare(
        "SELECT l.index_day, l.form, l.filed_day, l.first_seq, l.accession, a.received_at
           FROM listings l JOIN attempts a ON a.seq = l.first_seq
          WHERE (?1 IS NULL OR a.closed_at <= ?1) AND (?2 IS NULL OR a.seq <= ?2)",
    )?;
    let found = statement
        .query_map(rusqlite::params![known.until(), known.through()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut by_day: BTreeMap<NaiveDate, Rows> = BTreeMap::new();
    for (day, form, filed, first_seq, accession, received) in found {
        let day = store::day_of(&day)?;
        let later = first_usable
            .get(&day)
            .is_some_and(|first| first_seq > *first);
        let read = match received.as_deref() {
            Some(received) if later => Some(instant(received)?),
            _ => None,
        };
        if !counts(&accession, read) {
            continue;
        }
        let held = by_day.entry(day).or_default();
        held.listed += 1;
        held.accessions.insert(accession);
        *held.by_form.entry(form).or_default() += 1;
        if store::day_of(&filed)? != day {
            held.late += 1;
        }
        held.listed_later += u32::from(later);
    }
    Ok(by_day)
}
