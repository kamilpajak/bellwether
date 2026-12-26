//! `sections extract` and `sections check` (architecture.md section 12.4). Extract writes one
//! `sections` row per held document its form's rule reads under the binary's `extract_version`.
//! Check reads the primary cuts of the working pool under a numbered rule through
//! [`crate::render`] and counts the structural checks C1 to C7 per (form, method), as trust-file
//! rows; it writes nothing and labels nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use filing_contract::section::{self, Methods, Outcome, Rule, Rules};
use news_provider::{Clock, RunId};
use serde_json::{json, Value};
use vault_core::blobs::BlobStore;

use crate::error::FilingsError;
use crate::ledger::ANSWER_IS_NO;
use crate::render::{self, heading_item, Line};
use crate::store::{self, FiledSection, SectionRow, Writer};
use crate::trust::Trust;

pub const SECTIONS_SCHEMA: &str = "filingvault.sections/1";
const RUN_PREFIX: &str = "extract";
const RUN_ID_FORMAT: &str = "%Y%m%dT%H%M%S%.6fZ";
const AMENDMENT: &str = "/A";
/// A run the deadline stopped with documents left; `left` counts them.
pub const STOPPED: u8 = 8;
const DEADLINE: &str = "deadline";
/// The working pool (owner decision 2026-12-01, step 15's plan D10): a filer whose CIK's
/// sha256, read as one big-endian number, is 0 or 1 modulo 10. `probes/section_cut/` registers it.
pub const POOL_MODULUS: u32 = 10;
pub const POOL_RESIDUES: [u32; 2] = [0, 1];
pub const POOL: &str = "sha256(cik) mod 10 in {0, 1}";
/// C2: no other item heading in the section's first this many words.
pub const C2_WORDS: usize = 200;
/// C1: a run of short lines naming at least this many distinct items is a contents list.
pub const CLUSTER_ITEMS: usize = 8;
/// C5: the two methods agree when both ends lie within this many bytes.
pub const C5_BYTES: usize = 200;
/// C7: the filer's next cut holds from 1/2 to 2 times this one's words, ends included.
pub const C7_FACTOR: usize = 2;
const QUANTILES_PERCENT: [usize; 5] = [0, 10, 50, 90, 100];
const PERMILLE: usize = 1_000;

fn unread(what: &str, why: impl ToString) -> FilingsError {
    FilingsError::Unparseable {
        what: what.to_owned(),
        why: why.to_string(),
    }
}

/// The binary's `extract_version` and the committed rules.
pub fn version_and_rules() -> Result<(String, Rules), FilingsError> {
    let version = section::extract_version()
        .map_err(|why| unread("the extract version", why))?
        .hex()
        .to_owned();
    let rules = Rules::committed().map_err(|why| unread("the section rules", why))?;
    Ok((version, rules))
}

#[derive(Debug, Clone)]
pub struct Extract {
    pub store: PathBuf,
    pub limit: Option<usize>,
    /// No document is cut at or after it; `None` is no deadline.
    pub deadline: Option<DateTime<Utc>>,
    pub dry_run: bool,
}

fn row_of(outcome: &Outcome) -> Result<SectionRow, FilingsError> {
    let count = |value: usize| i64::try_from(value).map_err(|why| unread("a section's size", why));
    Ok(match outcome {
        Outcome::Cut(cut) => SectionRow {
            verdict: "cut".to_owned(),
            refusal: None,
            method: Some(cut.span.method.name().to_owned()),
            start_byte: Some(count(cut.span.start)?),
            end_byte: Some(count(cut.span.end)?),
            text_sha256: Some(cut.text_sha256.clone()),
            text_bytes: Some(count(cut.text_bytes)?),
            words: Some(count(cut.words)?),
            document_words: Some(count(cut.document_words)?),
        },
        Outcome::Refused { refusal, method } => SectionRow {
            verdict: "refused".to_owned(),
            refusal: Some(refusal.name().to_owned()),
            method: method.map(|method| method.name().to_owned()),
            start_byte: None,
            end_byte: None,
            text_sha256: None,
            text_bytes: None,
            words: None,
            document_words: None,
        },
    })
}

