//! Step 15b's two ends in the filings context (architecture.md section 12.4, "Step 15b's trial"):
//! `sections label-states` renders each sampled document as numbered lines with a map from each
//! line to its first raw byte, and `sections score-labels` maps two labellers' answers back to
//! bytes and applies the registered rules R1 to R4. Filing text goes to the states directory
//! only; the score prints none.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use canon::FileDigest;
use serde_json::{json, Value};
use vault_core::blobs::BlobStore;

use crate::error::FilingsError;
use crate::render;
use crate::sections::{clustered, version_and_rules};
use crate::store::{self, FiledSection};

pub const STATES_SCHEMA: &str = "filingvault.label_states/1";
pub const MAP_SCHEMA: &str = "filingvault.label_map/1";
pub const TRIAL_SCHEMA: &str = "filingvault.label_trial/1";
/// What `modelgate label export` prints.
pub const EXPORT_SCHEMA: &str = "modelgate.label_export/1";
pub const INDEX_FILE: &str = "sample.json";
/// The sha256 of the frozen sample's sorted accessions, one per line, each ending `\n`
/// (section 12.4, row `the sample`, registered 2026-12-03).
pub const FROZEN_SAMPLE_SHA256: &str =
    "a64a55ae7ec601c75837e7c37cddb86c70dfc1ec28084cd34634745e45a1566b";
/// The forms the sample frame holds, exactly.
pub const TRIAL_FORMS: [&str; 2] = ["10-K", "20-F"];
const LINE_DIGITS: usize = 6;
const MAX_LINES: usize = 999_999;
/// Two ends agree when within this many raw bytes (section 12.4, metric `consensus`).
pub const AGREE_BYTES: u64 = 200;
/// R2: usable answers per model, at least.
pub const R2_USABLE: usize = 28;
/// R3: consensus documents, at least, in all and per form.
pub const R3_CONSENSUS: usize = 24;
pub const R3_TEN_K: usize = 15;
pub const R3_TWENTY_F: usize = 7;
/// R4: consensus starts inside a contents cluster, at most.
pub const R4_CONTENTS: usize = 1;
pub const EXTRAPOLATED_DOCUMENTS: i64 = 200;
/// A run that ended with one of these met a registered stop condition (R1); `window_closed`
/// and `store_failed` are pauses (section 12.4, amended 2026-12-03 before any paid request).
const STOPS: [&str; 3] = ["cost_cap_reached", "cost_estimate_broken", "vendor_failing"];
/// The outcomes of a request a model answered, usable or not (R1).
const ANSWERED: [&str; 3] = ["ok", "empty", "unparseable"];
const FAILED: &str = "failed";
/// Section 12.4's sample frame: the `extract_version` the sample was drawn under.
pub const REGISTERED_EXTRACT_VERSION: &str =
    "bb23901178d649dc53cba049f68735a451ccd275680a088c4ebd43e7b11f812c";
/// Section 12.4, row `prompt`.
pub const REGISTERED_LABEL_VERSION: &str =
    "34caf21c5db85bdf4b7a4f3bfff8e89a2707461cc11ff6018b297287ecef070d";
/// Section 12.4's model table, in send order.
pub const REGISTERED_MODELS: [&str; 2] = [
    "openai/gpt-4.1-mini-2025-04-14",
    "deepseek/deepseek-v4.1-flash-20260910",
];

/// What a trial is held to: the command line passes [`Registration::section_12_4`], a test its
/// own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub sample_sha256: String,
    pub extract_version: String,
    pub label_version: String,
    pub models: [String; 2],
}

impl Registration {
    #[must_use]
    pub fn section_12_4() -> Self {
        Self {
            sample_sha256: FROZEN_SAMPLE_SHA256.to_owned(),
            extract_version: REGISTERED_EXTRACT_VERSION.to_owned(),
            label_version: REGISTERED_LABEL_VERSION.to_owned(),
            models: REGISTERED_MODELS.map(str::to_owned),
        }
    }
}

