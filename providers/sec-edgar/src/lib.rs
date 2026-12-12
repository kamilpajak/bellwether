//! What is true of SEC's EDGAR host for every caller of `www.sec.gov`: its paths, the bucket and
//! the contact name every caller shares, its transport profile with one interval per caller, and
//! how its daily index, quarter listing, filing header and statuses read. It holds no
//! `Provider`, no form list and no store, and declares no HTTP dependency (architecture.md
//! section 12.1).

use std::borrow::Cow;
use std::collections::BTreeSet;

use chrono::{
    DateTime, Datelike, LocalResult, Months, NaiveDate, NaiveDateTime, Offset, TimeDelta, TimeZone,
    Utc,
};
use chrono_tz::Tz;
use news_provider::request::HeaderValue;
use news_provider::wire::{RawResponse, Timeouts, TransportError, TransportKind, TransportProfile};
use news_provider::{CredentialRef, RequestBudget, Verdict};

/// The `SourceId` every SEC caller builds its `Wire` under, which names the per-IP pace file. SEC
/// counts requests per address, so the callers share one; the value is the file on disk since the
/// first run, `pace/edgar_press.per-ip` (architecture.md section 12.2).
pub const PER_IP_BUCKET: &str = "edgar_press";
/// The credential a run must hold. SEC answers a User-Agent with no contact address with 403 and
/// one with a contact with 200, re-measured 2026-11-12, and the address may never reach a plan or
/// a ledger row (architecture.md section 3.2's `filter_params` row), so it travels by NAME.
pub const CONTACT_CREDENTIAL: &str = "sec_contact";

/// The host every item here is a fact of. A caller's robots.txt fetch and the pace's per-host
/// bucket are keyed on it.
pub const HOST: &str = "www.sec.gov";
const ARCHIVES: &str = "/Archives/";
/// Where a full-submission text file's header ends and its documents start.
pub const HEADER_END: &str = "</SEC-HEADER>";
const DAILY_INDEX: &str = "edgar/daily-index";
/// The vendor's own column headings in `form.<date>.idx`. The file is FIXED WIDTH and its header
/// line is where the columns start: a whitespace split cannot read it, because `SC 13D` and every
/// multi-word company name hold spaces.
const COLUMNS: [&str; 5] = [
    "Form Type",
    "Company Name",
    "CIK",
    "Date Filed",
    "File Name",
];
/// The widest form type `company.<date>.idx` carries: `SEC STAFF LETTER` reads `SEC STAFF LETTE`
/// on 2026-12-07 (the daily-index format probe, 2026-12-10, architecture.md section 12.3).
pub const FORM_TYPE_WIDTH: usize = 15;
/// The separator line the rows start after. Pure dashes, 141 of them on the real file.
const DASH: char = '-';
/// The one index column carrying a date and no hour. Taken from [`COLUMNS`] so the heading has
/// one home.
pub const DATE_FILED: &str = COLUMNS[3];
/// `Date Filed` and the index file name both read `YYYYMMDD`, measured on the real file 2026-11-13.
pub const INDEX_DATE: &str = "%Y%m%d";
/// The index header naming the day the index holds; the real file spells `Nov 10, 2026`, the
/// `edgar-press` fixture `November 10, 2026`.
const LAST_DATA_RECEIVED: &str = "Last Data Received";
/// chrono 0.4 parses `Nov` and `November` both under `%B` (review SE8b, 2026-11-27).
const MONTH_DAY: &str = "%B %d, %Y";
/// A listing item's `last-modified`: `11/10/2026 10:01:42 PM`, in [`LISTING_ZONE`].
const LISTING_WRITTEN: &str = "%m/%d/%Y %I:%M:%S %p";
const LISTING_ZONE: &str = "America/New_York";
/// The page name a filing's manifest ends in, after its accession.
const MANIFEST_SUFFIX: &str = "-index-headers.html";
/// A filing header's `ACCEPTANCE-DATETIME`: 14 digits, local time in [`ACCEPTANCE_ZONE`]. 43 of 43
/// equal the submissions JSON instant read so (architecture.md section 12.10, probe 2).
pub const ACCEPTANCE_FORMAT: &str = "%Y%m%d%H%M%S";
pub const ACCEPTANCE_ZONE: &str = "America/New_York";
const ACCESS_DENIED: &str = "<Code>AccessDenied</Code>";
const REQUEST_TIMEOUT: u16 = 408;
const TOO_MANY_REQUESTS: u16 = 429;
const SERVER_ERRORS: std::ops::RangeInclusive<u16> = 500..=599;
const OK: u16 = 200;
/// The status of both SEC 403s, the traffic 403 and S3's `AccessDenied`.
pub const FORBIDDEN: u16 = 403;
/// The phrases of SEC's traffic pages; architecture.md section 12.10's probe stop rules name them,
/// and `edgar-press/tests/fixtures/error_403_traffic.html` holds both.
pub const TRAFFIC_PAGE_PHRASES: [&str; 2] = [
    "Undeclared Automated Tool",
    "Request Rate Threshold Exceeded",
];

/// Every timeout, as one value. An ASSUMPTION taken by default and not a measurement: nothing in
/// this tree has timed an EDGAR response, so there is no quantile to quote. `transport()` below is
/// the one place to change it.
const VENDOR_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);
/// 110 ms, owner decision 2026-11-26: 10 intervals of it less a 100 ms stamp-to-arrival spread
/// still span SEC's 1 s for 10 requests per IP (predecessor table, read 2026-11-13). The spread
/// and what no margin covers: architecture.md section 12.6, the row on SEC's interval.
const SEC_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(110);
/// 500 ms, owner decision 2026-11-24: 2 requests a second, 20% of SEC's stated 10, for the one
/// caller whose nightly run asks thousands (architecture.md section 12.2).
const FILINGS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// Who asks `www.sec.gov`. SEC counts every caller against one address, so how the ceiling is
/// split between them is one table, [`Caller::interval`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// The 8-K press adapter, `providers/edgar-press`.
    EdgarPress,
    /// `newsvault roster fetch` (architecture.md section 10, the roster).
    Roster,
    /// `filingvault filings collect` (architecture.md section 12.2).
    Filings,
}

