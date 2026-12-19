//! `filingvault filings show --at`: who filed what, as of an instant (architecture.md section
//! 12.5). Read-only and lease-free; it reads the store and nothing else. Two bounds, never mixed:
//! a row is shown when its observation and its valid time are both at or before `--at`, and only
//! when the attempt that wrote it is at or below `--through-seq`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, Utc};
use pit::datedness::{archive_observation, Datedness, Published};
use pit::{Cutoff, MeasuredLag, ObservationTime, ValidTime, Visibility};
use rusqlite::Connection;
use sec_edgar::{http_date, ACCEPTANCE_ZONE};
use serde_json::{json, Map, Value};
use vault_core::blobs::BlobStore;

use crate::collect::instant;
use crate::error::FilingsError;
use crate::ledger::{self, ANSWER_IS_NO};
use crate::rules::Rules;
use crate::sections;
use crate::store::{self, FilingRow, Kind, Known, ListingRow, SectionRow};
use crate::trust::Trust;
use filing_contract::section::Rules as SectionRules;

pub const FILINGS_SCHEMA: &str = "filingvault.filings/1";
/// The record fields `--fields` may name beside [`KEPT`], which every record keeps.
pub const FIELDS: [&str; 8] = [
    "listed",
    "name",
    "sic",
    "state_of_incorporation",
    "former_names",
    "latest",
    "description_from",
    "cut_trust",
];
/// A digest as `extract_version` spells it: 64 lowercase hex digits.
const DIGEST_DIGITS: usize = 64;
const CUT: &str = "cut";
pub const KEPT: [&str; 2] = ["cik", "state"];
/// SEC prints a CIK zero-padded to this many digits.
const CIK_DIGITS: usize = 10;
const AMENDMENT: &str = "/A";
const USABLE: &str = "usable";
/// A filing two or more of whose read documents are cut: none is its description (section 12.4).
pub const AMBIGUOUS_DOCUMENT: &str = "ambiguous_document";
/// Exit 8 on stdout: a record listed and not held or a window not fully asked, and none held.
pub const NOT_WHOLE: u8 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    AnnualReport,
    ListedNotHeld,
    NoneInWindow,
    WindowIncomplete,
}