fn unread(what: &str, why: impl ToString) -> FilingsError {
    FilingsError::Unparseable {
        what: what.to_owned(),
        why: why.to_string(),
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>, FilingsError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            Err(FilingsError::Absent(path.to_path_buf()))
        }
        Err(why) => Err(FilingsError::Io(why)),
    }
}

fn line_id(index: usize) -> String {
    format!("L{:0width$}", index + 1, width = LINE_DIGITS)
}

/// The position a line id names, `L000001` being 0.
fn line_index(id: &str) -> Option<usize> {
    let digits = id.strip_prefix('L')?;
    let shaped = digits.len() == LINE_DIGITS && digits.bytes().all(|byte| byte.is_ascii_digit());
    digits
        .parse::<usize>()
        .ok()
        .filter(|_| shaped)?
        .checked_sub(1)
}

/// The sample file's accessions in file order, and the sha256 of their sorted list.
pub fn sample(bytes: &[u8]) -> Result<(Vec<String>, String), FilingsError> {
    let text = std::str::from_utf8(bytes).map_err(|why| unread("the sample", why))?;
    if !text.ends_with('\n') {
        return Err(unread(
            "the sample",
            "the last line does not end in a newline",
        ));
    }
    let accessions: Vec<String> = text.lines().map(str::to_owned).collect();
    if accessions
        .iter()
        .any(|line| line.trim().is_empty() || line.trim() != line)
    {
        return Err(unread("the sample", "an empty line or a line with spaces"));
    }
    let sorted: BTreeSet<&str> = accessions.iter().map(String::as_str).collect();
    if sorted.len() != accessions.len() {
        return Err(unread("the sample", "an accession listed twice"));
    }
    let listed: String = sorted
        .iter()
        .map(|accession| format!("{accession}\n"))
        .collect();
    Ok((
        accessions,
        FileDigest::of(listed.as_bytes()).hex().to_owned(),
    ))
}

#[derive(Debug, Clone)]
pub struct States {
    pub store: PathBuf,
    pub sample: PathBuf,
    pub out: PathBuf,
    pub registration: Registration,
}

/// One document's state and map, in memory until every document is read.
struct Rendered {
    accession: String,
    form: String,
    state: String,
    map: Value,
    lines: usize,
}

/// The first line whose first byte is at or after `byte`: the line a cut's end names. `None`
/// past the last line.
fn line_at_or_after(starts: &[usize], byte: usize) -> Option<usize> {
    starts.iter().position(|start| *start >= byte)
}

fn rendered(filed: &FiledSection, bytes: &[u8], version: &str) -> Result<Rendered, FilingsError> {
    let lines = render::lines(bytes);
    if lines.len() > MAX_LINES {
        return Err(unread(
            &filed.accession,
            "more lines than a six-digit id holds",
        ));
    }
    let cluster = clustered(&lines);
    let mut state = format!("Form: {}\n", filed.form);
    for (index, line) in lines.iter().enumerate() {
        state.push_str(&line_id(index));
        state.push('\t');
        state.push_str(&line.text);
        state.push('\n');
    }
    let starts: Vec<usize> = lines.iter().map(|line| line.start).collect();
    let byte = |value: Option<i64>| value.and_then(|value| usize::try_from(value).ok());
    let start_line = byte(filed.row.start_byte)
        .and_then(|start| line_at_or_after(&starts, start))
        .map(line_id);
    let end_line = byte(filed.row.end_byte)
        .and_then(|end| line_at_or_after(&starts, end))
        .map(line_id);
    let contents: Vec<String> = cluster
        .iter()
        .enumerate()
        .filter(|(_, inside)| **inside)
        .map(|(index, _)| line_id(index))
        .collect();
    let map = json!({
        "schema": MAP_SCHEMA,
        "accession": filed.accession,
        "form": filed.form,
        "extract_version": version,
        "document_bytes": bytes.len(),
        "line_starts": starts,
        "contents_lines": contents,
        "cut": {
            "verdict": filed.row.verdict, "refusal": filed.row.refusal,
            "method": filed.row.method,
            "start_byte": filed.row.start_byte, "end_byte": filed.row.end_byte,
            "start_line": start_line, "end_line": end_line,
        },
    });
    Ok(Rendered {
        accession: filed.accession.clone(),
        form: filed.form.clone(),
        lines: lines.len(),
        state,
        map,
    })
}