impl Caller {
    /// The least time between two of this caller's requests, per IP and per host alike.
    #[must_use]
    pub const fn interval(self) -> std::time::Duration {
        match self {
            Self::EdgarPress => SEC_MIN_INTERVAL,
            Self::Roster => SEC_MIN_INTERVAL,
            Self::Filings => FILINGS_INTERVAL,
        }
    }
}

/// SEC's transport, one home for every caller of `www.sec.gov`. The pace's per-host bucket is
/// keyed on the host and its per-IP bucket on the `SourceId` a `Wire` is built with, so two SEC
/// callers share both only when each passes [`PER_IP_BUCKET`]. The body limit is the caller's.
#[must_use]
pub fn transport(caller: Caller, body_limit: u64) -> TransportProfile {
    TransportProfile {
        user_agent: HeaderValue::FromCredential(CredentialRef::new(CONTACT_CREDENTIAL)),
        timeouts: Timeouts {
            global: VENDOR_PATIENCE,
            per_call: VENDOR_PATIENCE,
            resolve: VENDOR_PATIENCE,
            connect: VENDOR_PATIENCE,
            send_request: VENDOR_PATIENCE,
            await_100: VENDOR_PATIENCE,
            send_body: VENDOR_PATIENCE,
            recv_response: VENDOR_PATIENCE,
            recv_body: VENDOR_PATIENCE,
        },
        body_limit,
        // Per IP, because the contact above does not scope the quota; per host as well, keyed
        // on `www.sec.gov` and not on a source, so a second SEC source shares the bucket.
        budget: RequestBudget {
            min_interval: Some(caller.interval()),
            per_host: Some(caller.interval()),
        },
    }
}

/// SEC asks for a name and an address: whether `contact` holds a token shaped like an address.
#[must_use]
pub fn contact_is_addressed(contact: &str) -> bool {
    contact.split_whitespace().any(|token| {
        token
            .split_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.'))
    })
}

/// A calendar quarter, which is how SEC files its daily indexes: one directory each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Quarter {
    year: i32,
    number: u32,
}

const MONTHS_A_QUARTER: u32 = 3;

impl Quarter {
    #[must_use]
    pub fn of(day: NaiveDate) -> Self {
        Self {
            year: day.year(),
            number: (day.month() - 1) / MONTHS_A_QUARTER + 1,
        }
    }

    #[must_use]
    pub fn first_day(self) -> NaiveDate {
        NaiveDate::from_ymd_opt(self.year, (self.number - 1) * MONTHS_A_QUARTER + 1, 1)
            .unwrap_or(NaiveDate::MIN)
    }

    #[must_use]
    pub fn last_day(self) -> NaiveDate {
        self.first_day()
            .checked_add_months(Months::new(MONTHS_A_QUARTER))
            .and_then(|next| next.pred_opt())
            .unwrap_or(NaiveDate::MAX)
    }

    #[must_use]
    pub fn previous(self) -> Self {
        Self::of(self.first_day().pred_opt().unwrap_or(NaiveDate::MIN))
    }

    /// The directory's own name below `daily-index/`: `2026/QTR4`.
    #[must_use]
    pub fn label(self) -> String {
        format!("{}/QTR{}", self.year, self.number)
    }
}

/// The quarter listing's url for a day: the directory that names each daily index it holds.
#[must_use]
pub fn listing_url(day: NaiveDate) -> String {
    format!(
        "https://{HOST}{ARCHIVES}{DAILY_INDEX}/{}/index.json",
        Quarter::of(day).label()
    )
}

/// Which of SEC's daily index files a caller reads. Both are fixed width and hold the same rows:
/// 3,562 row identities each on 2026-12-04, 0 in one and not the other; from 2026-12-07 the
/// quarter listing names only `company.` and `index.` files (the daily-index format probe,
/// 2026-12-10, architecture.md section 12.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DailyIndex {
    /// `form.<date>.idx`: the form type first, read as the line's first word.
    Form,
    /// `company.<date>.idx`: the company name first, the form type in the column its `Form Type`
    /// heading starts, cut at [`FORM_TYPE_WIDTH`].
    Company,
}

impl DailyIndex {
    const fn prefix(self) -> &'static str {
        match self {
            Self::Form => "form",
            Self::Company => "company",
        }
    }

    /// The url of this index file of `day`.
    #[must_use]
    pub fn url(self, day: NaiveDate) -> String {
        format!(
            "https://{HOST}{ARCHIVES}{DAILY_INDEX}/{}/{}.{}.idx",
            Quarter::of(day).label(),
            self.prefix(),
            day.format(INDEX_DATE)
        )
    }

    /// The lines after the dashed separator and how a row reads, or `None` when the payload is not
    /// this index: no separator, or for [`Self::Company`] no heading line starting `Company Name`
    /// and naming `Form Type`.
    #[must_use]
    pub fn table(self, payload: &str) -> Option<IndexTable<'_>> {
        let (heading, lines) = index_lines(payload)?;
        let form_at = match self {
            Self::Form => None,
            Self::Company => Some(heading.iter().find_map(|line| {
                line.starts_with(COLUMNS[1])
                    .then(|| line.find(COLUMNS[0]))
                    .flatten()
            })?),
        };
        Some(IndexTable { lines, form_at })
    }
}

/// A daily index's rows as lines, and the byte column its form type starts at when not first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexTable<'a> {
    pub lines: Vec<&'a str>,
    form_at: Option<usize>,
}

