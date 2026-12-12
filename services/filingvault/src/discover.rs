//! Discovery by SEC's daily index and each filing's manifest (architecture.md section 12.3):
//! the requests, how each answer reads, how a filing is dated, and which quarters and days a run
//! asks. Pure: no store and no socket.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use canon::FileDigest;
use chrono::{DateTime, NaiveDate, Utc};
use filing_contract::{Document, Manifest};
use news_provider::robots::Robots;
use news_provider::{
    Provenance, RawResponse, Request, RequestPhase, SourceId, TargetWindow, TransportError,
    TransportKind, Verdict,
};
use pit::datedness::{archive_observation, Published};
use pit::{MeasuredLag, ObservationTime, ValidTime};
use sec_edgar::{
    acceptance_instant, body_of_200, bytes_of_200, filing_of, listed_writes, DailyIndex, Quarter,
    ACCEPTANCE_FORMAT, ACCEPTANCE_ZONE, HOST,
};

use crate::error::FilingsError;
use crate::rules::{form_family, Exhibits};
use crate::store::{Ask, DocumentToAsk, Filed, IndexAttempt, Kind, Listed, ToAsk};

/// The ledger's source of every filings request; the `Wire`'s per-IP bucket is SEC's shared one.
pub const SOURCE: &str = "edgar_filings";
/// The daily index a run lists and reads: `form.` is not in the listing after 2026-12-04 (the
/// daily-index format probe's outcome (b), architecture.md section 12.3).
pub const DAILY_INDEX: DailyIndex = DailyIndex::Company;
/// 64 MiB: the largest primary document seen is 23.71 MiB (architecture.md section 12.3).
pub const BODY_LIMIT: u64 = 64 * 1_024 * 1_024;
/// The newest listed days every run asks again, so a day written late is read (section 12.2).
pub const TRAILING_DAYS: usize = 3;
/// A past quarter is complete once a usable listing of it is received more than this many days
/// after its last day. The QS-3 rule registered before its run, ceil(max L_q) + 1 over 2024 Q4 to
/// 2026 Q3, 2026-11-27: the ceiling of that run, since each listing was last written before its
/// quarter ended (section 12.2, QS-3 "Caps the result").
pub const QUARTER_SETTLE_DAYS: u64 = 1;
const ROBOTS_PATH: &str = "/robots.txt";
const OK: u16 = 200;
const NOT_FOUND: u16 = 404;

/// A request of the filings context: `<kind>/<target>` is the only field that carries the kind;
/// the news-only fields hold the constants section 12.1's table names.
#[must_use]
pub fn request(ask: &Ask, provenance: Provenance) -> Request {
    Request {
        source: SourceId::new(SOURCE),
        target_window: TargetWindow::new(ask.window()),
        phase: match ask.kind {
            Kind::Document => RequestPhase::Document,
            Kind::Robots | Kind::Listing | Kind::Index | Kind::Manifest => RequestPhase::Index,
        },
        provenance,
        url: ask.url.clone(),
        headers: Vec::new(),
        params: Vec::new(),
        universe_version: FileDigest::of(&[]),
        listed_date: None,
        names_ticker: false,
        hosts_version: None,
        extract_version: None,
    }
}

fn ask(kind: Kind, target: String, url: String, forms: Option<Vec<String>>) -> Ask {
    Ask {
        kind,
        target,
        url,
        forms,
        body_limit: BODY_LIMIT,
        rules_version: None,
    }
}

#[must_use]
pub fn robots_ask() -> Ask {
    ask(
        Kind::Robots,
        HOST.to_owned(),
        format!("https://{HOST}{ROBOTS_PATH}"),
        None,
    )
}

#[must_use]
pub fn listing_ask(quarter: Quarter) -> Ask {
    ask(
        Kind::Listing,
        quarter.label(),
        sec_edgar::listing_url(quarter.first_day()),
        None,
    )
}

#[must_use]
pub fn index_ask(day: NaiveDate, forms: &[String]) -> Ask {
    ask(
        Kind::Index,
        crate::store::day_text(day),
        DAILY_INDEX.url(day),
        Some(forms.to_vec()),
    )
}

/// A filing's manifest under the lowest CIK that listed it, asked under the rules file's sha256.
/// A stored CIK or accession the url cannot be built from is `input_unparseable`.
pub fn manifest_ask(filing: &ToAsk, rules_version: &str) -> Result<Ask, FilingsError> {
    let url = sec_edgar::manifest_url(&filing.lowest_cik, &filing.accession).ok_or_else(|| {
        FilingsError::Unparseable {
            what: format!("the stored filing {}", filing.accession),
            why: format!("no manifest url under CIK {:?}", filing.lowest_cik),
        }
    })?;
    Ok(Ask {
        rules_version: Some(rules_version.to_owned()),
        ..ask(Kind::Manifest, filing.accession.clone(), url, None)
    })
}

/// A filing's file in its manifest's folder, under the CIK the manifest was read under, target
/// `<accession>/<file>`. A stored name no url can carry is `input_unparseable`.
pub fn document_ask(document: &DocumentToAsk) -> Result<Ask, FilingsError> {
    let url = sec_edgar::document_url(&document.lowest_cik, &document.accession, &document.file)
        .ok_or_else(|| FilingsError::Unparseable {
            what: format!(
                "the stored document {}/{}",
                document.accession, document.file
            ),
            why: format!("no url under CIK {:?}", document.lowest_cik),
        })?;
    Ok(ask(
        Kind::Document,
        format!("{}/{}", document.accession, document.file),
        url,
        None,
    ))
}

/// A 200 whose decoded body is empty: nothing of the file is held (row R6).
pub const DOCUMENT_EMPTY: &str = "document_empty";
/// A 200 that is SEC's traffic page, not the file: transient, so the filing stays open (owner
/// decision 2026-11-28).
pub const DOCUMENT_TRAFFIC_PAGE: &str = "document_traffic_page";