/// `sections label-states`: refused unless the sample is the frozen one; then per document its
/// state and its map, and `sample.json` in the sample's order. `--out` must not exist.
pub fn label_states(ask: &States) -> Result<Value, FilingsError> {
    let (accessions, sample_sha256) = sample(&read_file(&ask.sample)?)?;
    if sample_sha256 != ask.registration.sample_sha256 {
        return Err(FilingsError::Usage(format!(
            "the sample's sorted accessions hash to {sample_sha256}, not the frozen {}",
            ask.registration.sample_sha256
        )));
    }
    if ask.out.exists() {
        return Err(FilingsError::Usage(format!(
            "--out {} exists; name a directory that does not",
            ask.out.display()
        )));
    }
    let (version, _) = version_and_rules()?;
    if version != ask.registration.extract_version {
        return Err(FilingsError::Usage(format!(
            "this binary cuts under extract_version {version}, not the registered {}",
            ask.registration.extract_version
        )));
    }
    let db = store::open_read(&ask.store)?;
    let blobs = BlobStore::new(ask.store.join(store::BLOBS), store::WRITE_POLICY);
    let rows = store::sections_of_version(&db, &version)?;
    let mut documents = Vec::with_capacity(accessions.len());
    for accession in &accessions {
        let found: BTreeMap<&str, &FiledSection> = rows
            .iter()
            .filter(|row| row.accession == *accession && TRIAL_FORMS.contains(&row.form.as_str()))
            .map(|row| (row.raw_blob.as_str(), row))
            .collect();
        let filed = match found.values().collect::<Vec<_>>().as_slice() {
            [only] => **only,
            [] => {
                return Err(unread(
                    accession,
                    format!("no 10-K or 20-F sections row under extract_version {version}"),
                ))
            }
            _ => return Err(unread(accession, "two primary documents")),
        };
        let bytes = store::read_blob(&blobs, &filed.raw_blob)?;
        documents.push(rendered(filed, &bytes, &version)?);
    }
    std::fs::create_dir(&ask.out).map_err(FilingsError::Io)?;
    let mut entries = Vec::with_capacity(documents.len());
    for document in &documents {
        let state_file = format!("{}.state.txt", document.accession);
        let map_file = format!("{}.map.json", document.accession);
        std::fs::write(ask.out.join(&state_file), &document.state).map_err(FilingsError::Io)?;
        std::fs::write(ask.out.join(&map_file), document.map.to_string())
            .map_err(FilingsError::Io)?;
        entries.push(json!({
            "accession": document.accession, "form": document.form,
            "state": state_file, "map": map_file,
            "state_sha256": FileDigest::of(document.state.as_bytes()).hex(),
            "state_bytes": document.state.len(), "lines": document.lines,
        }));
    }
    let index = json!({
        "schema": STATES_SCHEMA,
        "extract_version": version,
        "sample_sha256": sample_sha256,
        "documents": entries,
    });
    std::fs::write(ask.out.join(INDEX_FILE), index.to_string()).map_err(FilingsError::Io)?;
    Ok(index)
}

#[derive(Debug, Clone)]
pub struct Score {
    pub answers: PathBuf,
    pub maps: PathBuf,
    pub registration: Registration,
}

/// One map, as `score-labels` reads it.
struct Map {
    form: String,
    document_bytes: u64,
    line_starts: Vec<u64>,
    contents: BTreeSet<usize>,
    cut: Option<(u64, u64)>,
}

fn read_json(path: &Path) -> Result<Value, FilingsError> {
    serde_json::from_slice(&read_file(path)?)
        .map_err(|why| unread(&path.display().to_string(), why))
}