impl IndexTable<'_> {
    /// One line read as a row; `None` for a line that does not read whole.
    #[must_use]
    pub fn row(&self, line: &str) -> Option<IndexRow> {
        match self.form_at {
            None => index_row(line),
            Some(at) => company_row(line, at),
        }
    }
}

/// The url of a file an index row names in its `File Name` column.
#[must_use]
pub fn archive_url(path: &str) -> String {
    format!("https://{HOST}{ARCHIVES}{path}")
}

/// A filing's header-and-manifest page: `<accession>-index-headers.html` in the folder of a CIK
/// that listed it, no leading zeros, and the accession without dashes. Answered so for 7 of 7
/// accessions, and a combined filing's page was the same bytes under its other CIK (the manifest
/// probe, 2026-11-28, architecture.md section 12.10). `None` unless the CIK is digits and the
/// accession `##########-##-######`.
#[must_use]
pub fn manifest_url(cik: &str, accession: &str) -> Option<String> {
    accession_folder(cik, accession).map(|folder| format!("{folder}{accession}{MANIFEST_SUFFIX}"))
}

/// A file of a filing: [`manifest_url`]'s folder with `file` in place of the page's name, as 7
/// of 7 primary documents answered 200 (the document probe, 2026-11-28, architecture.md section
/// 12.10). `None` unless [`manifest_url`]'s conditions hold and `file` is [`addressable`].
#[must_use]
pub fn document_url(cik: &str, accession: &str, file: &str) -> Option<String> {
    let folder = accession_folder(cik, accession)?;
    addressable(file).then(|| format!("{folder}{file}"))
}

/// Whether a url carries `file` as it is spelled: one path segment of `A-Z a-z 0-9 . _ -`, not
/// dots alone. 188 of 188 distinct names on the committed manifest pages are (2026-11-28).
#[must_use]
pub fn addressable(file: &str) -> bool {
    let named = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-');
    file.bytes().all(named) && file.bytes().any(|byte| byte != b'.')
}

fn accession_folder(cik: &str, accession: &str) -> Option<String> {
    let folder = cik.trim_start_matches('0');
    let digits = !cik.is_empty() && cik.bytes().all(|byte| byte.is_ascii_digit());
    (digits && !folder.is_empty() && accession_shaped(accession)).then(|| {
        format!(
            "https://{HOST}{ARCHIVES}edgar/data/{folder}/{}/",
            accession.replace('-', "")
        )
    })
}