/// A document's verdict: a 200 with a body is usable, an empty one a permanent failure named
/// [`DOCUMENT_EMPTY`], a traffic page a transient failure named [`DOCUMENT_TRAFFIC_PAGE`]; every
/// other answer as SEC's statuses read, a body over the limit a permanent failure stored cut.
#[must_use]
pub fn document_read(
    answer: &Result<RawResponse, TransportError>,
) -> (Verdict, Option<&'static str>) {
    match bytes_of_200(answer) {
        Ok([]) => (Verdict::PermanentFailure, Some(DOCUMENT_EMPTY)),
        Ok(body) if sec_edgar::is_traffic_page(body) => {
            (Verdict::TransientFailure, Some(DOCUMENT_TRAFFIC_PAGE))
        }
        Ok(_) => (Verdict::Usable, None),
        Err(verdict) => (verdict, None),
    }
}

/// SEC's traffic page served 200 (`sec_edgar::is_traffic_page`): no answer to any kind, so each
/// reader reads `transient_failure` and the run counts it (owner decision 2026-11-29).
#[must_use]
pub fn traffic_page(answer: &Result<RawResponse, TransportError>) -> bool {
    bytes_of_200(answer).is_ok_and(sec_edgar::is_traffic_page)
}

/// A 200 whose body was lost: it may have been the traffic page, so the traffic stop neither
/// counts nor resets on it (review 2026-11-29, F1). A body over [`BODY_LIMIT`] is no such page.
#[must_use]
pub fn lost_after_200(failed: &TransportError) -> bool {
    failed.status() == Some(OK) && failed.kind() == TransportKind::Conversation
}

/// The page's accession is not the listed one.
pub const ACCESSION_MISMATCH: &str = "manifest_accession_mismatch";
/// No entry's type is the form, or more than one is.
pub const NO_PRIMARY_DOCUMENT: &str = "no_primary_document";
pub const PRIMARY_DOCUMENT_AMBIGUOUS: &str = "primary_document_ambiguous";
/// The primary document's name holds a byte `sec_edgar::addressable` refuses: no url asks it.
pub const PRIMARY_DOCUMENT_UNADDRESSABLE: &str = "primary_document_unaddressable";
/// The header's form has no exhibit list: its family is no family of the rules' forms.
pub const FORM_WITHOUT_EXHIBIT_LIST: &str = "form_without_exhibit_list";
/// A selected exhibit's name holds a byte `sec_edgar::addressable` refuses (owner decision
/// 2026-11-30): the manifest is refused, as for the primary document.
pub const EXHIBIT_UNADDRESSABLE: &str = "exhibit_unaddressable";
/// A `FILING-DATE`, `PERIOD` or `DATE-CHANGED` of 8 digits that is no calendar day, `20261399`.
pub const MANIFEST_DAY_UNREADABLE: &str = "manifest_day_unreadable";

/// A usable manifest's days, read once by [`manifest_read`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestDays {
    pub filed: NaiveDate,
    pub period: Option<NaiveDate>,
}

/// A manifest read: the page, its primary document and the exhibits the rules select, or the
/// refusal a usable 200 became.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestRead {
    Read {
        manifest: Box<Manifest>,
        primary: Document,
        exhibits: Vec<Document>,
        days: ManifestDays,
    },
    /// A 200 refused by name: `filing_contract::Refusal::name` or one of the seven above.
    Refused(&'static str),
    /// Any other answer; its verdict says what it was.
    NotRead,
}

/// A manifest's verdict: a 200 that reads, names the listed accession, states calendar days, holds
/// one entry whose type is its form and a url for each selected file is usable; a 200 that does
/// not is a permanent failure with its body kept, so the filing is not asked again; a
/// [`traffic_page`] is transient.
#[must_use]
pub fn manifest_read(
    answer: &Result<RawResponse, TransportError>,
    accession: &str,
    listed: &Exhibits,
) -> (Verdict, ManifestRead) {
    let body = match bytes_of_200(answer) {
        Ok(_) if traffic_page(answer) => return (Verdict::TransientFailure, ManifestRead::NotRead),
        Ok(body) => body,
        Err(verdict) => return (verdict, ManifestRead::NotRead),
    };
    let refused = |name| (Verdict::PermanentFailure, ManifestRead::Refused(name));
    let manifest = match filing_contract::manifest(body) {
        Ok(manifest) => manifest,
        Err(why) => return refused(why.name()),
    };
    if manifest.accession != accession {
        return refused(ACCESSION_MISMATCH);
    }
    let Some(days) = manifest_days(&manifest) else {
        return refused(MANIFEST_DAY_UNREADABLE);
    };
    let typed: Vec<&Document> = manifest
        .documents
        .iter()
        .filter(|entry| entry.kind == manifest.form)
        .collect();
    let primary = match typed.as_slice() {
        [primary] => (*primary).clone(),
        [] => return refused(NO_PRIMARY_DOCUMENT),
        _ => return refused(PRIMARY_DOCUMENT_AMBIGUOUS),
    };
    if !sec_edgar::addressable(&primary.file) {
        return refused(PRIMARY_DOCUMENT_UNADDRESSABLE);
    }
    let Some(exhibits) = selected_exhibits(&manifest, listed) else {
        return refused(FORM_WITHOUT_EXHIBIT_LIST);
    };
    if exhibits
        .iter()
        .any(|exhibit| !sec_edgar::addressable(&exhibit.file))
    {
        return refused(EXHIBIT_UNADDRESSABLE);
    }
    (
        Verdict::Usable,
        ManifestRead::Read {
            manifest: Box::new(manifest),
            primary,
            exhibits,
            days,
        },
    )
}