fn map_of(value: &Value, what: &str) -> Result<Map, FilingsError> {
    if value["schema"] != MAP_SCHEMA {
        return Err(unread(what, format!("not {MAP_SCHEMA}")));
    }
    let number = |field: &Value| {
        field
            .as_u64()
            .ok_or_else(|| unread(what, "a byte is not a count"))
    };
    let line_starts = value["line_starts"]
        .as_array()
        .ok_or_else(|| unread(what, "no line_starts"))?
        .iter()
        .map(number)
        .collect::<Result<Vec<u64>, _>>()?;
    let document_bytes = number(&value["document_bytes"])?;
    let index = |id: &Value| {
        id.as_str()
            .and_then(line_index)
            .filter(|at| *at < line_starts.len())
            .ok_or_else(|| unread(what, format!("{id} is not a line of the map")))
    };
    let contents = value["contents_lines"]
        .as_array()
        .ok_or_else(|| unread(what, "no contents_lines"))?
        .iter()
        .map(index)
        .collect::<Result<BTreeSet<usize>, _>>()?;
    let cut = match &value["cut"]["start_line"] {
        Value::Null => None,
        start => {
            let start = line_starts[index(start)?];
            let end = match &value["cut"]["end_line"] {
                Value::Null => document_bytes,
                end => line_starts[index(end)?],
            };
            Some((start, end))
        }
    };
    let form = value["form"]
        .as_str()
        .filter(|form| TRIAL_FORMS.contains(form))
        .ok_or_else(|| unread(what, "a form other than 10-K or 20-F"))?;
    Ok(Map {
        form: form.to_owned(),
        document_bytes,
        line_starts,
        contents,
        cut,
    })
}

/// One (document, model) as the export states it.
#[derive(Debug, Clone, Default)]
struct Pair {
    closed: bool,
    /// Outcome `ok`, `empty` or `unparseable`: the model answered (R1).
    answered: bool,
    failed: bool,
    sent: bool,
    refused: bool,
    usable: bool,
    present: bool,
    pointer: bool,
    /// Raw bytes of the start and the end, and the start's line, when present.
    span: Option<(u64, u64, usize)>,
    cost: i64,
    costless: u64,
    latency_ms: Option<i64>,
}

fn pair_of(value: &Value, map: &Map, what: &str) -> Result<Pair, FilingsError> {
    let answer = &value["answer"];
    let usable = value["usable"] == true;
    let present = usable && answer["section_present"] == true;
    let byte_of = |id: &Value| {
        id.as_str()
            .and_then(line_index)
            .and_then(|at| map.line_starts.get(at).map(|byte| (*byte, at)))
            .ok_or_else(|| unread(what, format!("{id} is not a line of the map")))
    };
    let span = if present {
        let (start, line) = byte_of(&answer["start_line"])?;
        let end = match &answer["end_line"] {
            Value::Null => map.document_bytes,
            end => byte_of(end)?.0,
        };
        Some((start, end, line))
    } else {
        None
    };
    let cost = value["cost_micro_usd"]
        .as_i64()
        .ok_or_else(|| unread(what, "no cost_micro_usd"))?;
    let costless = value["costless_attempts"]
        .as_u64()
        .ok_or_else(|| unread(what, "no costless_attempts"))?;
    let attempts = value["attempts"]
        .as_u64()
        .ok_or_else(|| unread(what, "no attempts"))?;
    let outcome = value["outcome"].as_str();
    Ok(Pair {
        closed: value["closed"] == true,
        answered: outcome.is_some_and(|outcome| ANSWERED.contains(&outcome)),
        failed: outcome == Some(FAILED),
        sent: attempts > 0,
        refused: !value["refusal"].is_null(),
        usable,
        present,
        pointer: usable && answer["pointer_only"] == true,
        span,
        cost,
        costless,
        latency_ms: value["latency_ms"].as_i64(),
    })
}

fn near(left: u64, right: u64) -> bool {
    left.abs_diff(right) <= AGREE_BYTES
}

/// The value at `percent` by nearest rank; `None` with no values.
fn rank(sorted: &[i64], percent: usize) -> Option<i64> {
    let position = (sorted.len() * percent).div_ceil(100).max(1) - 1;
    sorted.get(position).copied()
}