/// A writer under the lease; the dry run opens the store read-only and creates nothing. Exit
/// [`STOPPED`] when the deadline left a document uncut, else 0.
pub fn extract(ask: &Extract, clock: &dyn Clock) -> Result<(Value, u8), FilingsError> {
    let (version, rules) = version_and_rules()?;
    let started = clock.now();
    let report = |planned: usize, written: &BTreeMap<String, usize>, stopped: bool| {
        let count: usize = written.values().sum();
        json!({
            "schema": SECTIONS_SCHEMA,
            "extract_version": version,
            "dry_run": ask.dry_run,
            "deadline": ask.deadline.map(store::stamp),
            "stopped_by": stopped.then_some(DEADLINE),
            "planned": planned,
            "written": count,
            "verdicts": written,
            "left": planned - count,
            "changed": count > 0,
        })
    };
    if ask.dry_run {
        let db = store::open_read(&ask.store)?;
        let planned = store::documents_to_cut(&db, &version, &rules)?.len();
        return Ok((report(planned, &BTreeMap::new(), false), 0));
    }
    let run = RunId::new(format!("{RUN_PREFIX}-{}", started.format(RUN_ID_FORMAT)));
    let writer = Writer::open(&ask.store, &run)?;
    let planned = store::documents_to_cut(writer.db(), &version, &rules)?;
    let mut written: BTreeMap<String, usize> = BTreeMap::new();
    let mut stopped = false;
    for cut in planned.iter().take(ask.limit.unwrap_or(usize::MAX)) {
        if ask.deadline.is_some_and(|deadline| clock.now() >= deadline) {
            stopped = true;
            break;
        }
        let bytes = store::read_blob(writer.blobs(), &cut.raw_blob)?;
        let outcome = section::section(&bytes, &cut.form, cut.truncated, &rules);
        let row = row_of(&outcome)?;
        store::insert_section(writer.db(), cut, &version, &row)?;
        let name = row.refusal.unwrap_or(row.verdict);
        *written.entry(name).or_default() += 1;
    }
    let exit = if stopped { STOPPED } else { 0 };
    Ok((report(planned.len(), &written, stopped), exit))
}

/// Whether a filer is in the working pool: its CIK's sha256 modulo 10 is 0 or 1.
#[must_use]
pub fn in_pool(cik: &str) -> bool {
    let digest = canon::FileDigest::of(cik.as_bytes());
    let bytes = (0..digest.hex().len())
        .step_by(2)
        .filter_map(|at| u32::from_str_radix(&digest.hex()[at..at + 2], 16).ok());
    let residue = bytes.fold(0, |residue, byte| (residue * 256 + byte) % POOL_MODULUS);
    POOL_RESIDUES.contains(&residue)
}

/// One check's counts for one key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Tally {
    pass: usize,
    fail: usize,
    not_applicable: usize,
}

impl Tally {
    fn add(&mut self, passed: Option<bool>) {
        match passed {
            Some(true) => self.pass += 1,
            Some(false) => self.fail += 1,
            None => self.not_applicable += 1,
        }
    }

    fn value(&self) -> Value {
        json!({"pass": self.pass, "fail": self.fail, "not_applicable": self.not_applicable})
    }
}

#[derive(Debug, Clone, Default)]
struct Counts {
    documents: usize,
    refused: BTreeMap<String, usize>,
    checks: [Tally; 5],
    words: Vec<usize>,
    share_permille: Vec<usize>,
    pairs: usize,
    flagged: usize,
}

/// C1 to C5 for one cut, each `Some(passed)` or `None` where it does not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checked {
    pub c1: bool,
    pub c2: bool,
    pub c3: bool,
    pub c4: bool,
    pub c5: Option<bool>,
}

/// The lines of a run that names [`CLUSTER_ITEMS`] distinct items or more: a run of short lines
/// that ends at a long line or before a line naming an item the run already named, so the real
/// heading after a contents list starts a run of its own.
fn clustered(lines: &[Line]) -> Vec<bool> {
    let mut inside = vec![false; lines.len()];
    let mut from = 0;
    let mut named: BTreeSet<String> = BTreeSet::new();
    for at in 0..=lines.len() {
        let item = lines.get(at).and_then(|line| heading_item(&line.text));
        let ends = lines
            .get(at)
            .is_none_or(|line| line.words() > render::HEADING_WORDS)
            || item.as_ref().is_some_and(|item| named.contains(item));
        if ends {
            if named.len() >= CLUSTER_ITEMS {
                inside[from..at].fill(true);
            }
            named.clear();
            from = at;
        }
        named.extend(item);
    }
    inside
}

fn near(left: usize, right: usize) -> bool {
    left.abs_diff(right) <= C5_BYTES
}

/// The structural checks of one cut over the document's own rendering (section 12.4, option C).
#[must_use]
pub fn check(bytes: &[u8], start: usize, end: usize, rule: &Rule, both: &Methods) -> Checked {
    let lines = render::lines(bytes);
    let first = lines.iter().position(|line| line.start >= start);
    let after = lines.iter().position(|line| line.start >= end);
    let inside = first
        .map(|first| first + 1..after.unwrap_or(lines.len()).max(first + 1))
        .unwrap_or_default();
    let other = |line: &Line| heading_item(&line.text).is_some_and(|item| item != rule.item);
    let cluster = clustered(&lines);
    let c1 = first.is_some_and(|first| {
        heading_item(&lines[first].text).as_deref() == Some(rule.item.as_str()) && !cluster[first]
    });
    let mut words = 0;
    let c2 = !lines[inside.clone()]
        .iter()
        .take_while(|line| {
            let before = words;
            words += line.words();
            before < C2_WORDS
        })
        .any(other);
    let c3 = after
        .and_then(|after| heading_item(&lines[after].text))
        .is_some_and(|item| rule.next.contains(&item));
    let c4 = !lines[inside].iter().any(other);
    let c5 = match (both.contents_anchor, both.heading) {
        (Some(anchor), Some(heading)) => {
            Some(near(anchor.start, heading.start) && near(anchor.end, heading.end))
        }
        _ => None,
    };
    Checked { c1, c2, c3, c4, c5 }
}