/// The entries the list of the manifest's form family selects, in page order: a type equal to an
/// entry `T` or `T.<suffix>`, ignoring ASCII case (owner decision 2026-11-30), in a file whose
/// last extension is a text one, any case.
/// Every entry starts `EX-` (`rules::read`) and no form of the committed rules does, so the
/// primary is not selected twice. `None` when the family has no list.
#[must_use]
pub fn selected_exhibits(manifest: &Manifest, listed: &Exhibits) -> Option<Vec<Document>> {
    let types = listed.by_family.get(form_family(&manifest.form))?;
    let typed = |kind: &str| {
        types.iter().any(|entry| {
            kind.split_at_checked(entry.len())
                .is_some_and(|(head, rest)| {
                    head.eq_ignore_ascii_case(entry) && (rest.is_empty() || rest.starts_with('.'))
                })
        })
    };
    let text = |file: &str| {
        file.rsplit_once('.').is_some_and(|(_, extension)| {
            listed
                .text_extensions
                .iter()
                .any(|text| text.eq_ignore_ascii_case(extension))
        })
    };
    Some(
        manifest
            .documents
            .iter()
            .filter(|entry| typed(&entry.kind) && text(&entry.file))
            .cloned()
            .collect(),
    )
}

/// Every `YYYYMMDD` the page states as a calendar day, or `None` when one is not.
fn manifest_days(manifest: &Manifest) -> Option<ManifestDays> {
    let day = |text: &str| NaiveDate::parse_from_str(text, sec_edgar::INDEX_DATE).ok();
    let changed = manifest
        .filers
        .iter()
        .flat_map(|filer| &filer.former_names)
        .all(|former| day(&former.date_changed).is_some());
    let period = match manifest.period.as_deref() {
        Some(text) => Some(day(text)?),
        None => None,
    };
    changed.then_some(ManifestDays {
        filed: day(&manifest.filed)?,
        period,
    })
}

/// The rows a usable manifest commits, dated (section 12.3, "Time"): `ValidTime` is the
/// acceptance read in New York, or the manifest's filed day when it has none that parses, never
/// a midnight; `ObservationTime` is `pit`'s archive bound from the filing's earliest index day and
/// that row's `Date Filed`, plus the lag. A bound `pit` cannot place is `input_unparseable`.
pub fn filed(
    manifest: Manifest,
    primary: Document,
    exhibits: Vec<Document>,
    days: ManifestDays,
    filing: &ToAsk,
    lag: &MeasuredLag,
    manifest_version: &str,
) -> Result<Filed, FilingsError> {
    let ManifestDays {
        filed: filed_day,
        period,
    } = days;
    let valid = manifest
        .acceptance
        .as_deref()
        .and_then(|raw| acceptance_instant(raw, ACCEPTANCE_FORMAT, ACCEPTANCE_ZONE))
        .map_or(
            Published::On {
                day: filed_day,
                tz: ACCEPTANCE_ZONE,
            },
            |at| Published::At(ValidTime::new(at)),
        );
    let unplaced = |why: String| FilingsError::Unparseable {
        what: format!("the observation of {}", manifest.accession),
        why,
    };
    let observed: ObservationTime = archive_observation(
        valid,
        Some(filing.filed_day),
        filing.index_day,
        ACCEPTANCE_ZONE,
        lag,
    )
    .map_err(|why| unplaced(why.to_string()))?
    .ok_or_else(|| unplaced("no instant bounds it".to_owned()))?;
    Ok(Filed {
        period,
        filed_day,
        valid,
        observed,
        lowest_cik: filing.lowest_cik.clone(),
        manifest_version: manifest_version.to_owned(),
        documents: std::iter::once(primary).chain(exhibits).collect(),
        manifest,
    })
}

/// Why robots.txt stops a run; `details.reason` of `robots_stopped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RobotsStop {
    Disallowed,
    Unparseable,
    CrawlDelayOverInterval,
    NotAnswered,
}

impl RobotsStop {
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Disallowed => "disallowed",
            Self::Unparseable => "unparseable",
            Self::CrawlDelayOverInterval => "crawl_delay_over_interval",
            Self::NotAnswered => "not_answered",
        }
    }
}

/// 200 is usable and 404 empty (no rules); a [`traffic_page`] transient; every other answer as
/// SEC's statuses read.
#[must_use]
pub fn robots_verdict(answer: &Result<RawResponse, TransportError>) -> Verdict {
    match answer {
        Ok(response) if response.status() == NOT_FOUND => Verdict::Empty,
        _ if traffic_page(answer) => Verdict::TransientFailure,
        _ => body_of_200(answer).map_or_else(|failed| failed, |_| Verdict::Usable),
    }
}

/// The rules the run is held to, `None` for a 404, or why the run asks nothing more: a body that
/// does not parse, a Crawl-delay over our interval, or any other answer, a [`traffic_page`]
/// included (section 12.3).
pub fn robots_rules(
    answer: &Result<RawResponse, TransportError>,
    interval: Duration,
) -> Result<Option<Robots>, RobotsStop> {
    let response = match answer {
        Ok(response) if response.status() == NOT_FOUND => return Ok(None),
        Ok(response) if response.status() == OK && !traffic_page(answer) => response,
        _ => return Err(RobotsStop::NotAnswered),
    };
    let rules = Robots::parse(response.body()).map_err(|_| RobotsStop::Unparseable)?;
    if rules.crawl_delay().is_some_and(|delay| delay > interval) {
        return Err(RobotsStop::CrawlDelayOverInterval);
    }
    Ok(Some(rules))
}

/// Whether `url`'s path may be asked under `rules`; no rules allow every path.
#[must_use]
pub fn allowed(rules: Option<&Robots>, url: &str) -> bool {
    let path = url.split_once(HOST).map_or(url, |(_, path)| path);
    rules.is_none_or(|rules| rules.allows(path))
}

/// A listed day and the instant the listing says its index was last written.
pub type Written = (NaiveDate, DateTime<Utc>);