#[derive(Debug, Clone, Default)]
struct Agreement {
    agree: usize,
    of: usize,
}

impl Agreement {
    fn add(&mut self, compared: Option<bool>) {
        if let Some(agree) = compared {
            self.of += 1;
            self.agree += usize::from(agree);
        }
    }

    fn value(&self) -> Value {
        json!({"agree": self.agree, "of": self.of})
    }
}

/// The registered counts R1 to R4 read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleInputs {
    pub complete: bool,
    pub usable: [usize; 2],
    pub consensus: usize,
    pub consensus_ten_k: usize,
    pub consensus_twenty_f: usize,
    pub consensus_in_contents: usize,
}

/// R1 to R4 verbatim, and what they decide: `measured_by_model`, `option_b` or `inconclusive`.
#[must_use]
pub fn rules(inputs: RuleInputs) -> ([bool; 4], &'static str) {
    let passed = [
        inputs.complete,
        inputs.usable.iter().all(|usable| *usable >= R2_USABLE),
        inputs.consensus >= R3_CONSENSUS
            && inputs.consensus_ten_k >= R3_TEN_K
            && inputs.consensus_twenty_f >= R3_TWENTY_F,
        inputs.consensus_in_contents <= R4_CONTENTS,
    ];
    let verdict = if !passed[0] {
        "inconclusive"
    } else if passed.iter().all(|pass| *pass) {
        "measured_by_model"
    } else {
        "option_b"
    };
    (passed, verdict)
}