fn accession_shaped(accession: &str) -> bool {
    let groups: Vec<&str> = accession.split('-').collect();
    groups.len() == ACCESSION_GROUPS.len()
        && groups.iter().zip(ACCESSION_GROUPS).all(|(group, width)| {
            group.len() == width && group.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// The accession an EDGAR document url ends in:
/// `.../edgar/data/320193/0000320193-26-000071.txt` -> `0000320193-26-000071`. The same string
/// the filing header's `ACCESSION NUMBER` carries, so a follow-up's story matches the committed
/// item's.
#[must_use]
pub fn accession_of(url: &str) -> Option<String> {
    let last = url.rsplit('/').next()?;
    let stem = last.strip_suffix(".txt").unwrap_or(last);
    (!stem.is_empty()).then(|| stem.to_owned())
}

/// A quarter listing nothing can read would plan zero requests, which reads as a closed market.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("the quarter listing is present and is not a directory listing: {0}")]
pub struct ListingUnparseable(pub String);

/// The days a quarter's listing holds `index` for. Only that file's names count: a quarter
/// directory also holds the other index's, `master.`, `crawler.`, `sitemap.`, `index.<date>.json`
/// and `index.json` itself. A body with no `directory.item` array, or a name of `index` that is
/// no `YYYYMMDD` day, is refused, never read as a listing of no day or of another day.
pub fn listed_days(bytes: &[u8], index: DailyIndex) -> Result<Vec<NaiveDate>, ListingUnparseable> {
    Ok(listed_items(bytes, index)?
        .into_iter()
        .map(|(day, _)| day)
        .collect())
}

/// Every day some item of a listing names as `<kind>.<YYYYMMDD>.<extension>`, whatever the
/// kind: the days SEC wrote any daily file for. A name of another shape names no day.
pub fn named_days(bytes: &[u8]) -> Result<BTreeSet<NaiveDate>, ListingUnparseable> {
    Ok(listing_items(bytes)?
        .iter()
        .filter_map(|item| item["name"].as_str())
        .filter_map(|name| match name.split('.').collect::<Vec<_>>()[..] {
            [kind, digits, extension] if !kind.is_empty() && !extension.is_empty() => {
                day_of_digits(digits)
            }
            _ => None,
        })
        .collect())
}

/// [`listed_days`], each day with the instant its index was last written: the item's
/// `last-modified`, New York local time, 0 s from the file's own `Last-Modified` on the 2 days
/// read (`probes/observation_lag/PREREGISTRATION.md`, 2026-11-13). An item of a day with no such
/// value refuses the listing: 29 of 29 of 2026 Q4 and 496 of 496 of 2024 Q4 to 2026 Q3 carry one.
pub fn listed_writes(
    bytes: &[u8],
    index: DailyIndex,
) -> Result<Vec<(NaiveDate, DateTime<Utc>)>, ListingUnparseable> {
    listed_items(bytes, index)?
        .into_iter()
        .map(|(day, item)| {
            item["last-modified"]
                .as_str()
                .and_then(listing_written)
                .map(|written| (day, written))
                .ok_or_else(|| {
                    ListingUnparseable(format!("the item of {day} has no last-modified"))
                })
        })
        .collect()
}

/// A listing item's `last-modified` as an instant: [`acceptance_instant`], except that a local
/// time New York skips at the spring change reads at the offset in force before it. Refusing it
/// refused the quarter's listing for good (review F-NEW-1, 2026-11-27).
fn listing_written(raw: &str) -> Option<DateTime<Utc>> {
    let local = NaiveDateTime::parse_from_str(raw.trim(), LISTING_WRITTEN).ok()?;
    let zone: Tz = LISTING_ZONE.parse().ok()?;
    match zone.from_local_datetime(&local) {
        LocalResult::None => zone
            .offset_from_local_datetime(&(local - TimeDelta::days(1)))
            .single()?
            .fix()
            .from_local_datetime(&local)
            .single()
            .map(|at| at.with_timezone(&Utc)),
        _ => acceptance_instant(raw, LISTING_WRITTEN, LISTING_ZONE),
    }
}

/// The items of a listing naming `index` with their days.
fn listed_items(
    bytes: &[u8],
    index: DailyIndex,
) -> Result<Vec<(NaiveDate, serde_json::Value)>, ListingUnparseable> {
    let mut days = Vec::new();
    for item in listing_items(bytes)? {
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        if let Some(day) = day_of_index_name(name, index)? {
            days.push((day, item));
        }
    }
    Ok(days)
}

fn listing_items(bytes: &[u8]) -> Result<Vec<serde_json::Value>, ListingUnparseable> {
    let read: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|why| ListingUnparseable(why.to_string()))?;
    read["directory"]["item"]
        .as_array()
        .cloned()
        .ok_or_else(|| ListingUnparseable("no `directory.item` array".to_owned()))
}

/// An HTTP date, as SEC's `Last-Modified` header carries one: `Wed, 11 Nov 2026 03:01:42 GMT`.
#[must_use]
pub fn http_date(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(text.trim())
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// `None` for a name of another file; a name of `index` must hold [`INDEX_DATE_WIDTH`] digits.
fn day_of_index_name(
    name: &str,
    index: DailyIndex,
) -> Result<Option<NaiveDate>, ListingUnparseable> {
    let Some(digits) = name
        .strip_prefix(index.prefix())
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(".idx"))
    else {
        return Ok(None);
    };
    day_of_digits(digits)
        .map(Some)
        .ok_or_else(|| ListingUnparseable(format!("{name:?} names no YYYYMMDD day")))
}

fn day_of_digits(digits: &str) -> Option<NaiveDate> {
    let shaped = digits.len() == INDEX_DATE_WIDTH && digits.bytes().all(|b| b.is_ascii_digit());
    shaped
        .then(|| NaiveDate::parse_from_str(digits, INDEX_DATE).ok())
        .flatten()
}

/// The day a daily index's `Last Data Received:` header names, `Nov 10, 2026` or
/// `November 10, 2026`; `None` when the payload carries no such line or another shape.
#[must_use]
pub fn last_data_received(payload: &str) -> Option<NaiveDate> {
    let value = labelled(payload, LAST_DATA_RECEIVED)?;
    NaiveDate::parse_from_str(&value, MONTH_DAY).ok()
}

/// One row of a daily index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexRow {
    pub form: String,
    pub cik: String,
    /// The row's own `Date Filed`, which is `YYYYMMDD` and not ISO - measured on the real file
    /// 2026-11-13, where the hand-written fixture had `2026-11-10` until 2026-11-15.
    pub filed: String,
    pub path: String,
}

/// The rows of a daily index, or `None` when the payload is not one at all - which is what makes
/// a 200 carrying the vendor's own error text a permanent failure rather than a quiet day.
///
/// Anchored on the dashed separator and split from BOTH ENDS, never on column offsets taken from
/// a heading line. Measured 2026-11-13 on the real `form.20261110.idx` (1,057,192 bytes, captured
/// through the predecessor's own client): the vendor WRAPS its heading across two lines - `CIK`
/// ends line 9 and `Date Filed  File Name` is line 10 - so a reader requiring the five headings
/// on one line finds none, and this one returned `None` for a day holding 5,429 filing rows. Rows
/// are 194 bytes wide, not the 140 the hand-written fixture had. The predecessor has parsed this
/// file in production for months by splitting from both ends, which also survives a width change.
/// `company.` takes one offset from its heading, where `Form Type` starts: byte 62 there and in
/// the data on 4 real files; its `CIK` heading (74) is not the data's (79), so no other is taken.
#[must_use]
pub fn index_rows(index: DailyIndex, payload: &str) -> Option<Vec<IndexRow>> {
    let table = index.table(payload)?;
    Some(
        table
            .lines
            .iter()
            .filter_map(|line| table.row(line))
            .collect(),
    )
}

/// The lines before a daily index's dashed separator and the non-blank lines after it, or `None`
/// when there is none.
fn index_lines(payload: &str) -> Option<(Vec<&str>, Vec<&str>)> {
    let separator_at = payload
        .lines()
        .position(|line| !line.trim().is_empty() && line.trim().chars().all(|c| c == DASH))?;
    Some((
        payload.lines().take(separator_at).collect(),
        payload
            .lines()
            .skip(separator_at + 1)
            .filter(|line| !line.trim().is_empty())
            .collect(),
    ))
}

/// A `company.` line: CIK, date and path read from the end, as [`index_row`] does, and the form
/// type the words from `form_at` up to the CIK. `None` unless a space ends the name's column and
/// a word starts at `form_at`: so on 15,110 of 15,110 lines of 4 real files (2026-12-04 and
/// 12-07 to 12-09, the daily-index format probe), whose company names are at most 60 bytes.
fn company_row(line: &str, form_at: usize) -> Option<IndexRow> {
    let (name, rest) = (line.get(..form_at)?, line.get(form_at..)?);
    if !name.ends_with(' ') || rest.starts_with(char::is_whitespace) {
        return None;
    }
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let [form @ .., cik, date, path] = fields.as_slice() else {
        return None;
    };
    (!form.is_empty()).then(|| IndexRow {
        form: form.join(" "),
        cik: (*cik).to_owned(),
        filed: (*date).to_owned(),
        path: (*path).to_owned(),
    })
}

/// One `form.` line read from both ends: form type, then a company name of unknown word count,
/// then CIK, date and path. `None` for a line of fewer than four fields.
fn index_row(line: &str) -> Option<IndexRow> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    let [form, .., cik, date, path] = fields.as_slice() else {
        return None;
    };
    Some(IndexRow {
        form: (*form).to_owned(),
        cik: (*cik).to_owned(),
        filed: (*date).to_owned(),
        path: (*path).to_owned(),
    })
}