/// A listing's verdict and the days it names: a listing naming no day is `empty`; one that is no
/// directory listing, or names a day outside `quarter`, a permanent failure with its body kept;
/// a [`traffic_page`] transient.
#[must_use]
pub fn listing_read(
    answer: &Result<RawResponse, TransportError>,
    quarter: Quarter,
) -> (Verdict, Vec<Written>) {
    match body_of_200(answer) {
        Err(verdict) => (verdict, Vec::new()),
        Ok(_) if traffic_page(answer) => (Verdict::TransientFailure, Vec::new()),
        Ok(body) => match listed_writes(body.as_bytes(), DAILY_INDEX) {
            Ok(days) if days.iter().any(|(day, _)| Quarter::of(*day) != quarter) => {
                (Verdict::PermanentFailure, Vec::new())
            }
            Ok(days) if days.is_empty() => (Verdict::Empty, days),
            Ok(days) => (Verdict::Usable, days),
            Err(_) => (Verdict::PermanentFailure, Vec::new()),
        },
    }
}

/// An index's verdict and its rows of a listed form. A body that is no index or holds no line,
/// a line of a listed form that is no whole filing (`sec_edgar::filing_of`), and a line that does
/// not read as a row and holds a listed form as a word, are permanent failures, never a quiet day
/// or a dropped row; a [`traffic_page`] is transient.
#[must_use]
pub fn index_read(
    answer: &Result<RawResponse, TransportError>,
    forms: &[String],
) -> (Verdict, Vec<Listed>) {
    let body = match body_of_200(answer) {
        Ok(_) if traffic_page(answer) => return (Verdict::TransientFailure, Vec::new()),
        Ok(body) => body,
        Err(verdict) => return (verdict, Vec::new()),
    };
    let Some(table) = DAILY_INDEX
        .table(&body)
        .filter(|table| !table.lines.is_empty())
    else {
        return (Verdict::PermanentFailure, Vec::new());
    };
    let listed_form = |form: &str| forms.iter().any(|listed| listed == form);
    let mut listed = Vec::new();
    for line in &table.lines {
        let row = match table.row(line) {
            Some(row) if listed_form(&row.form) => row,
            Some(_) => continue,
            None if line.split_whitespace().any(listed_form) => {
                return (Verdict::PermanentFailure, Vec::new())
            }
            None => continue,
        };
        let Some(filing) = filing_of(&row) else {
            return (Verdict::PermanentFailure, Vec::new());
        };
        listed.push(Listed {
            cik: filing.cik,
            accession: filing.accession,
            form: row.form,
            filed_day: filing.filed,
        });
    }
    if listed.is_empty() {
        (Verdict::Empty, listed)
    } else {
        (Verdict::Usable, listed)
    }
}

/// The day a 200's index body says it holds (`Last Data Received`); `None` for any other answer
/// or a body without the header.
#[must_use]
pub fn index_data_day(answer: &Result<RawResponse, TransportError>) -> Option<NaiveDate> {
    body_of_200(answer)
        .ok()
        .and_then(|body| sec_edgar::last_data_received(&body))
}

/// What the ledger knows of an index day (architecture.md section 12.2). Every state but `Asked`
/// is "unasked" there; the split keeps "we looked and failed" apart from "we did not look".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DayState {
    /// A usable or empty answer under a form list holding every form of the current one.
    Asked,
    /// Such an answer only under a narrower list.
    Narrower,
    /// Cut at a limit at least the one in force: asked again only under a higher one.
    Truncated,
    /// Sent, and no answer above: a failure, or a status we kept nothing of.
    Failed,
    /// No attempt was sent, or none came back before its run died.
    Unasked,
}

impl DayState {
    pub const ALL: [Self; 5] = [
        Self::Asked,
        Self::Narrower,
        Self::Truncated,
        Self::Failed,
        Self::Unasked,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Asked => "asked",
            Self::Narrower => "narrower",
            Self::Truncated => "truncated",
            Self::Failed => "failed",
            Self::Unasked => "unasked",
        }
    }
}

/// The state of each day any attempt names, under the current form list and body limit.
#[must_use]
pub fn day_states(
    attempts: &[IndexAttempt],
    forms: &[String],
    limit: u64,
) -> BTreeMap<NaiveDate, DayState> {
    let mut states: BTreeMap<NaiveDate, DayState> = BTreeMap::new();
    for attempt in attempts {
        let answered = matches!(attempt.verdict.as_deref(), Some("usable" | "empty"));
        let state = if answered && forms.iter().all(|form| attempt.forms.contains(form)) {
            DayState::Asked
        } else if answered {
            DayState::Narrower
        } else if attempt.truncated && attempt.body_limit >= limit {
            DayState::Truncated
        } else if attempt.outcome == "failed" || attempt.status.is_some() {
            DayState::Failed
        } else {
            DayState::Unasked
        };
        let kept = states.entry(attempt.day).or_insert(state);
        *kept = (*kept).min(state);
    }
    states
}

/// The quarters a run asks for a listing, newest first: the current one always, and each other
/// quarter of the fill window while it is not complete ([`QUARTER_SETTLE_DAYS`]). A step back
/// that does not go back is an error and never a loop.
pub fn quarters_to_ask(
    fill_start: NaiveDate,
    current: Quarter,
    received_after_end: &BTreeSet<Quarter>,
) -> Result<Vec<Quarter>, FilingsError> {
    walk_back(fill_start, current, received_after_end, Quarter::previous)
}

fn walk_back(
    fill_start: NaiveDate,
    current: Quarter,
    received_after_end: &BTreeSet<Quarter>,
    step: impl Fn(Quarter) -> Quarter,
) -> Result<Vec<Quarter>, FilingsError> {
    let oldest = Quarter::of(fill_start);
    let mut quarters = vec![current];
    let mut quarter = current;
    loop {
        let next = step(quarter);
        if next >= quarter {
            return Err(FilingsError::FillWindow(format!(
                "the quarter before {} is {}",
                quarter.label(),
                next.label()
            )));
        }
        if next < oldest {
            return Ok(quarters);
        }
        if !received_after_end.contains(&next) {
            quarters.push(next);
        }
        quarter = next;
    }
}