/// `sections score-labels`: the registered metrics and rules over one export and the maps of the
/// states it was made from. Prints no filing text: documents are named by sample position.
pub fn score_labels(ask: &Score) -> Result<Value, FilingsError> {
    let export = read_json(&ask.answers)?;
    if export["schema"] != EXPORT_SCHEMA {
        return Err(unread("--answers", format!("not {EXPORT_SCHEMA}")));
    }
    let index_path = ask.maps.join(INDEX_FILE);
    let index_sha256 = FileDigest::of(&read_file(&index_path)?).hex().to_owned();
    let index = read_json(&index_path)?;
    let registration = &ask.registration;
    for (key, registered) in [
        ("sample_sha256", &registration.sample_sha256),
        ("extract_version", &registration.extract_version),
    ] {
        if index[key] != registered.as_str() {
            return Err(unread(
                INDEX_FILE,
                format!("{key} {} is not the registered {registered}", index[key]),
            ));
        }
    }
    let runs = export["runs"].as_array().cloned().unwrap_or_default();
    if runs.is_empty() {
        return Err(unread("--answers", "no run"));
    }
    if let Some(other) = runs
        .iter()
        .find(|run| run["states_index_sha256"] != index_sha256.as_str())
    {
        return Err(unread(
            "--answers",
            format!(
                "run {} was made from states {}, not {index_sha256}",
                other["run_id"], other["states_index_sha256"]
            ),
        ));
    }
    let entries = export["pairs"].as_array().cloned().unwrap_or_default();
    for (what, label_version) in runs
        .iter()
        .map(|run| ("a run", &run["label_version"]))
        .chain(
            entries
                .iter()
                .map(|pair| ("a pair", &pair["label_version"])),
        )
    {
        if *label_version != registration.label_version.as_str() {
            return Err(unread(
                "--answers",
                format!(
                    "{what} has label_version {label_version}, not the registered {}",
                    registration.label_version
                ),
            ));
        }
    }
    let stopped = runs.iter().any(|run| {
        run["ended"] != true
            || run["stopped_by"]
                .as_str()
                .is_some_and(|stop| STOPS.contains(&stop))
    });
    let models = &registration.models;
    let documents = index["documents"]
        .as_array()
        .cloned()
        .ok_or_else(|| unread(INDEX_FILE, "no documents"))?;
    let mut seen = BTreeSet::new();
    for entry in &entries {
        let model = entry["model"].as_str().unwrap_or_default();
        let accession = entry["accession"].as_str().unwrap_or_default();
        if !models.iter().any(|registered| registered == model) {
            return Err(unread(
                "--answers",
                format!("{model} is not a registered labeller"),
            ));
        }
        if !documents
            .iter()
            .any(|document| document["accession"] == accession)
        {
            return Err(unread(
                "--answers",
                "a pair of a document not in the sample",
            ));
        }
        if !seen.insert((accession, model)) {
            return Err(unread(
                "--answers",
                "two pairs of one document and one model",
            ));
        }
    }
    let mut usable = [0_usize; 2];
    let mut failed = [0_usize; 2];
    let (mut closed_pairs, mut answered_pairs) = (0, 0);
    let mut costs: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
    let mut costless = [0_u64; 2];
    let mut latencies: [Vec<i64>; 2] = [Vec::new(), Vec::new()];
    let mut consensus_by_form: BTreeMap<String, usize> = BTreeMap::new();
    let mut elements: BTreeMap<String, [Agreement; 4]> = BTreeMap::new();
    let (mut consensus, mut in_contents) = (0, 0);
    let mut against_cut: BTreeMap<&str, usize> = BTreeMap::new();
    let mut per_document = Vec::with_capacity(documents.len());
    for (position, document) in documents.iter().enumerate() {
        let accession = document["accession"].as_str().unwrap_or_default();
        let map_name = document["map"].as_str().unwrap_or_default();
        let map = map_of(&read_json(&ask.maps.join(map_name))?, map_name)?;
        let mut pairs: [Option<Pair>; 2] = [None, None];
        for entry in entries
            .iter()
            .filter(|entry| entry["accession"] == accession)
        {
            let Some(at) = models
                .iter()
                .position(|model| entry["model"] == model.as_str())
            else {
                continue;
            };
            pairs[at] = Some(pair_of(entry, &map, accession)?);
        }
        for (at, pair) in pairs.iter().enumerate() {
            let Some(pair) = pair else { continue };
            closed_pairs += usize::from(pair.closed && !pair.refused);
            answered_pairs += usize::from(pair.answered && !pair.refused);
            usable[at] += usize::from(pair.usable);
            failed[at] += usize::from(pair.failed);
            if pair.sent {
                costs[at].push(pair.cost);
            }
            costless[at] += pair.costless;
            latencies[at].extend(pair.latency_ms);
        }
        let both = match &pairs {
            [Some(left), Some(right)] if left.usable && right.usable => Some((left, right)),
            _ => None,
        };
        let flags = both
            .map(|(left, right)| (left.present == right.present, left.pointer == right.pointer));
        let spans = both.and_then(|(left, right)| left.span.zip(right.span));
        let ends = spans.map(|(left, right)| (near(left.0, right.0), near(left.1, right.1)));
        let agreed = flags.is_some_and(|(presence, pointer)| presence && pointer)
            && both.is_some_and(|(left, _)| !left.present || ends.is_some_and(|(s, e)| s && e));
        let form_elements = elements.entry(map.form.clone()).or_default();
        form_elements[0].add(flags.map(|(presence, _)| presence));
        form_elements[1].add(flags.map(|(_, pointer)| pointer));
        form_elements[2].add(ends.map(|(start, _)| start));
        form_elements[3].add(ends.map(|(_, end)| end));
        let mut contents = false;
        let mut cut = "not_compared";
        if agreed {
            consensus += 1;
            *consensus_by_form.entry(map.form.clone()).or_default() += 1;
            if let Some((left, right)) = spans {
                contents = map.contents.contains(&left.2) || map.contents.contains(&right.2);
                in_contents += usize::from(contents);
                cut = match map.cut {
                    None => "cut_refused",
                    Some((start, end)) => {
                        let inside = [left, right]
                            .iter()
                            .all(|span| near(span.0, start) && near(span.1, end));
                        if inside {
                            "agrees"
                        } else {
                            "differs"
                        }
                    }
                };
            } else {
                cut = if map.cut.is_some() {
                    "cut_without_section"
                } else {
                    "both_absent"
                };
            }
            *against_cut.entry(cut).or_default() += 1;
        }
        per_document.push(json!({
            "position": position, "form": map.form, "consensus": agreed,
            "start_in_contents": contents, "against_cut": cut,
            "usable": pairs.iter().map(|pair| pair.as_ref().is_some_and(|pair| pair.usable)).collect::<Vec<bool>>(),
            "answered": pairs.iter().map(|pair| pair.as_ref().is_some_and(|pair| pair.answered)).collect::<Vec<bool>>(),
        }));
    }
    let complete = !stopped && answered_pairs == documents.len() * models.len();
    let inputs = RuleInputs {
        complete,
        usable,
        consensus,
        consensus_ten_k: consensus_by_form
            .get(TRIAL_FORMS[0])
            .copied()
            .unwrap_or_default(),
        consensus_twenty_f: consensus_by_form
            .get(TRIAL_FORMS[1])
            .copied()
            .unwrap_or_default(),
        consensus_in_contents: in_contents,
    };
    let (passed, verdict) = rules(inputs);
    let costs_known = costless.iter().all(|count| *count == 0);
    let total: i64 = costs.iter().flatten().sum();
    let per_consensus = (costs_known && consensus > 0).then(|| {
        let documents = i64::try_from(consensus).unwrap_or(i64::MAX);
        (total + documents - 1) / documents
    });
    let model_rows: Vec<Value> = models
        .iter()
        .enumerate()
        .map(|(at, model)| {
            let mut sorted = latencies[at].clone();
            sorted.sort_unstable();
            let spent: i64 = costs[at].iter().sum();
            let count = i64::try_from(costs[at].len()).unwrap_or(i64::MAX);
            let known = costless[at] == 0;
            json!({
                "model": model, "usable": usable[at], "failed": failed[at],
                "of": documents.len(),
                "cost_micro_usd": {
                    "total": known.then_some(spent),
                    "mean_per_document": (known && count > 0).then(|| spent / count),
                    "max_per_document": costs[at].iter().max().filter(|_| known),
                    "costless_attempts": costless[at],
                },
                "latency_ms": {"p50": rank(&sorted, 50), "max": sorted.last()},
            })
        })
        .collect();
    let element_rows: BTreeMap<String, Value> = elements
        .into_iter()
        .map(|(form, [presence, pointer, start, end])| {
            (
                form,
                json!({"presence": presence.value(), "pointer": pointer.value(),
                       "start": start.value(), "end": end.value()}),
            )
        })
        .collect();
    let count = documents.len();
    Ok(json!({
        "schema": TRIAL_SCHEMA,
        "states_index_sha256": index_sha256,
        "sample_sha256": registration.sample_sha256,
        "extract_version": registration.extract_version,
        "label_version": registration.label_version,
        "documents": count,
        "models": model_rows,
        "requests_closed": closed_pairs,
        "requests_answered": answered_pairs,
        "stopped": stopped,
        "consensus": {
            "documents": consensus, "by_form": consensus_by_form,
            "disagreement_permille": (count > 0).then(|| (count - consensus) * 1_000 / count),
            "start_in_contents": in_contents,
            "against_cut": against_cut,
            "agree_bytes": AGREE_BYTES,
        },
        "agreement_per_element": element_rows,
        "cost_micro_usd": {
            "total": costs_known.then_some(total), "per_consensus_document": per_consensus,
            "extrapolated_200_documents": per_consensus.map(|cost| cost * EXTRAPOLATED_DOCUMENTS),
        },
        "rules": {
            "R1_complete": passed[0], "R2_usable": passed[1],
            "R3_consensus": passed[2], "R4_not_a_contents_list": passed[3],
            "thresholds": {"R2_usable": R2_USABLE, "R3_consensus": R3_CONSENSUS,
                           "R3_ten_k": R3_TEN_K, "R3_twenty_f": R3_TWENTY_F,
                           "R4_contents": R4_CONTENTS},
        },
        "verdict": verdict,
        "per_document": per_document,
    }))
}