impl State {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::AnnualReport => "annual_report",
            Self::ListedNotHeld => "listed_not_held",
            Self::NoneInWindow => "none_in_window",
            Self::WindowIncomplete => "window_incomplete",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Asked {
    pub at: DateTime<Utc>,
    pub store: PathBuf,
    /// The form list the window is complete under; `forms` must be inside it.
    pub rules: Rules,
    /// The (`edgar_filings`, `vendor_archive`) lag, which dates a listing no manifest dated.
    pub lag: MeasuredLag,
    pub lag_version: String,
    pub through_seq: Option<i64>,
    /// As typed; leading zeros are stripped.
    pub ciks: Vec<String>,
    /// Empty is the rules' list.
    pub forms: Vec<String>,
    pub limit: usize,
    pub fields: Option<Vec<String>>,
    /// The one version whose `sections` rows are read; `None` is the binary's own.
    pub extract_version: Option<String>,
    /// Each cut's text, rendered from its blob and checked against its digest.
    pub section_text: bool,
    pub accept_unmeasured_cut: bool,
    pub trust: Trust,
}

#[derive(Debug)]
pub struct Shown {
    pub report: Value,
    pub exit: u8,
}

fn refused(why: String, details: Value, refused: &str, instead: Option<&str>) -> FilingsError {
    FilingsError::Refused {
        why,
        details,
        refused: refused.to_owned(),
        instead: instead.map(str::to_owned),
    }
}

/// 1 to 10 digits, leading zeros stripped, as `listings.cik` holds a CIK.
fn cik_of(text: &str) -> Result<String, FilingsError> {
    let bare = text.trim_start_matches('0');
    let shaped = !text.is_empty()
        && text.len() <= CIK_DIGITS
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && !bare.is_empty();
    if shaped {
        Ok(bare.to_owned())
    } else {
        Err(refused(
            format!("--cik {text:?} is not 1 to {CIK_DIGITS} digits naming a filer"),
            json!({"cik": text}),
            text,
            None,
        ))
    }
}

fn unplaced(what: &str, why: impl ToString) -> FilingsError {
    FilingsError::Unparseable {
        what: what.to_owned(),
        why: why.to_string(),
    }
}

/// A filing's stored pair: `valid_at` with `observed_at`, or a day that cannot reach a cutoff
/// before its end in New York (section 12.3).
fn filing_dated(row: &FilingRow) -> Result<Datedness, FilingsError> {
    let what = format!("the stored time of {}", row.accession);
    let observed = ObservationTime::new(instant(&row.observed_at)?);
    match (&row.valid_at, &row.valid_day, row.valid_tz.as_deref()) {
        (Some(at), None, None) => Visibility::from_live(ValidTime::new(instant(at)?), observed)
            .map(Datedness::Dated)
            .map_err(|why| unplaced(&what, why)),
        (None, Some(day), Some(ACCEPTANCE_ZONE)) => Ok(Datedness::DayDated {
            day: store::day_of(day)?,
            tz: ACCEPTANCE_ZONE,
            observed,
        }),
        _ => Err(unplaced(&what, "neither one instant nor a New York day")),
    }
}

/// A listing no visible manifest dated: from the end of its index day plus the lag, and for a
/// row listed after its day's first usable read, not before that read's `received_at`.
fn listing_dated(
    index_day: NaiveDate,
    filed_day: NaiveDate,
    listed_later: Option<DateTime<Utc>>,
    lag: &MeasuredLag,
) -> Result<Datedness, FilingsError> {
    let what = format!(
        "the observation of the listing of {}",
        store::day_text(index_day)
    );
    let filed = Published::On {
        day: filed_day,
        tz: ACCEPTANCE_ZONE,
    };
    let observed = archive_observation(filed, Some(filed_day), index_day, ACCEPTANCE_ZONE, lag)
        .map_err(|why| unplaced(&what, why))?
        .ok_or_else(|| unplaced(&what, "no instant bounds it"))?;
    let observed = listed_later.map_or(observed, |read| {
        ObservationTime::new(observed.inner().max(read))
    });
    Ok(Datedness::DayDated {
        day: filed_day,
        tz: ACCEPTANCE_ZONE,
        observed,
    })
}

fn validated(asked: &Asked) -> Result<(Vec<String>, Vec<String>), FilingsError> {
    let allowed = &asked.rules.forms;
    if let Some(form) = asked.forms.iter().find(|form| !allowed.contains(form)) {
        return Err(refused(
            format!("--form {form} is not in the rules' form list, so no day was asked for it"),
            json!({"form": form, "forms": allowed}),
            form,
            allowed.first().map(String::as_str),
        ));
    }
    if let Some(fields) = &asked.fields {
        let known = |named: &str| FIELDS.contains(&named) || KEPT.contains(&named);
        if let Some(field) = fields.iter().find(|field| !known(field)) {
            let kept: Vec<&str> = fields
                .iter()
                .map(String::as_str)
                .filter(|named| known(named))
                .collect();
            let instead = kept.join(",");
            return Err(refused(
                format!("--fields names {field:?}, not a record field"),
                json!({"field": field, "known": FIELDS, "kept": KEPT}),
                &fields.join(","),
                (!kept.is_empty()).then_some(instead.as_str()),
            ));
        }
    }
    let mut ciks = asked
        .ciks
        .iter()
        .map(|cik| cik_of(cik))
        .collect::<Result<Vec<String>, _>>()?;
    ciks.sort_by(|left, right| (left.len(), left).cmp(&(right.len(), right)));
    ciks.dedup();
    let forms = if asked.forms.is_empty() {
        allowed.clone()
    } else {
        asked.forms.clone()
    };
    Ok((ciks, forms))
}

pub fn show(asked: &Asked, now: DateTime<Utc>) -> Result<Shown, FilingsError> {
    if asked.at > now {
        return Err(FilingsError::Usage(format!(
            "--at {} is after now, {}",
            store::stamp(asked.at),
            store::stamp(now)
        )));
    }
    let (ciks, forms) = validated(asked)?;
    let (own_version, section_rules) = sections::version_and_rules()?;
    let version = match &asked.extract_version {
        Some(named) => {
            let digest = named.len() == DIGEST_DIGITS
                && named
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
            if !digest {
                return Err(refused(
                    format!(
                        "--extract-version {named:?} is not {DIGEST_DIGITS} lowercase hex digits"
                    ),
                    json!({"extract_version": named}),
                    named,
                    None,
                ));
            }
            named.clone()
        }
        None => own_version.clone(),
    };
    if asked.section_text && !asked.accept_unmeasured_cut {
        return Err(FilingsError::UnmeasuredCut {
            extract_version: version,
        });
    }
    let db = store::open_read(&asked.store)?;
    let blobs = BlobStore::new(asked.store.join(store::BLOBS), store::WRITE_POLICY);
    let high_water = store::seq_high_water(&db)?;
    let through = match asked.through_seq {
        Some(seq) if !(1..=high_water).contains(&seq) => {
            let text = seq.to_string();
            return Err(refused(
                format!("--through-seq {seq} is not from 1 to the high water {high_water}"),
                json!({"through_seq": seq, "seq_high_water": high_water}),
                &text,
                None,
            ));
        }
        Some(seq) => seq,
        None => high_water,
    };
    let lag = &asked.lag;
    let written = store::run_lags_through(&db, through)?;
    let read = (Some(lag.probe_id.clone()), Some(lag.seconds));
    if written.iter().any(|written| *written != read) {
        let pair =
            |(probe_id, seconds): &store::RunLag| json!({"probe_id": probe_id, "seconds": seconds});
        return Err(FilingsError::LagMismatch {
            through,
            read: pair(&read),
            written: written.iter().map(pair).collect(),
        });
    }
    let cutoff = Cutoff::new(asked.at);
    let mut filings: BTreeMap<String, (FilingRow, Datedness)> = BTreeMap::new();
    for row in store::filings_through(&db, through)? {
        let dated = filing_dated(&row)?;
        if dated.visible_at(cutoff) {
            filings.insert(row.accession.clone(), (row, dated));
        }
    }
    let window = ledger::window(
        &db,
        &blobs,
        Known::ThroughSeq(through),
        &asked.rules.forms,
        |day| matches!(listing_dated(day, day, None, lag), Ok(dated) if dated.visible_at(cutoff)),
        |accession, later| {
            filings.contains_key(accession) || later.is_none_or(|read| read <= asked.at)
        },
    )?;
    let first_usable =
        ledger::first_usable(&store::index_attempts(&db, Known::ThroughSeq(through))?);
    let mut listed: BTreeMap<String, Vec<ListingRow>> = BTreeMap::new();
    for row in store::listings_through(&db, through)? {
        if !forms.contains(&row.form) {
            continue;
        }
        let later = match first_usable.get(&row.index_day) {
            Some(first) if row.first_seq > *first => row.received.as_deref().map(instant),
            _ => None,
        }
        .transpose()?;
        let visible = filings.contains_key(&row.accession)
            || listing_dated(row.index_day, row.filed_day, later, lag)?.visible_at(cutoff);
        if visible {
            listed.entry(row.cik.clone()).or_default().push(row);
        }
    }
    let ciks = if ciks.is_empty() {
        let mut all: Vec<String> = listed.keys().cloned().collect();
        all.sort_by(|left, right| (left.len(), left).cmp(&(right.len(), right)));
        all
    } else {
        ciks
    };
    let reading = Reading {
        db: &db,
        blobs: &blobs,
        through,
        at: asked.at,
        filings: &filings,
        window: window.is_some(),
        version: &version,
        reads: (version == own_version).then_some(&section_rules),
        section_text: asked.section_text,
        trust: &asked.trust,
    };
    let mut states = Vec::with_capacity(ciks.len());
    let mut records = Vec::with_capacity(ciks.len().min(asked.limit));
    for cik in &ciks {
        let rows = listed.get(cik).map_or(&[][..], Vec::as_slice);
        let (state, record) = reading.record(cik, rows)?;
        states.push(state);
        if records.len() < asked.limit {
            records.push(cut(record, asked.fields.as_deref()));
        }
    }
    let exit = if states.contains(&State::AnnualReport) {
        0
    } else if states.iter().all(|state| *state == State::NoneInWindow)
        && (window.is_some() || !states.is_empty())
    {
        ANSWER_IS_NO
    } else {
        NOT_WHOLE
    };
    let report = json!({
        "schema": FILINGS_SCHEMA,
        "at": store::stamp(asked.at),
        "through_seq": through,
        "seq_high_water": high_water,
        "lag_policy": {
            "sha256": asked.lag_version,
            "probe_id": lag.probe_id,
            "seconds": lag.seconds,
        },
        "forms": forms,
        "rules_version": asked.rules.version,
        "extract_version": version,
        "window": {
            "complete_from": window.as_ref().map(|window| store::day_text(window.from)),
            "complete_through": window.as_ref().map(|window| store::day_text(window.through)),
            "known_at": window.and_then(|window| window.known_at),
        },
        "filers": {"count": ciks.len(), "limit": asked.limit, "records": records},
        "exit": exit,
    });
    Ok(Shown { report, exit })
}

/// A record with `cik`, `state` and the fields named, or every field when none is.
fn cut(record: Value, fields: Option<&[String]>) -> Value {
    let (Some(fields), Value::Object(all)) = (fields, &record) else {
        return record;
    };
    let kept: Map<String, Value> = all
        .iter()
        .filter(|(name, _)| KEPT.contains(&name.as_str()) || fields.contains(*name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    Value::Object(kept)
}

/// What every record is read under.
struct Reading<'a> {
    db: &'a Connection,
    blobs: &'a BlobStore,
    through: i64,
    at: DateTime<Utc>,
    /// The filings visible at `--at` under the bound, by accession.
    filings: &'a BTreeMap<String, (FilingRow, Datedness)>,
    window: bool,
    version: &'a str,
    /// The binary's section rules when `version` is its own: which documents the version reads.
    /// For another version they are unknown, and only documents holding a row are read.
    reads: Option<&'a SectionRules>,
    section_text: bool,
    trust: &'a Trust,
}

/// A visible filing's order among a filer's: period, then publication, then accession.
fn filing_order(
    (row, dated): &(FilingRow, Datedness),
) -> (Option<String>, Option<DateTime<Utc>>, String) {
    (
        row.period.clone(),
        dated.published().lower_bound(),
        row.accession.clone(),
    )
}

impl Reading<'_> {
    /// The cut of a filing under the version read, from its held primary document and the held
    /// documents the version reads (section 12.4): `null` when no primary document is held under
    /// the bound; `not_extracted` when one of them has no row or is not closed under the bound;
    /// the one cut among them, or the primary's row when none is cut; `ambiguous_document` when
    /// two or more are cut.
    fn business(&self, filing: &FilingRow) -> Result<Value, FilingsError> {
        let documents = store::documents_through(self.db, &filing.accession, self.through)?;
        let held: Vec<(&str, &str, String)> = documents
            .iter()
            .filter_map(|document| {
                let closed = document.closed.as_ref()?;
                let blob = closed.raw_blob.clone()?;
                (closed.verdict.as_deref() == Some(USABLE)).then_some((
                    document.file.as_str(),
                    document.kind.as_str(),
                    blob,
                ))
            })
            .collect();
        let Some(primary) = held.iter().position(|(_, kind, _)| *kind == filing.form) else {
            return Ok(Value::Null);
        };
        let rule = self.reads.and_then(|rules| rules.rule_for(&filing.form));
        let unclosed = documents.iter().any(|document| {
            document.closed.is_none()
                && rule.is_some_and(|rule| rule.reads(&filing.form, &document.kind))
        });
        if unclosed {
            return Ok(json!({"verdict": "not_extracted"}));
        }
        let mut ordered = held;
        let first = ordered.remove(primary);
        ordered.insert(0, first);
        let mut read: Vec<(&str, String, SectionRow)> = Vec::new();
        for (index, (file, kind, blob)) in ordered.into_iter().enumerate() {
            if read.iter().any(|(_, seen, _)| *seen == blob) {
                continue;
            }
            let row = store::section_of(self.db, &blob, &filing.form, self.version)?;
            let named = rule.is_some_and(|rule| rule.reads(&filing.form, kind));
            match row {
                Some(row) => read.push((file, blob, row)),
                None if index == 0 || named => return Ok(json!({"verdict": "not_extracted"})),
                None => {}
            }
        }
        let cut: Vec<usize> = (0..read.len())
            .filter(|at| read[*at].2.verdict == CUT)
            .collect();
        let chosen = match cut.as_slice() {
            [] => 0,
            [only] => *only,
            _ => {
                return Ok(json!({
                    "verdict": "refused",
                    "refusal": AMBIGUOUS_DOCUMENT,
                    "method": null,
                    "start_byte": null,
                    "end_byte": null,
                    "words": null,
                    "text_sha256": null,
                    "file": null,
                }));
            }
        };
        let (file, blob, row) = read.swap_remove(chosen);
        let mut business = json!({
            "verdict": row.verdict,
            "refusal": row.refusal,
            "method": row.method,
            "start_byte": row.start_byte,
            "end_byte": row.end_byte,
            "words": row.words,
            "text_sha256": row.text_sha256,
            "file": file,
        });
        if self.section_text && row.verdict == CUT {
            business["text"] = json!(self.text(&blob, &row)?);
        }
        Ok(business)
    }

    /// The span rendered again from its blob; a text of another digest is refused, never printed.
    fn text(&self, blob: &str, row: &SectionRow) -> Result<String, FilingsError> {
        let what = format!("the section of {blob}");
        let (Some(start), Some(end), Some(recorded)) =
            (row.start_byte, row.end_byte, row.text_sha256.as_deref())
        else {
            return Err(unplaced(&what, "a cut with no span"));
        };
        let [start, end] = [start, end].map(|byte| usize::try_from(byte).unwrap_or_default());
        let bytes = store::read_blob(self.blobs, blob)?;
        let text = filing_contract::section::render(&bytes, start, end)
            .map_err(|why| unplaced(&what, format!("malformed at byte {}", why.at)))?;
        if canon::FileDigest::of(text.as_bytes()).hex() == recorded {
            Ok(text)
        } else {
            Err(unplaced(
                &what,
                "the rendered text is not the recorded digest",
            ))
        }
    }

    /// The newest visible non-amendment filing whose cut is `cut`, with its cut's trust.
    fn description(
        &self,
        own: &BTreeMap<&str, &(FilingRow, Datedness)>,
    ) -> Result<(Value, Value), FilingsError> {
        let mut ordered: Vec<&(FilingRow, Datedness)> = own
            .values()
            .copied()
            .filter(|(row, _)| !row.form.ends_with(AMENDMENT))
            .collect();
        ordered.sort_by_key(|filing| std::cmp::Reverse(filing_order(filing)));
        for (filing, _) in ordered {
            let business = self.business(filing)?;
            if business["verdict"] != CUT {
                continue;
            }
            let trust =
                self.trust
                    .cut_trust(self.version, &filing.form, business["method"].as_str());
            let mut from = json!({
                "accession": filing.accession,
                "form": filing.form,
                "period": filing.period,
                "observed_at": filing.observed_at,
                "business": business,
            });
            match &filing.valid_at {
                Some(at) => from["valid_at"] = json!(at),
                None => {
                    from["valid_day"] = json!(filing.valid_day);
                    from["valid_tz"] = json!(filing.valid_tz);
                }
            }
            return Ok((from, trust));
        }
        Ok((Value::Null, Value::Null))
    }

    /// One filer's record from its visible listing rows.
    fn record(&self, cik: &str, listed: &[ListingRow]) -> Result<(State, Value), FilingsError> {
        let own: BTreeMap<&str, &(FilingRow, Datedness)> = listed
            .iter()
            .filter_map(|row| {
                self.filings
                    .get(&row.accession)
                    .map(|filing| (row.accession.as_str(), filing))
            })
            .collect();
        let latest = own
            .values()
            .max_by(|left, right| filing_order(left).cmp(&filing_order(right)));
        let newest = listed.iter().max_by(|left, right| {
            (left.index_day, &left.accession).cmp(&(right.index_day, &right.accession))
        });
        let (state, held) = match newest {
            Some(row) => match self.filings.get(&row.accession) {
                Some((filing, _)) => {
                    let documents =
                        store::documents_through(self.db, &filing.accession, self.through)?;
                    let held = documents
                        .iter()
                        .find(|document| document.kind == filing.form);
                    let usable = held
                        .and_then(|document| document.closed.as_ref())
                        .is_some_and(|closed| closed.verdict.as_deref() == Some(USABLE));
                    let target =
                        held.map(|document| format!("{}/{}", filing.accession, document.file));
                    let state = if usable {
                        State::AnnualReport
                    } else {
                        State::ListedNotHeld
                    };
                    (state, target.map(|target| (Kind::Document, target)))
                }
                None => (
                    State::ListedNotHeld,
                    Some((Kind::Manifest, row.accession.clone())),
                ),
            },
            None if self.window => (State::NoneInWindow, None),
            None => (State::WindowIncomplete, None),
        };
        let listed_record = match (state, newest) {
            (State::ListedNotHeld, Some(row)) => {
                let last = match &held {
                    Some((kind, target)) => {
                        store::last_attempt_through(self.db, *kind, target, self.through)?
                    }
                    None => None,
                };
                json!({
                    "accession": row.accession,
                    "form": row.form,
                    "index_day": store::day_text(row.index_day),
                    "last_attempt": last,
                })
            }
            _ => Value::Null,
        };
        let mut record = json!({
            "cik": cik,
            "state": state.name(),
            "listed": listed_record,
            "name": Value::Null,
            "sic": Value::Null,
            "state_of_incorporation": Value::Null,
            "former_names": Value::Null,
            "latest": Value::Null,
            "description_from": Value::Null,
            "cut_trust": Value::Null,
        });
        if let Some((filing, dated)) = latest {
            if let Some(filer) = store::filer(self.db, &filing.accession, cik)? {
                let fetched = filing.fetched.as_deref().map(instant).transpose()?;
                let withheld = fetched.is_none_or(|fetched| fetched > self.at);
                let fetch = |value: Value| {
                    json!({
                        "value": if withheld { Value::Null } else { value },
                        "as_of": "fetch",
                        "observed_at": filing.fetched,
                        "withheld": withheld,
                    })
                };
                record["name"] = json!({"value": filer.name, "as_of": "filing"});
                record["sic"] = fetch(json!(filer.sic));
                record["state_of_incorporation"] = fetch(json!(filer.state_of_incorporation));
                record["former_names"] = fetch(filer.former_names);
            }
            record["latest"] = self.latest(filing, dated, &own)?;
            let (from, trust) = self.description(&own)?;
            record["description_from"] = from;
            record["cut_trust"] = trust;
        }
        Ok((state, record))
    }

    fn latest(
        &self,
        filing: &FilingRow,
        dated: &Datedness,
        own: &BTreeMap<&str, &(FilingRow, Datedness)>,
    ) -> Result<Value, FilingsError> {
        let valid_at = match dated.published() {
            Published::At(valid) => Some(valid.inner()),
            _ => None,
        };
        let mut documents = Vec::new();
        for document in store::documents_through(self.db, &filing.accession, self.through)? {
            let closed = document.closed.as_ref();
            let held = closed.filter(|closed| closed.verdict.as_deref() == Some(USABLE));
            let last_modified = match held {
                Some(closed) => store::stored_last_modified(closed.headers.as_deref())?,
                None => None,
            };
            let after = match (last_modified.as_deref().and_then(http_date), valid_at) {
                (Some(modified), Some(valid)) => Some((modified - valid).num_seconds()),
                _ => None,
            };
            let target = format!("{}/{}", filing.accession, document.file);
            documents.push(json!({
                "file": document.file,
                "type": document.kind,
                "sequence": document.sequence,
                "raw_blob": held.and_then(|closed| closed.raw_blob.clone()),
                "bytes": held.and_then(|closed| closed.bytes),
                "stored_bytes": held.and_then(|closed| closed.stored_bytes),
                "truncated": closed.and_then(|closed| closed.truncated),
                "verdict": closed.and_then(|closed| closed.verdict.clone()),
                "last_modified": last_modified,
                "modified_after_acceptance_seconds": after,
                "last_attempt": store::last_attempt_through(self.db, Kind::Document, &target, self.through)?,
            }));
        }
        let (amends, candidates) = match filing.form.strip_suffix(AMENDMENT) {
            Some(original) => {
                let found: Vec<&str> = own
                    .values()
                    .filter(|(row, _)| row.form == original && row.period == filing.period)
                    .map(|(row, _)| row.accession.as_str())
                    .collect();
                let one = match found.as_slice() {
                    [only] => Some((*only).to_owned()),
                    _ => None,
                };
                (one, Some(found.len()))
            }
            None => (None, None),
        };
        let mut latest = json!({
            "accession": filing.accession,
            "form": filing.form,
            "period": filing.period,
            "observed_at": filing.observed_at,
            "provenance": filing.provenance,
            "amends": amends,
            "amends_ambiguous": candidates.is_some_and(|count| count > 1),
            "amends_candidates": candidates,
            "documents": documents,
            "business": self.business(filing)?,
        });
        match (&filing.valid_at, &filing.valid_day) {
            (Some(at), _) => latest["valid_at"] = json!(at),
            (None, day) => {
                latest["valid_day"] = json!(day);
                latest["valid_tz"] = json!(filing.valid_tz);
            }
        }
        Ok(latest)
    }
}