/// Asked days SEC wrote again after we read them (review QS-2): the listed write is after the
/// newest usable or empty answer was received, and after its `Last-Modified` where one parses.
/// One answer received after the write ends it, whatever its header says (review N4).
pub fn rewritten_days(
    listed: &BTreeMap<NaiveDate, DateTime<Utc>>,
    attempts: &[IndexAttempt],
) -> Result<BTreeSet<NaiveDate>, FilingsError> {
    let mut read: BTreeMap<NaiveDate, Answered> = BTreeMap::new();
    for attempt in attempts.iter().filter(|attempt| answered(attempt)) {
        read.insert(attempt.day, answer_times(attempt)?);
    }
    Ok(read
        .into_iter()
        .filter(|(day, answer)| !read_after(listed.get(day), *answer))
        .map(|(day, _)| day)
        .collect())
}

/// An answer's `received_at` and the `Last-Modified` it stored, where one parses.
type Answered = (DateTime<Utc>, Option<DateTime<Utc>>);

fn answered(attempt: &IndexAttempt) -> bool {
    matches!(attempt.verdict.as_deref(), Some("usable" | "empty"))
}

fn answer_times(attempt: &IndexAttempt) -> Result<Answered, FilingsError> {
    let received = attempt
        .received
        .as_deref()
        .ok_or_else(|| FilingsError::Unparseable {
            what: format!("the answer of attempt {}", attempt.seq),
            why: "no received_at".to_owned(),
        })
        .and_then(crate::collect::instant)?;
    let header = crate::store::stored_last_modified(attempt.headers.as_deref())?;
    Ok((received, header.as_deref().and_then(sec_edgar::http_date)))
}

/// Whether an answer was read after the day's listed write: received after it, or carrying a
/// `Last-Modified` at or after it. A day no listing dates is read after by any answer.
fn read_after(written: Option<&DateTime<Utc>>, (received, stored): Answered) -> bool {
    written.is_none_or(|written| *written <= received || stored.is_some_and(|at| *written <= at))
}

/// Per day, the `closed_at` from which its reads first made it asked and not rewritten: the
/// later of its first answer under every form in `forms` ([`day_states`]) and its first answer
/// read after the day's newest listed write ([`rewritten_days`]). A later read of a day nobody
/// wrote again does not move it: first sighting (review of PR #108, 2026-11-29).
pub fn first_complete_reads(
    listed: &BTreeMap<NaiveDate, DateTime<Utc>>,
    attempts: &[IndexAttempt],
    forms: &[String],
) -> Result<BTreeMap<NaiveDate, String>, FilingsError> {
    fn earliest<'a>(kept: &mut BTreeMap<NaiveDate, &'a str>, day: NaiveDate, at: &'a str) {
        let first = kept.entry(day).or_insert(at);
        *first = (*first).min(at);
    }
    let mut asked: BTreeMap<NaiveDate, &str> = BTreeMap::new();
    let mut after: BTreeMap<NaiveDate, &str> = BTreeMap::new();
    for attempt in attempts.iter().filter(|attempt| answered(attempt)) {
        if forms.iter().all(|form| attempt.forms.contains(form)) {
            earliest(&mut asked, attempt.day, &attempt.closed);
        }
        if read_after(listed.get(&attempt.day), answer_times(attempt)?) {
            earliest(&mut after, attempt.day, &attempt.closed);
        }
    }
    Ok(asked
        .into_iter()
        .filter_map(|(day, asked)| {
            after
                .get(&day)
                .map(|after| (day, asked.max(after).to_owned()))
        })
        .collect())
}

/// The index days a run asks, each list newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaysToAsk {
    /// The trailing [`TRAILING_DAYS`] listed days before the run's date, not cut: asked whatever
    /// the filing budget says.
    pub trailing: Vec<NaiveDate>,
    /// Every other listed day on or after `forward_from`, the first collect run's date, not
    /// asked or cut, or asked and `rewritten` since: asked whatever the budget says.
    pub forward: Vec<NaiveDate>,
    /// The same of the fill window before `forward_from`: asked while the open filings are
    /// under the budget (section 12.2).
    pub older: Vec<NaiveDate>,
    /// The oldest trailing day, or `forward_from` when it is older: a filing whose earliest index
    /// day is on or after it is asked past the budget, as its day is (owner decision 2026-11-28).
    pub exempt_from: NaiveDate,
}