#[cfg(test)]
mod tests {
    use super::{line_index, rules, sample, RuleInputs, FROZEN_SAMPLE_SHA256};

    const PASSING: RuleInputs = RuleInputs {
        complete: true,
        usable: [28, 30],
        consensus: 24,
        consensus_ten_k: 16,
        consensus_twenty_f: 8,
        consensus_in_contents: 1,
    };

    /// Section 12.4's rule table, each bar at its registered edge. Mutations 2026-12-03, each
    /// red: R2 `>=` made `>`; R3's 20-F bar dropped; R4 `<=` made `<`; R1 not checked first.
    #[test]
    fn each_rule_passes_at_its_registered_bar_and_fails_one_below_it() {
        assert_eq!(rules(PASSING), ([true; 4], "measured_by_model"));
        let below = [
            RuleInputs {
                usable: [27, 30],
                ..PASSING
            },
            RuleInputs {
                consensus: 23,
                ..PASSING
            },
            RuleInputs {
                consensus_ten_k: 14,
                ..PASSING
            },
            RuleInputs {
                consensus_twenty_f: 6,
                ..PASSING
            },
            RuleInputs {
                consensus_in_contents: 2,
                ..PASSING
            },
        ];
        for inputs in below {
            assert_eq!(rules(inputs).1, "option_b", "{inputs:?}");
        }
        let incomplete = RuleInputs {
            complete: false,
            ..PASSING
        };
        assert_eq!(
            rules(incomplete),
            ([false, true, true, true], "inconclusive")
        );
    }