/// A filing as an index row names it, every field checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filing {
    /// Decimal digits with no leading zero, so `0000320193` and `320193` are one filer.
    pub cik: String,
    pub accession: String,
    pub filed: NaiveDate,
}

/// `##########-##-######`, the accession's digit groups.
const ACCESSION_GROUPS: [usize; 3] = [10, 2, 6];
/// `YYYYMMDD`: chrono's `%m` and `%d` also take one digit, so `2026111` parses as 2026-11-01.
const INDEX_DATE_WIDTH: usize = 8;

/// The filing a row names, or `None` unless the CIK is digits, the date is `YYYYMMDD` and the
/// path is `edgar/data/<the same CIK>/<accession>.txt`: a cut or damaged line is never a filing.
#[must_use]
pub fn filing_of(row: &IndexRow) -> Option<Filing> {
    let number = |text: &str| {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u64>().ok())
            .flatten()
    };
    let cik = number(&row.cik)?;
    let ["edgar", "data", directory, file] = row.path.split('/').collect::<Vec<_>>()[..] else {
        return None;
    };
    let accession = file.strip_suffix(".txt")?;
    let shaped = accession_shaped(accession);
    let dated = row.filed.len() == INDEX_DATE_WIDTH;
    (shaped && dated && number(directory)? == cik).then_some(())?;
    Some(Filing {
        cik: cik.to_string(),
        accession: accession.to_owned(),
        filed: NaiveDate::parse_from_str(&row.filed, INDEX_DATE).ok()?,
    })
}

/// A line of the form `<TAG>value`, which is how the filing header carries its acceptance instant.
#[must_use]
pub fn tagged(text: &str, tag: &str) -> Option<String> {
    let opening = format!("<{tag}>");
    text.lines()
        .find_map(|line| line.trim().strip_prefix(&opening))
        .map(|value| value.trim().to_owned())
}

/// A line of the form `LABEL:<whitespace>value`, which is how it carries the rest.
#[must_use]
pub fn labelled(text: &str, label: &str) -> Option<String> {
    let opening = format!("{label}:");
    text.lines()
        .find_map(|line| line.trim().strip_prefix(&opening))
        .map(|value| value.trim().to_owned())
}

/// A filing's acceptance digits as an instant: `raw` read by `format` as local time in `zone`,
/// the earlier instant when the local time is ambiguous. `None` when either does not parse.
#[must_use]
pub fn acceptance_instant(raw: &str, format: &str, zone: &str) -> Option<DateTime<Utc>> {
    let local = NaiveDateTime::parse_from_str(raw.trim(), format).ok()?;
    let zone: Tz = zone.parse().ok()?;
    Some(
        zone.from_local_datetime(&local)
            .earliest()?
            .with_timezone(&Utc),
    )
}

/// SEC's shared-IP traffic 403: a 403 whose body is not S3's `AccessDenied`. A transport error
/// is no answer, so it is never one.
#[must_use]
pub fn is_traffic_403(answer: &Result<RawResponse, TransportError>) -> bool {
    answer.as_ref().is_ok_and(|response| {
        response.status() == FORBIDDEN
            && !String::from_utf8_lossy(response.body()).contains(ACCESS_DENIED)
    })
}

/// A decoded body holding a phrase of SEC's traffic pages, whatever its status: such a 200 is not
/// the file asked for (owner decision 2026-11-28, architecture.md section 12.3).
#[must_use]
pub fn is_traffic_page(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    TRAFFIC_PAGE_PHRASES
        .iter()
        .any(|phrase| text.contains(phrase))
}

/// The body of SEC's 200, for the caller to read, or the verdict every other answer closes with.
/// The shared-IP traffic 403 is TRANSIENT: it cleared by waiting (predecessor issues #379, #382,
/// #383). Permanent: the S3 403 `AccessDenied`, and a body over the limit whatever its status.
pub fn body_of_200(answer: &Result<RawResponse, TransportError>) -> Result<Cow<'_, str>, Verdict> {
    bytes_of_200(answer).map(String::from_utf8_lossy)
}