#[must_use]
pub fn days_to_ask(
    listed: &BTreeSet<NaiveDate>,
    states: &BTreeMap<NaiveDate, DayState>,
    rewritten: &BTreeSet<NaiveDate>,
    fill_start: NaiveDate,
    forward_from: NaiveDate,
    run_date: NaiveDate,
) -> DaysToAsk {
    let window: Vec<NaiveDate> = listed
        .iter()
        .rev()
        .copied()
        .filter(|day| *day < run_date && *day >= fill_start)
        .collect();
    let (trailing, rest) = window.split_at(window.len().min(TRAILING_DAYS));
    let exempt_from = trailing
        .last()
        .map_or(forward_from, |oldest| (*oldest).min(forward_from));
    let state = |day: &NaiveDate| states.get(day).copied().unwrap_or(DayState::Unasked);
    let (forward, older) = rest
        .iter()
        .copied()
        .filter(|day| match state(day) {
            DayState::Asked => rewritten.contains(day),
            DayState::Truncated => false,
            _ => true,
        })
        .partition(|day| *day >= forward_from);
    DaysToAsk {
        trailing: trailing
            .iter()
            .copied()
            .filter(|day| state(day) != DayState::Truncated)
            .collect(),
        forward,
        older,
        exempt_from,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap_or_default()
    }

    /// A step that does not go back ends the walk at once with an error. On 2026-11-27,
    /// `Quarter::of` mutated to `month % 12` grew the walk to 87 GB resident and panicked the host
    /// kernel; here the step itself panics after 10 calls. Mutation 2026-11-27, the check dropped.
    #[test]
    fn a_quarter_step_that_does_not_go_back_is_an_error_and_never_a_loop() {
        let current = Quarter::of(day("2026-11-12"));
        let fill_start = day("2025-08-13");
        let none = BTreeSet::new();
        let labels = |walked: Result<Vec<Quarter>, FilingsError>| {
            walked.map(|quarters| quarters.into_iter().map(Quarter::label).collect::<Vec<_>>())
        };
        let calls = std::cell::Cell::new(0);
        let stuck = walk_back(fill_start, current, &none, |quarter| {
            calls.set(calls.get() + 1);
            assert!(calls.get() <= 10, "the walk did not stop");
            quarter
        })
        .map_err(|why| why.code());
        assert_eq!(
            (
                labels(quarters_to_ask(fill_start, current, &none)).ok(),
                stuck,
                calls.get(),
            ),
            (
                Some(
                    [
                        "2026/QTR4",
                        "2026/QTR3",
                        "2026/QTR2",
                        "2026/QTR1",
                        "2025/QTR4",
                        "2025/QTR3"
                    ]
                    .map(str::to_owned)
                    .to_vec()
                ),
                Err(crate::error::ErrorCode::InputUnparseable),
                1,
            )
        );
    }

    fn answered(body: &str) -> Result<RawResponse, TransportError> {
        let at = pit::ObservationTime::new(chrono::DateTime::UNIX_EPOCH);
        let attempt = news_provider::AttemptId::recorded("a");
        Ok(RawResponse::new(
            attempt,
            OK,
            body.as_bytes().to_vec(),
            at,
            at,
        ))
    }

    /// A `company.` heading whose `Form Type` starts at byte 14, and a row in its columns.
    const HEAD: &str = "Company Name  Form Type  CIK\n      Date Filed  File Name\n-----------\n";
    const GOOD: &str =
        "ACME CORP     10-K  320193  20261110  edgar/data/320193/0000320193-26-000071.txt";

    /// Each listed row is a filing with every field read, or the day fails: never a made-up CIK,
    /// a dropped row or a quiet day (review of 2026-11-27, findings F2 and EF3). Mutations
    /// 2026-11-27, each red here: a row whose path names no accession dropped; an index of no line
    /// after its separator read `empty`. Mutations 2026-12-10, each red here: a line that does not
    /// read skipped whatever it holds; the form read as the word before the CIK (`NT 10-K`).
    #[test]
    fn a_listed_index_row_is_read_whole_or_the_day_fails() {
        let forms = ["10-K".to_owned(), "10-K/A".to_owned()];
        let row = |name: &str, rest: &str| format!("{HEAD}{name:<14}{rest}\n");
        let cases = [
            (HEAD.to_owned(), "permanent_failure", vec![]),
            (format!("{HEAD}\n  \n"), "permanent_failure", vec![]),
            (
                format!("{HEAD}{GOOD}\nBETA INC      8-K  X\n"),
                "usable",
                vec!["320193|0000320193-26-000071"],
            ),
            (
                format!("{HEAD}{}", GOOD.replace("320193  ", "0000320193  ")),
                "usable",
                vec!["320193|0000320193-26-000071"],
            ),
            (
                row(
                    "ACME",
                    "8-K  1  20261110  edgar/data/1/0000000001-26-000001.txt",
                ),
                "empty",
                vec![],
            ),
            (
                row(
                    "10-K FUND",
                    "8-K  1  20261110  edgar/data/1/0000000001-26-000001.txt",
                ),
                "empty",
                vec![],
            ),
            (
                row(
                    "ACME",
                    "NT 10-K  1  20261110  edgar/data/1/0000000001-26-000001.txt",
                ),
                "empty",
                vec![],
            ),
            (
                format!("{HEAD}{GOOD}\nBETA INC      10-K 1234\n"),
                "permanent_failure",
                vec![],
            ),
            (row("x", "10-K x y"), "permanent_failure", vec![]),
            (
                row(
                    "ACME CORP",
                    " 10-K  320193  20261110  edgar/data/320193/0000320193-26-000071.txt",
                ),
                "permanent_failure",
                vec![],
            ),
            (
                format!("{HEAD}{}", GOOD.replace("20261110", "2026111")),
                "permanent_failure",
                vec![],
            ),
            (
                format!("{HEAD}{}", GOOD.replace("data/320193/", "data/320194/")),
                "permanent_failure",
                vec![],
            ),
            (
                format!("{HEAD}{}", GOOD.replace("-26-000071.txt", "-26-71.txt")),
                "permanent_failure",
                vec![],
            ),
            (
                format!("{HEAD}{}", GOOD.replace("0000320193-26-000071.txt", "")),
                "permanent_failure",
                vec![],
            ),
            (
                format!("Form Type     Company Name  CIK\n-----------\n{}", GOOD),
                "permanent_failure",
                vec![],
            ),
        ];
        for (body, verdict, rows) in cases {
            let (read, listed) = index_read(&answered(&body), &forms);
            let listed: Vec<String> = listed
                .iter()
                .map(|row| format!("{}|{}", row.cik, row.accession))
                .collect();
            assert_eq!(
                (read.name(), listed),
                (verdict, rows.into_iter().map(str::to_owned).collect()),
                "{body}"
            );
        }
    }

    /// A listing is a `directory.item` array; one naming no day is `empty`; one naming no real day,
    /// or a day with no `last-modified` or of another quarter, a failure. Mutations 2026-11-27, each
    /// red here: a body that does not parse read `empty`; an empty listing read `usable`;
    /// `company.2026111.idx` read as 2026-11-01; a missing `last-modified` read as a default instant.
    #[test]
    fn a_listing_that_is_no_listing_fails_and_one_naming_no_day_is_empty() {
        let read = [
            "{}",
            "<html>",
            r#"{"directory": {"item": []}}"#,
            r#"{"directory": {"item": [{"name": "company.20261110.idx", "last-modified": "11/10/2026 10:01:42 PM"}]}}"#,
            r#"{"directory": {"item": [{"name": "company.2026111.idx", "last-modified": "11/01/2026 10:01:42 PM"}]}}"#,
            r#"{"directory": {"item": [{"name": "company.20261110.idx"}]}}"#,
            r#"{"directory": {"item": [{"name": "company.20270102.idx", "last-modified": "01/02/2027 10:01:42 PM"}]}}"#,
        ]
        .map(|body| {
            let (verdict, days) = listing_read(&answered(body), Quarter::of(day("2026-11-10")));
            (verdict.name(), days.len())
        });
        assert_eq!(
            read,
            [
                ("permanent_failure", 0),
                ("permanent_failure", 0),
                ("empty", 0),
                ("usable", 1),
                ("permanent_failure", 0),
                ("permanent_failure", 0),
                ("permanent_failure", 0)
            ]
        );
    }

    /// The best attempt of a day sets its state, and only an answer we kept nothing of is
    /// `failed` (review of 2026-11-27, PIT-6). Mutations 2026-11-27, each red here: the last
    /// attempt wins; `not_sent` read failed; a swept attempt read failed; the limit not compared.
    #[test]
    fn a_days_state_is_its_best_attempt_and_a_swept_answer_is_failed() {
        let full = ["10-K".to_owned(), "10-K/A".to_owned()];
        let attempt =
            |on: &str, outcome: &str, verdict: Option<&str>, status: Option<i64>| IndexAttempt {
                seq: 0,
                day: day(on),
                forms: full.to_vec(),
                body_limit: BODY_LIMIT,
                outcome: outcome.to_owned(),
                verdict: verdict.map(str::to_owned),
                status,
                truncated: false,
                headers: None,
                data_day: None,
                received: None,
                closed: String::new(),
            };
        let cut = |on: &str, limit: u64| IndexAttempt {
            truncated: true,
            body_limit: limit,
            ..attempt(on, "failed", Some("permanent_failure"), Some(200))
        };
        let narrow = IndexAttempt {
            forms: vec!["10-K".to_owned()],
            ..attempt("2026-11-07", "ok", Some("usable"), Some(200))
        };
        let attempts = [
            attempt("2026-11-01", "ok", Some("usable"), Some(200)),
            attempt("2026-11-01", "failed", Some("transient_failure"), None),
            attempt("2026-11-02", "not_sent", None, None),
            attempt("2026-11-03", "interrupted", None, None),
            attempt("2026-11-04", "interrupted", None, Some(200)),
            cut("2026-11-05", BODY_LIMIT - 1),
            cut("2026-11-06", BODY_LIMIT),
            narrow,
        ];
        let states: Vec<&str> = day_states(&attempts, &full, BODY_LIMIT)
            .into_values()
            .map(DayState::name)
            .collect();
        assert_eq!(
            states,
            [
                "asked",
                "unasked",
                "unasked",
                "failed",
                "failed",
                "truncated",
                "narrower"
            ]
        );
    }

    /// The run's own date is never asked, and a day cut at the limit in force is not asked again
    /// even among the trailing three. Mutations 2026-11-27, each red here: the run's date asked;
    /// a cut trailing day asked again.
    #[test]
    fn the_runs_own_date_and_a_cut_trailing_day_are_not_asked() {
        let listed: BTreeSet<NaiveDate> = [
            "2026-11-05",
            "2026-11-06",
            "2026-11-09",
            "2026-11-10",
            "2026-11-11",
            "2026-11-12",
        ]
        .map(day)
        .into();
        let states = BTreeMap::from([
            (day("2026-11-11"), DayState::Truncated),
            (day("2026-11-10"), DayState::Asked),
            (day("2026-11-06"), DayState::Asked),
        ]);
        let asked = days_to_ask(
            &listed,
            &states,
            &BTreeSet::new(),
            day("2026-11-01"),
            day("2026-11-12"),
            day("2026-11-12"),
        );
        assert_eq!(
            (asked.trailing, asked.forward, asked.older),
            (
                ["2026-11-10", "2026-11-09"].map(day).to_vec(),
                Vec::new(),
                vec![day("2026-11-05")]
            )
        );
    }

    const PAGES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../filing-contract/tests/fixtures/"
    );

    /// The committed page `name`, read by `filing_contract::manifest`.
    fn page(name: &str) -> Option<Manifest> {
        let body = std::fs::read(format!("{PAGES}{name}")).ok()?;
        filing_contract::manifest(&body).ok()
    }

    /// One exhibit list, keyed by `family`, under the committed text extensions.
    fn listing(family: &str, types: &[&str], extensions: &[&str]) -> Exhibits {
        let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        Exhibits {
            by_family: [(family.to_owned(), owned(types))].into_iter().collect(),
            text_extensions: owned(extensions),
        }
    }

    /// The (type, file) of each entry `listed` selects on `name`, `None` when nothing is read.
    fn selected(name: &str, listed: &Exhibits) -> Option<Vec<(String, String)>> {
        let found = selected_exhibits(&page(name)?, listed)?;
        Some(
            found
                .into_iter()
                .map(|entry| (entry.kind, entry.file))
                .collect(),
        )
    }

    fn pairs(found: &[(&str, &str)]) -> Option<Vec<(String, String)>> {
        Some(
            found
                .iter()
                .map(|(kind, file)| ((*kind).to_owned(), (*file).to_owned()))
                .collect(),
        )
    }

    const TEXT: [&str; 3] = ["htm", "html", "txt"];

    /// An entry `T` selects `T` and `T.<suffix>`, never a type that only begins with `T`
    /// (owner decision 2026-11-30): bitmine's `EX-21`, brightview's `EX-21.1`; on brightview
    /// `EX-3` takes `EX-3.1` and not `EX-31.1`, `EX-31.2`, `EX-32.1`, `EX-32.2`, and `EX-2` takes
    /// nothing. Mutations 2026-11-30, each red here: an equal type only; a plain prefix.
    #[test]
    fn an_exhibit_entry_selects_its_type_family_on_the_committed_pages() {
        let found = [
            selected("10-k_bitmine.html", &listing("10-K", &["EX-21"], &TEXT)),
            selected("10-k_brightview.html", &listing("10-K", &["EX-21"], &TEXT)),
            selected("10-k_brightview.html", &listing("10-K", &["EX-3"], &TEXT)),
            selected("10-k_brightview.html", &listing("10-K", &["EX-2"], &TEXT)),
        ];
        assert_eq!(
            found,
            [
                pairs(&[("EX-21", "bmnr-ex21listofsubsidiaries.htm")]),
                pairs(&[("EX-21.1", "bv-ex21_1.htm")]),
                pairs(&[("EX-3.1", "bv-ex3_1.htm")]),
                pairs(&[]),
            ]
        );
    }

    /// The list is the form family's: fastly's `10-K/A` reads the `10-K` list, and another
    /// family's list selects nothing on it; a family with no list is `None`, never an empty list.
    /// Mutations 2026-11-30, each red here: `/A` not folded; the lists of every family applied.
    #[test]
    fn an_exhibit_list_applies_to_its_form_family() {
        let mut other = listing("10-KT", &["EX-31"], &TEXT);
        other.by_family.insert("10-K".to_owned(), Vec::new());
        let found = [
            selected("10-ka_fastly.html", &listing("10-K", &["EX-31"], &TEXT)),
            selected("10-ka_fastly.html", &other),
            selected("10-ka_fastly.html", &listing("10-KT", &["EX-31"], &TEXT)),
        ];
        assert_eq!(
            found,
            [
                pairs(&[
                    ("EX-31.1", "fsly-123125x10kaex311.htm"),
                    ("EX-31.2", "fsly-123125x10kaex312.htm"),
                ]),
                pairs(&[]),
                None,
            ]
        );
    }

    /// Only a file whose extension is a text extension, ignoring case, is selected: bitmine's
    /// `EX-101.*` entries are `.xsd` and `.xml`. Mutation 2026-11-30, the extension check dropped:
    /// red here.
    #[test]
    fn an_exhibit_that_is_not_a_text_file_is_not_selected() {
        let found = [
            selected("10-k_bitmine.html", &listing("10-K", &["EX-101"], &TEXT)),
            selected(
                "10-k_bitmine.html",
                &listing("10-K", &["EX-101.SCH"], &["XSD"]),
            ),
        ];
        assert_eq!(
            found,
            [pairs(&[]), pairs(&[("EX-101.SCH", "bmnr-20260831.xsd")])]
        );
    }

    /// Bitmine's page with `from` replaced by `to`, and the files `listed` selects on it.
    fn edited_bitmine(from: &str, to: &str, listed: &Exhibits) -> Option<Vec<String>> {
        let body = std::fs::read_to_string(format!("{PAGES}10-k_bitmine.html")).ok()?;
        let page = filing_contract::manifest(body.replace(from, to).as_bytes()).ok()?;
        let found = selected_exhibits(&page, listed)?;
        Some(found.into_iter().map(|entry| entry.file).collect())
    }

    /// A file name with two dots is read by its last extension: `bmnr-ex21.v2.htm` is a `.htm`
    /// (review of PR #117, 2026-11-30). Mutation 2026-11-30, the first dot taken: red here.
    #[test]
    fn an_exhibit_file_name_is_read_by_its_last_extension() {
        let renamed = "bmnr-ex21.v2.htm";
        let found = edited_bitmine(
            "bmnr-ex21listofsubsidiaries.htm",
            renamed,
            &listing("10-K", &["EX-21"], &TEXT),
        );
        assert_eq!(found, Some(vec![renamed.to_owned()]));
    }

    /// An exhibit type is compared ignoring ASCII case, so a page's `ex-21` is `EX-21` (owner
    /// decision 2026-11-30; §12.3). Mutation 2026-11-30, the type compared with its case: red here.
    #[test]
    fn an_exhibit_type_is_compared_ignoring_its_case() {
        let found = edited_bitmine(
            "&lt;TYPE&gt;EX-21\n",
            "&lt;TYPE&gt;ex-21\n",
            &listing("10-K", &["EX-21"], &TEXT),
        );
        assert_eq!(
            found,
            Some(vec!["bmnr-ex21listofsubsidiaries.htm".to_owned()])
        );
    }

    /// A lowercase type keeps the `T.<suffix>` rule: `EX-21` selects `ex-21.1` and not `ex-210`.
    /// Mutation 2026-11-30, the type compared with its case: red here.
    #[test]
    fn a_lowercase_type_is_selected_by_its_entry_and_its_suffix_rule() {
        let listed = listing("10-K", &["EX-21"], &TEXT);
        let found = [
            edited_bitmine("&lt;TYPE&gt;EX-21\n", "&lt;TYPE&gt;ex-21.1\n", &listed),
            edited_bitmine("&lt;TYPE&gt;EX-21\n", "&lt;TYPE&gt;ex-210\n", &listed),
        ];
        assert_eq!(
            found,
            [
                Some(vec!["bmnr-ex21listofsubsidiaries.htm".to_owned()]),
                Some(Vec::new()),
            ]
        );
    }

    /// The committed rules select the 40-F's 13 `EX-99.<n>` files, its Annual Information Form
    /// among them (EX-99.1), and nothing of the 20-F, whose `EX-13.1` and `EX-13.2` are
    /// certifications (the second 40-F probe, 2026-11-30).
    #[test]
    fn the_committed_list_selects_a_40fs_ex99_files_and_no_20f_certification() {
        let rules = crate::rules::read(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/rules/filingvault.rules.json"
        )));
        let found = rules.ok().map(|rules| {
            [
                selected("40-f_agnico.html", &rules.exhibits).map(|found| {
                    found
                        .iter()
                        .map(|(kind, _)| kind.clone())
                        .collect::<Vec<String>>()
                }),
                selected("20-f_quartz.html", &rules.exhibits).map(|found| {
                    found
                        .iter()
                        .map(|(kind, _)| kind.clone())
                        .collect::<Vec<String>>()
                }),
            ]
        });
        let agnico: Vec<String> = (1..=13).map(|n| format!("EX-99.{n}")).collect();
        assert_eq!(found, Some([Some(agnico), Some(Vec::new())]));
    }
}