    /// The bars are the registration's: held to section 12.4's rule table.
    #[test]
    fn the_bars_and_the_frozen_sample_are_the_ones_section_12_4_registers() {
        let design = include_str!("../../../docs/design/architecture.md");
        for named in [
            "| R2 usable | each model usable on at least 28 of 30 |",
            "| R3 consensus | at least 24 of 30, at least 15 of the 20 10-K and at least 7 of the 10 20-F |",
            "| R4 not a contents list | at most 1 consensus start inside a contents cluster |",
            "both starts and both ends within 200 bytes of each other",
            "| R1 complete | all 60 requests answered (outcome `ok`, `empty` or `unparseable`;",
            "Stop during the run: `cost_cap_reached`, `cost_estimate_broken`, or 3 `failed`",
            FROZEN_SAMPLE_SHA256,
            &format!("`label_version` `{}`", super::REGISTERED_LABEL_VERSION),
            &format!("`extract_version` `{}…`", &super::REGISTERED_EXTRACT_VERSION[..8]),
            super::REGISTERED_EXTRACT_VERSION,
        ] {
            assert!(design.contains(named), "{named}");
        }
        for model in super::REGISTERED_MODELS {
            assert!(design.contains(&format!("| `{model}` |")), "{model}");
        }
        assert_eq!(
            super::STOPS,
            ["cost_cap_reached", "cost_estimate_broken", "vendor_failing"]
        );
        assert_eq!(
            (
                super::R2_USABLE,
                super::R3_CONSENSUS,
                super::R3_TEN_K,
                super::R3_TWENTY_F
            ),
            (28, 24, 15, 7)
        );
        assert_eq!((super::R4_CONTENTS, super::AGREE_BYTES), (1, 200));
    }

    #[test]
    fn the_sample_hash_is_over_the_sorted_list_whatever_the_file_order() {
        let sorted = sample(b"a\nb\nc\n");
        let shuffled = sample(b"c\na\nb\n");
        assert_eq!(
            sorted.as_ref().map(|(_, hash)| hash.clone()).ok(),
            shuffled.as_ref().map(|(_, hash)| hash.clone()).ok()
        );
        assert_eq!(
            shuffled.map(|(order, _)| order).ok(),
            Some(vec!["c".to_owned(), "a".to_owned(), "b".to_owned()])
        );
        for refused in [&b"a\nb"[..], b"a\n\nb\n", b"a\na\n", b"a \n"] {
            assert!(sample(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_line_id_is_l_and_six_digits_from_one() {
        assert_eq!(line_index("L000001"), Some(0));
        assert_eq!(line_index("L000123"), Some(122));
        for refused in ["L000000", "L00001", "l000001", "L0000001", "000001"] {
            assert_eq!(line_index(refused), None, "{refused}");
        }
    }
}