/// [`body_of_200`] as SEC sent the bytes, for a reader that refuses a byte that is not UTF-8.
pub fn bytes_of_200(answer: &Result<RawResponse, TransportError>) -> Result<&[u8], Verdict> {
    let response = match answer {
        Ok(response) => response,
        Err(failed) if failed.kind() == TransportKind::BodyOverLimit => {
            return Err(Verdict::PermanentFailure)
        }
        Err(_) => return Err(Verdict::TransientFailure),
    };
    match response.status() {
        OK => Ok(response.body()),
        FORBIDDEN if !is_traffic_403(answer) => Err(Verdict::PermanentFailure),
        FORBIDDEN | TOO_MANY_REQUESTS | REQUEST_TIMEOUT => Err(Verdict::TransientFailure),
        status if SERVER_ERRORS.contains(&status) => Err(Verdict::TransientFailure),
        _ => Err(Verdict::PermanentFailure),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
    }

    /// The folder is the CIK with no leading zero and the accession with no dash. Mutations
    /// 2026-11-28, each red here: the dashes kept in the folder; the leading zeros kept.
    #[test]
    fn the_manifest_url_is_the_accession_page_under_the_ciks_folder() {
        let page = |folder: &str, accession: &str| {
            Some(format!(
                "https://{HOST}/Archives/edgar/data/{folder}/{}/{accession}-index-headers.html",
                accession.replace('-', "")
            ))
        };
        let urls = [
            manifest_url("1517413", "0001517413-26-000357"),
            manifest_url("0002030772", "0002030772-26-000037"),
            manifest_url("", "0001517413-26-000357"),
            manifest_url("15x7413", "0001517413-26-000357"),
            manifest_url("1517413", "0001517413-26-357"),
        ];
        assert_eq!(
            urls,
            [
                page("1517413", "0001517413-26-000357"),
                page("2030772", "0002030772-26-000037"),
                None,
                None,
                None,
            ]
        );
        assert_eq!(
            urls[0].as_deref(),
            Some("https://www.sec.gov/Archives/edgar/data/1517413/000151741326000357/0001517413-26-000357-index-headers.html")
        );
    }

    /// A file is asked in its manifest's folder by its name as spelled. Mutations 2026-11-28,
    /// each red here: the dashes kept; the zeros kept; `?`, `#` and `%` admitted.
    #[test]
    fn the_document_url_is_the_file_in_the_accession_folder_and_refuses_an_unaddressable_name() {
        let folder = "https://www.sec.gov/Archives/edgar/data";
        let urls = [
            document_url("0001517413", "0001517413-26-000357", "fsly-20251231.htm"),
            document_url(
                "883107",
                "0001999371-26-025091",
                "solesence-10ka_123124.htm",
            ),
            document_url("1517413", "0001517413-26-000357", "a.htm?b"),
            document_url("1517413", "0001517413-26-000357", "a#b.htm"),
            document_url("1517413", "0001517413-26-000357", "a%2Fb.htm"),
            document_url("1517413", "0001517413-26-000357", ".."),
            document_url("1517413", "0001517413-26-000357", ""),
            document_url("1517413", "0001517413-26-000357", "a/b.htm"),
            document_url("1517413", "0001517413-26-000357", "../x.htm"),
            document_url("1517413", "0001517413-26-357", "fsly-20251231.htm"),
        ];
        assert_eq!(
            urls,
            [
                Some(format!(
                    "{folder}/1517413/000151741326000357/fsly-20251231.htm"
                )),
                Some(format!(
                    "{folder}/883107/000199937126025091/solesence-10ka_123124.htm"
                )),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ]
        );
    }

    /// Each quarter's first and last day. Mutation 2026-11-25, `month / 3 + 1`: red here, and
    /// 0 red of 635 before this test, whose callers' url tests all use a November day.
    #[test]
    fn a_day_is_filed_under_its_calendar_quarter() {
        let quarters = [
            ("2026-01-01", 1),
            ("2026-03-31", 1),
            ("2026-04-01", 2),
            ("2026-06-30", 2),
            ("2026-07-01", 3),
            ("2026-09-30", 3),
            ("2026-10-01", 4),
            ("2026-12-31", 4),
        ];
        for (text, quarter) in quarters {
            let listing = day(text).map(listing_url);
            let expected =
                format!("https://{HOST}/Archives/edgar/daily-index/2026/QTR{quarter}/index.json");
            assert_eq!(listing, Some(expected), "{text}");
        }
    }

    /// Mutations 2026-11-27, each red here: `last_day` one day short; `previous` returning the
    /// quarter itself.
    #[test]
    fn a_quarter_spans_its_three_months_and_the_previous_one_crosses_a_year() {
        let first = Quarter::of(day("2026-01-15").unwrap_or_default());
        assert_eq!(
            (
                first.label(),
                Some(first.first_day()),
                Some(first.last_day()),
                first.previous().label(),
                Some(first.previous().last_day()),
            ),
            (
                "2026/QTR1".to_owned(),
                day("2026-01-01"),
                day("2026-03-31"),
                "2025/QTR4".to_owned(),
                day("2025-12-31"),
            )
        );
    }

    /// Section 12.2's 403 stop counts this reading. Mutations 2026-11-28, each red here:
    /// `AccessDenied` counted as traffic; a 429 counted; a transport error counted.
    #[test]
    fn a_traffic_403_is_told_from_access_denied() {
        let at = pit::ObservationTime::new(DateTime::UNIX_EPOCH);
        let attempt = || news_provider::AttemptId::recorded("a");
        let answer = |status: u16, body: &[u8]| -> Result<RawResponse, TransportError> {
            Ok(RawResponse::new(attempt(), status, body.to_vec(), at, at))
        };
        let denied = b"<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>";
        let lost = Err(TransportError::new(attempt(), at, at, "lost".to_owned()));
        let read = [
            answer(FORBIDDEN, b"<html>Request Rate Threshold Exceeded</html>"),
            answer(FORBIDDEN, denied),
            answer(TOO_MANY_REQUESTS, b""),
            answer(OK, b""),
            lost,
        ]
        .map(|answer| is_traffic_403(&answer));
        assert_eq!(read, [true, false, false, false, false]);
    }

    /// Either phrase alone marks a traffic page; a document without them is none. Mutations
    /// 2026-11-28, each red here: the first phrase dropped; the second dropped.
    #[test]
    fn a_body_holding_either_traffic_phrase_is_a_traffic_page() {
        let read = [
            b"<h1>Your Request Originates from an Undeclared Automated Tool</h1>".as_slice(),
            b"<title>SEC.gov | Request Rate Threshold Exceeded</title>",
            b"<html><body>a primary document</body></html>",
            b"",
        ]
        .map(is_traffic_page);
        assert_eq!(read, [true, true, false, false]);
    }

    /// A phrase matches in SEC's own case only, so no document holding it in another case pays
    /// the cost of section 12.6. Mutation 2026-11-29, body and phrases lowercased: red here.
    #[test]
    fn a_traffic_phrase_in_another_case_is_no_traffic_page() {
        assert!(!is_traffic_page(
            b"<title>sec.gov | request rate threshold exceeded</title>"
        ));
    }

    /// A body holding a byte that is not UTF-8 is still read for the phrases. Mutation 2026-11-29,
    /// strict UTF-8 with an invalid body read as no traffic page: red here.
    #[test]
    fn a_traffic_page_holding_a_byte_that_is_not_utf8_is_still_a_traffic_page() {
        assert!(is_traffic_page(
            b"\xff\xfe<title>SEC.gov | Request Rate Threshold Exceeded</title>"
        ));
    }

    /// Section 12.2's split of SEC's ceiling: the filings row is 500 ms per IP and per host, the
    /// other two 110 ms. Mutation 2026-11-27, `Caller::Filings` at `SEC_MIN_INTERVAL`: red here.
    #[test]
    fn the_filings_caller_paces_our_address_and_the_host_at_500_ms() {
        let paced = |caller| {
            let budget = transport(caller, 1).budget;
            (budget.min_interval, budget.per_host)
        };
        let filings = Some(std::time::Duration::from_millis(500));
        let others = Some(std::time::Duration::from_millis(110));
        assert_eq!(
            [Caller::Filings, Caller::Roster, Caller::EdgarPress].map(paced),
            [(filings, filings), (others, others), (others, others)]
        );
    }

    /// Mutation 2026-11-25, an address needing a local part OR a dotted domain: red here, and
    /// 0 red of 637 before this test.
    #[test]
    fn a_contact_is_addressed_by_a_token_with_a_local_part_and_a_dotted_domain() {
        assert!(contact_is_addressed("Example Research desk@example.test"));
        for unaddressed in [
            "",
            "collector/0.1",
            "desk@example",
            "@example.test",
            "a @ b.c",
        ] {
            assert!(!contact_is_addressed(unaddressed), "{unaddressed}");
        }
    }

    /// Mutation 2026-11-25, `company.` or `master.` names counted beside `form.`: red here, and
    /// 0 red of 635 before this test, whose fixture names no day `form.` does not name too.
    /// Mutation 2026-12-10, the `form` prefix for both kinds: red here. A name that runs on past
    /// the prefix with no dot names no day of the index. Mutation 2026-12-10, the dot after the
    /// prefix not required: red here, 0 red of 335 over `-p filingvault -p sec-edgar` before it.
    #[test]
    fn a_listing_lists_only_the_days_of_the_index_read() {
        let listing = br#"{"directory": {"item": [
            {"name": "company.20261109.idx"}, {"name": "master.20261110.idx"},
            {"name": "company20261111.idx"}, {"name": "form20261111.idx"},
            {"name": "form.20261112.idx"}, {"name": "index.20261113.json"},
            {"name": "index.json"}]}}"#;
        let listed = |days: &[&str]| Ok(days.iter().filter_map(|text| day(text)).collect());
        assert_eq!(
            [DailyIndex::Form, DailyIndex::Company].map(|index| listed_days(listing, index)),
            [listed(&["2026-11-12"]), listed(&["2026-11-09"])]
        );
    }

    /// Every kind of daily file names its day, and a name of another shape none. Mutation
    /// 2026-12-10, only `.idx` names counted: red here.
    #[test]
    fn every_daily_file_names_its_day_and_another_name_none() {
        let listing = br#"{"directory": {"item": [
            {"name": "company.20261207.idx"}, {"name": "index.20261208.json"},
            {"name": "sitemap.20261209.xml"}, {"name": "index.json"},
            {"name": "x.2026120.idx"}, {"name": "x.20261131.idx"}, {"name": ".20261210.idx"},
            {"name": "a.20261211.b.c"}]}}"#;
        let named = ["2026-12-07", "2026-12-08", "2026-12-09"];
        assert_eq!(
            named_days(listing),
            Ok(named.iter().filter_map(|text| day(text)).collect())
        );
    }

    const COMPANY: &str = include_str!("../tests/fixtures/company.20261207.idx");

    /// A `company.` row's form is the words from the `Form Type` column to its CIK, cut at 15
    /// characters as SEC cuts it; its CIK, date and path are read from the end. 10 real lines of
    /// `company.20261207.idx`. Mutations 2026-12-10, each red here: the form read as the line's
    /// first word; as the word before the CIK; the column taken from the `CIK` heading.
    #[test]
    fn a_company_row_reads_its_form_from_the_form_type_column() {
        let read: Vec<(String, String, String)> = index_rows(DailyIndex::Company, COMPANY)
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row.form, row.cik, row.filed))
            .collect();
        let expected = [
            ("SCHEDULE 13G/A", "1770787", "20261207"),
            ("SCHEDULE 13G/A", "1770787", "20261207"),
            ("497K", "1969674", "20261207"),
            ("DEF 14A", "1757715", "20261207"),
            ("NT 10-Q", "1091326", "20261207"),
            ("10-K/A", "1871181", "20261207"),
            ("10-K", "1002590", "20261207"),
            ("10-K", "1999261", "20261207"),
            ("SEC STAFF LETTE", "2095898", "20261204"),
            ("SEC STAFF LETTE", "2149773", "20261204"),
        ]
        .map(|(form, cik, filed)| (form.to_owned(), cik.to_owned(), filed.to_owned()));
        assert_eq!(read, expected);
        assert_eq!(
            expected.iter().map(|(form, ..)| form.len()).max(),
            Some(FORM_TYPE_WIDTH)
        );
    }

    /// A body whose heading does not start `Company Name` is no `company.` index, whatever its
    /// rows: a `form.` body read so would give each row a name's fragment as its form. Mutation
    /// 2026-12-10, the heading's first column not checked: red here.
    #[test]
    fn a_form_index_body_is_no_company_index() {
        let form_body = COMPANY.replace(
            "Company Name                                                  Form Type   CIK",
            "Form Type   Company Name                                                  CIK",
        );
        assert_eq!(
            (
                DailyIndex::Company.table(&form_body),
                DailyIndex::Form
                    .table(&form_body)
                    .map(|table| table.lines.len()),
            ),
            (None, Some(10))
        );
    }

    /// A line whose name runs into the form column, or whose form column starts with a space,
    /// does not read. Mutation 2026-12-10, the two checks dropped: red here.
    #[test]
    fn a_company_line_off_the_form_column_does_not_read() {
        let table = DailyIndex::Company.table(COMPANY);
        let name = "A".repeat(62);
        let control = format!(" {:<61}10-K             1002590     20261207    edgar/data/1002590/0001193125-26-489707.txt", "STAR GROUP, L.P.");
        let lines = [
            format!("{name}10-K             1002590     20261207    edgar/data/1002590/0001193125-26-489707.txt"),
            format!("{:<62} 10-K           1002590     20261207    edgar/data/1002590/0001193125-26-489707.txt", "STAR GROUP, L.P."),
            control,
        ];
        assert_eq!(
            lines.map(|line| table.as_ref().and_then(|table| table.row(&line))),
            [
                None,
                None,
                Some(IndexRow {
                    form: "10-K".to_owned(),
                    cik: "1002590".to_owned(),
                    filed: "20261207".to_owned(),
                    path: "edgar/data/1002590/0001193125-26-489707.txt".to_owned(),
                })
            ]
        );
    }

    /// Mutation 2026-12-10, the `form` prefix in both urls: red here.
    #[test]
    fn each_index_is_asked_under_its_own_file_name() {
        let urls = day("2026-12-07")
            .map(|on| [DailyIndex::Form, DailyIndex::Company].map(|index| index.url(on)));
        let folder = "https://www.sec.gov/Archives/edgar/daily-index/2026/QTR4";
        assert_eq!(
            urls,
            Some([
                format!("{folder}/form.20261207.idx"),
                format!("{folder}/company.20261207.idx")
            ])
        );
    }

    /// A `form.*.idx` name whose date is not eight digits of a real day refuses the listing:
    /// chrono reads `2026111` as 2026-11-01 (review of 2026-11-27). Mutations 2026-11-27, the
    /// width check dropped; the digit check dropped (`2026 111` read as a day): red here.
    #[test]
    fn a_form_index_name_that_is_no_yyyymmdd_day_refuses_the_listing() {
        let named = |name: &str| {
            let body = format!(r#"{{"directory": {{"item": [{{"name": "{name}"}}]}}}}"#);
            listed_days(body.as_bytes(), DailyIndex::Form).map_err(|_| "unparseable")
        };
        assert_eq!(
            [
                "form.2026111.idx",
                "form.2026XX12.idx",
                "form.2026 111.idx",
                "form.20261131.idx",
                "form.20261112.idx"
            ]
            .map(named),
            [
                Err("unparseable"),
                Err("unparseable"),
                Err("unparseable"),
                Err("unparseable"),
                Ok(vec![day("2026-11-12")].into_iter().flatten().collect())
            ]
        );
    }

    /// Both spellings of `Last Data Received`; no header is `None`. Mutation 2026-11-27, `%b` for
    /// `%B`: red here.
    #[test]
    fn last_data_received_reads_both_spellings_of_the_month() {
        let read = [
            "Description: x\nLast Data Received:    Nov 10, 2026\n",
            "Last Data Received:    November 10, 2026\n",
            "Description: x\n",
            "Last Data Received:    10 Nov 2026\n",
        ]
        .map(last_data_received);
        assert_eq!(read, [day("2026-11-10"), day("2026-11-10"), None, None]);
    }

    /// A listing item's `last-modified` is New York time: `form.20261110.idx`'s reads the instant
    /// its `Last-Modified` header carried, 0 s apart, as measured 2026-11-13
    /// (`probes/observation_lag/PREREGISTRATION.md`). Mutation 2026-11-27, the zone UTC: red here.
    #[test]
    fn a_listed_write_is_new_york_time_and_equals_the_files_last_modified() {
        let listing = br#"{"directory": {"item": [
            {"name": "form.20261110.idx", "last-modified": "11/10/2026 10:01:42 PM"}]}}"#;
        let header = http_date("Wed, 11 Nov 2026 03:01:42 GMT");
        assert_eq!(
            listed_writes(listing, DailyIndex::Form)
                .map(|writes| writes.first().map(|(_, at)| *at)),
            Ok(header)
        );
    }

    /// A listed write in the spring-forward hour, which New York time skips, reads at the offset
    /// in force before the change. Before 2026-11-27 it refused the listing as having no
    /// `last-modified`, so no later listing of that quarter was ever usable (review F-NEW-1).
    #[test]
    fn a_listed_write_in_the_skipped_spring_hour_reads_at_the_offset_before_the_change() {
        let listing = br#"{"directory": {"item": [
            {"name": "form.20260306.idx", "last-modified": "03/08/2026 02:30:00 AM"}]}}"#;
        let header = http_date("Sun, 08 Mar 2026 07:30:00 GMT");
        assert_eq!(
            listed_writes(listing, DailyIndex::Form)
                .map(|writes| writes.first().map(|(_, at)| *at)),
            Ok(header)
        );
    }

    /// A body with no `directory.item` array is no listing; an empty array is a listing of no
    /// day. Before 2026-11-27 `{}` read as no day, and filingvault held it as a complete quarter.
    #[test]
    fn a_body_with_no_item_array_is_unparseable_and_an_empty_one_lists_no_day() {
        let read = [
            &b"{}"[..],
            br#"{"directory": {"item": {}}}"#,
            br#"{"directory": {"item": []}}"#,
        ]
        .map(|body| listed_days(body, DailyIndex::Company).map_err(|_| "unparseable"));
        assert_eq!(
            read,
            [Err("unparseable"), Err("unparseable"), Ok(Vec::new())]
        );
    }
}