/// The value at each of [`QUANTILES_PERCENT`], by nearest rank; empty when no value is held.
fn quantiles(mut values: Vec<usize>) -> Value {
    values.sort_unstable();
    if values.is_empty() {
        return json!([]);
    }
    let rank = |percent: usize| (percent * values.len()).div_ceil(100).max(1) - 1;
    json!(QUANTILES_PERCENT.map(|percent| values[rank(percent)]))
}

#[derive(Debug, Clone)]
pub struct Check {
    pub store: PathBuf,
    /// The committed trust file the rows are merged into.
    pub trust: Trust,
    /// The sha256 of `probes/section_cut/PREREGISTRATION.md`, the rules the counts are read under.
    pub preregistration: String,
}

/// Every cut row of the pool under the binary's version, counted per (form, method). A form whose
/// rule has no item numbers is not counted: C1 to C4 read item headings. Exit 1, the answer is
/// no, when the pool holds no row under it: the file is then printed unchanged.
pub fn check_pool(ask: &Check, clock: &dyn Clock) -> Result<(Value, u8), FilingsError> {
    let (version, rules) = version_and_rules()?;
    let db = store::open_read(&ask.store)?;
    let blobs = BlobStore::new(ask.store.join(store::BLOBS), store::WRITE_POLICY);
    let numbered = |form: &str| rules.rule_for(form).is_some_and(Rule::is_numbered);
    let rows: Vec<FiledSection> = store::sections_of_version(&db, &version)?
        .into_iter()
        .filter(|row| in_pool(&row.cik) && numbered(&row.form))
        .collect();
    let mut counts: BTreeMap<(String, Option<String>), Counts> = BTreeMap::new();
    let mut previous: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    for filed in &rows {
        if !seen.insert((filed.raw_blob.as_str(), filed.form.as_str())) {
            continue;
        }
        let key = (filed.form.clone(), filed.row.method.clone());
        let entry = counts.entry(key).or_default();
        entry.documents += 1;
        if let Some(refusal) = &filed.row.refusal {
            *entry.refused.entry(refusal.clone()).or_default() += 1;
            continue;
        }
        let (Some(start), Some(end), Some(words), Some(document)) = (
            filed.row.start_byte,
            filed.row.end_byte,
            filed.row.words,
            filed.row.document_words,
        ) else {
            return Err(unread("a cut row", "a cut with no span"));
        };
        let [Ok(start), Ok(end), Ok(words), Ok(document)] =
            [start, end, words, document].map(usize::try_from)
        else {
            return Err(unread("a cut row", "a negative span or count"));
        };
        let rule = rules
            .rule_for(&filed.form)
            .ok_or_else(|| unread("a cut row", format!("no rule for {}", filed.form)))?;
        let bytes = store::read_blob(&blobs, &filed.raw_blob)?;
        let both = section::methods(&bytes, &filed.form, &rules).map_err(|refusal| {
            unread(
                "a cut row",
                format!("its document is refused now: {}", refusal.name()),
            )
        })?;
        let checked = check(&bytes, start, end, rule, &both);
        for (tally, passed) in entry.checks.iter_mut().zip([
            Some(checked.c1),
            Some(checked.c2),
            Some(checked.c3),
            Some(checked.c4),
            checked.c5,
        ]) {
            tally.add(passed);
        }
        entry.words.push(words);
        entry
            .share_permille
            .push((words * PERMILLE).checked_div(document).unwrap_or_default());
        if !filed.form.ends_with(AMENDMENT) {
            if let Some(before) = previous.insert(filed.cik.clone(), words) {
                entry.pairs += 1;
                let inside = words * C7_FACTOR >= before && words <= before * C7_FACTOR;
                entry.flagged += usize::from(!inside);
            }
        }
    }
    let run_date = clock.now().date_naive().to_string();
    let written: Vec<Value> = counts
        .into_iter()
        .map(|((form, method), counts)| {
            let [c1, c2, c3, c4, c5] = counts.checks.each_ref().map(Tally::value);
            json!({
                "extract_version": version,
                "form": form,
                "method": method,
                "structural": {
                    "run_date": run_date,
                    "pool": POOL,
                    "preregistration_sha256": ask.preregistration,
                    "documents": counts.documents,
                    "refused": counts.refused,
                    "c1": c1, "c2": c2, "c3": c3, "c4": c4, "c5": c5,
                    "c6": {
                        "quantiles_percent": QUANTILES_PERCENT,
                        "words": quantiles(counts.words),
                        "share_permille": quantiles(counts.share_permille),
                    },
                    "c7": {"pairs": counts.pairs, "flagged": counts.flagged},
                },
            })
        })
        .collect();
    if written.is_empty() {
        return Ok((ask.trust.file(), ANSWER_IS_NO));
    }
    Ok((ask.trust.with_rows(&version, written), 0))
}
