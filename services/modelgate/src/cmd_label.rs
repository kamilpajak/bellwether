//! `modelgate label run` and `modelgate label export`: step 15b's trial, `generate` over states
//! `filingvault sections label-states` wrote, into a label store of its own. The registered rules
//! are `docs/design/architecture.md` section 12.4, "Step 15b's trial"; the gates section 8 rows
//! MG20 to MG23.

use std::path::{Path, PathBuf};
use std::time::Duration;

use canon::FileDigest;
use chrono::{DateTime, NaiveTime, Timelike, Utc};
use serde_json::{json, Value};

use crate::cap::{parse_usd, refusal, worst_case_with_output, Caps, Spent};
use crate::cmd_shadow::{invalid, read_input, Finished, ShadowError, EXIT_INCOMPLETE, EXIT_OK};
use crate::label::{
    self, LabelDoc, LabelRequest, Listed, MAX_OUTPUT_TOKENS, REGISTERED_LABELLERS,
    REGISTERED_LABEL_VERSION, STATE_CEILING_BYTES,
};
use crate::ledger::{AttemptSlot, Opening};
use crate::model::ModelId;
use crate::response::{generated_text, read_generate, Outcome, Reading};
use crate::store::{stamp, LabelRequestRow, Store, DB_FILE};
use crate::wire::{ModelExchange, RouteList};

pub const RUN_SCHEMA: &str = "modelgate.label_run/1";
pub const EXPORT_SCHEMA: &str = "modelgate.label_export/1";
/// What `filingvault sections label-states` writes as `sample.json`.
pub const STATES_SCHEMA: &str = "filingvault.label_states/1";
pub const INDEX_FILE: &str = "sample.json";
/// One send and one retry per (document, model), registered 2026-12-03.
pub const MAX_ATTEMPTS: u32 = 2;
const RETRY_WAIT: Duration = Duration::from_secs(2);
/// A `Retry-After` above this is not waited out: the pair closes `failed`.
const RETRY_AFTER_CEILING: Duration = Duration::from_secs(300);
const TOO_MANY_REQUESTS: u16 = 429;
const SERVER_ERRORS: std::ops::RangeInclusive<u16> = 500..=599;
const SUCCESS: std::ops::Range<u16> = 200..300;
/// `failed` sends in a row from one model that stop the run; a retry is a send (registered
/// 2026-12-03, amended that day before any paid request).
pub const FAILED_IN_A_ROW: u32 = 3;
/// Minutes of each hour with no send: within 2 minutes of :00 and of :30, when a news collect
/// starts (section 12.4, row `where`).
const QUIET_MINUTES: [u32; 8] = [58, 59, 0, 1, 28, 29, 30, 31];
const SECONDS_PER_MINUTE: u64 = 60;
const MINUTES_PER_HOUR: u32 = 60;
/// Waits in a row before a clock that does not leave a quiet minute stops the run.
const QUIET_WAITS: u32 = 3;
/// The filings collect, extract and backup run inside [06:00Z, 09:30Z): no label run starts or
/// sends then.
const CLOSED_FROM: (u32, u32) = (6, 0);
const CLOSED_UNTIL: (u32, u32) = (9, 30);

/// One labeller: the build, the route the body names, and the prices the cap is given.
#[derive(Debug, Clone)]
pub struct Labeller {
    pub model: String,
    pub route: String,
    pub input_price_per_mtok: String,
    pub output_price_per_mtok: String,
}

#[derive(Debug, Clone)]
pub struct LabelArgs {
    pub states: PathBuf,
    pub label_doc: PathBuf,
    /// In the order each document is sent to them.
    pub labellers: Vec<Labeller>,
    pub run_cap_usd: String,
    pub day_cap_usd: String,
    pub total_cap_usd: String,
    pub store: PathBuf,
    pub dry_run: bool,
}

/// What the label run reaches outside itself through.
pub struct LabelEnv<'a> {
    pub exchange: &'a dyn ModelExchange,
    pub list: &'a dyn RouteList,
    pub now: &'a dyn Fn() -> DateTime<Utc>,
    pub sleep: &'a dyn Fn(Duration),
}

/// One document of the states directory, in sample order.
#[derive(Debug, Clone)]
struct StateDoc {
    accession: String,
    form: String,
    state: String,
}

struct Ready {
    model: ModelId,
    listed: Listed,
    input_price: i64,
    output_price: i64,
}

fn unparseable(why: impl ToString) -> ShadowError {
    ShadowError::InputUnparseable(why.to_string())
}

/// A plain file name inside the states directory, never a path out of it.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != ".."
}

/// `sample.json` and every state it names, each held to its recorded sha256.
fn read_states(dir: &Path) -> Result<(Vec<StateDoc>, String), ShadowError> {
    let index_bytes = read_input(&dir.join(INDEX_FILE))?;
    let index_sha256 = FileDigest::of(&index_bytes).hex().to_owned();
    let index: Value = serde_json::from_slice(&index_bytes)
        .map_err(|why| unparseable(format!("{INDEX_FILE}: {why}")))?;
    if index["schema"] != STATES_SCHEMA {
        return Err(unparseable(format!("{INDEX_FILE} is not {STATES_SCHEMA}")));
    }
    let entries = index["documents"]
        .as_array()
        .filter(|entries| !entries.is_empty())
        .ok_or_else(|| unparseable(format!("{INDEX_FILE} names no document")))?;
    let mut docs = Vec::with_capacity(entries.len());
    for entry in entries {
        let text = |key: &str| {
            entry[key]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| unparseable(format!("{INDEX_FILE}: a document with no {key}")))
        };
        let (accession, form, file, sha256) = (
            text("accession")?,
            text("form")?,
            text("state")?,
            text("state_sha256")?,
        );
        if !plain_name(&file) {
            return Err(unparseable(format!(
                "{INDEX_FILE}: {file:?} is not a file name"
            )));
        }
        let bytes = read_input(&dir.join(&file))?;
        if FileDigest::of(&bytes).hex() != sha256 {
            return Err(unparseable(format!(
                "{file} does not hash to its state_sha256"
            )));
        }
        let state =
            String::from_utf8(bytes).map_err(|_| unparseable(format!("{file} is not UTF-8")))?;
        docs.push(StateDoc {
            accession,
            form,
            state,
        });
    }
    Ok((docs, index_sha256))
}

fn at_hour_minute(at: DateTime<Utc>, (hour, minute): (u32, u32)) -> NaiveTime {
    NaiveTime::from_hms_opt(hour, minute, 0).unwrap_or(at.time())
}

/// Whether `at` is inside the hours no label run starts or sends in.
#[must_use]
pub fn closed_hours(at: DateTime<Utc>) -> bool {
    let time = at.time();
    time >= at_hour_minute(at, CLOSED_FROM) && time < at_hour_minute(at, CLOSED_UNTIL)
}

/// How long to wait before a send at `at`: `None` outside a quiet minute.
#[must_use]
pub fn quiet_wait(at: DateTime<Utc>) -> Option<Duration> {
    let minute = at.minute();
    if !QUIET_MINUTES.contains(&minute) {
        return None;
    }
    let next_open = QUIET_MINUTES
        .iter()
        .map(|quiet| (quiet + 1) % MINUTES_PER_HOUR)
        .filter(|open| !QUIET_MINUTES.contains(open))
        .map(|open| (open + MINUTES_PER_HOUR - minute) % MINUTES_PER_HOUR)
        .min()?;
    let seconds = u64::from(next_open) * SECONDS_PER_MINUTE - u64::from(at.second());
    Some(Duration::from_secs(seconds.max(1)))
}

#[derive(Default)]
struct Counts {
    pairs: u64,
    planned: u64,
    planned_worst_case: i64,
    sent: u64,
    already_asked: u64,
    state_over_context: u64,
    refused_by_cap: u64,
    left: u64,
    failed_pairs: u64,
    ok: u64,
    empty: u64,
    unparseable: u64,
}

enum Sent {
    Answered(Outcome),
    Failed,
    Refused,
}

struct Run<'a> {
    args: &'a LabelArgs,
    env: &'a LabelEnv<'a>,
    store: Store,
    doc: LabelDoc,
    caps: Caps,
    run_id: String,
    spent: Spent,
    planned_spent: Spent,
    ordinal: u32,
    counts: Counts,
    failed_in_a_row: Vec<u32>,
    stopped_by: Option<&'static str>,
    store_failure: Option<String>,
}

/// Section 12.4's labellers in its order, at its prices, and nothing else (MG20).
fn registered(labellers: &[Labeller]) -> Result<(), ShadowError> {
    let same = |given: &Labeller, registered: &label::RegisteredLabeller| {
        let price = |text: &str| parse_usd(text).ok();
        given.model == registered.model
            && given.route == registered.route
            && price(&given.input_price_per_mtok) == price(registered.input_price_per_mtok)
            && price(&given.output_price_per_mtok) == price(registered.output_price_per_mtok)
    };
    let matches = labellers.len() == REGISTERED_LABELLERS.len()
        && labellers
            .iter()
            .zip(REGISTERED_LABELLERS.iter())
            .all(|(given, registered)| same(given, registered));
    if matches {
        return Ok(());
    }
    let named: Vec<String> = REGISTERED_LABELLERS
        .iter()
        .map(|registered| {
            format!(
                "--model {} --route {} --input-price-per-mtok {} --output-price-per-mtok {}",
                registered.model,
                registered.route,
                registered.input_price_per_mtok,
                registered.output_price_per_mtok
            )
        })
        .collect();
    Err(invalid(format!(
        "the labellers are not section 12.4's; a label run takes exactly, in this order: {}",
        named.join(", ")
    )))
}

/// The labellers, each route checked against one GET of the list before any row (MG20).
fn ready_labellers(args: &LabelArgs, env: &LabelEnv) -> Result<(Vec<Ready>, Vec<u8>), ShadowError> {
    registered(&args.labellers)?;
    let mut parsed = Vec::with_capacity(args.labellers.len());
    for labeller in &args.labellers {
        let model = ModelId::parse(&labeller.model).map_err(invalid)?;
        let input_price = parse_usd(&labeller.input_price_per_mtok).map_err(invalid)?;
        let output_price = parse_usd(&labeller.output_price_per_mtok).map_err(invalid)?;
        if input_price == 0 || output_price == 0 {
            return Err(invalid(
                "a price of 0 makes every worst case 0, so no cap could refuse a call",
            ));
        }
        if parsed
            .iter()
            .any(|(other, ..): &(ModelId, _, _, _)| other == &model)
        {
            return Err(invalid(format!(
                "--model {} is named twice",
                model.as_str()
            )));
        }
        parsed.push((model, labeller.route.clone(), input_price, output_price));
    }
    let answer = env.list.list().map_err(|kind| {
        ShadowError::VendorUnreachable(Box::new(json!({"route_list": {"transport_failure": kind}})))
    })?;
    if !SUCCESS.contains(&answer.status) {
        return Err(ShadowError::VendorUnreachable(Box::new(
            json!({"route_list": {"http_status": answer.status}}),
        )));
    }
    let mut ready = Vec::with_capacity(parsed.len());
    for (model, route, input_price, output_price) in parsed {
        let refused = |why: label::RouteError| match why.code() {
            "model_route_mismatch" => ShadowError::RouteMismatch(why.to_string()),
            _ => unparseable(why),
        };
        let listed = label::listed(&answer.body, &route).map_err(refused)?;
        label::check_route(&listed, &model, input_price, output_price).map_err(refused)?;
        ready.push(Ready {
            model,
            listed,
            input_price,
            output_price,
        });
    }
    Ok((ready, answer.body))
}

pub fn run(args: &LabelArgs, env: &LabelEnv) -> Result<Finished, ShadowError> {
    let caps = Caps {
        run: parse_usd(&args.run_cap_usd).map_err(invalid)?,
        day: parse_usd(&args.day_cap_usd).map_err(invalid)?,
        total: parse_usd(&args.total_cap_usd).map_err(invalid)?,
    };
    let file = read_input(&args.label_doc)?;
    let doc = LabelDoc::parse(&file).map_err(|why| unparseable(format!("--labels: {why}")))?;
    if doc.version() != REGISTERED_LABEL_VERSION {
        return Err(invalid(format!(
            "--labels has label_version {}, not section 12.4's {REGISTERED_LABEL_VERSION}",
            doc.version()
        )));
    }
    let (docs, index_sha256) = read_states(&args.states)?;
    let started = (env.now)();
    if !args.dry_run && closed_hours(started) {
        return Err(ShadowError::WindowClosed(format!(
            "{} is inside 06:00Z to 09:30Z, when the filings units run; start after 09:30Z",
            stamp(started)
        )));
    }
    let (ready, list_bytes) = ready_labellers(args, env)?;
    let store = if args.dry_run {
        Store::read_only_labels(&args.store)?
    } else {
        Store::open_labels(&args.store)?
    };
    let run_id = stamp(started);
    let mut swept = 0;
    if !args.dry_run {
        swept = store.sweep(started, &run_id)?;
        store.record_label_doc(&doc, &file)?;
        let list = store.put_blob(&list_bytes)?;
        let labellers: Vec<Value> = ready
            .iter()
            .map(|ready| {
                json!({
                    "model": ready.model.as_str(), "route": ready.listed.route,
                    "input_price_micro_usd_per_mtok": ready.input_price,
                    "output_price_micro_usd_per_mtok": ready.output_price,
                    "listed_input_micro_usd_per_mtok": ready.listed.input_micro_usd_per_mtok,
                    "listed_output_micro_usd_per_mtok": ready.listed.output_micro_usd_per_mtok,
                    "reasoning_disabled": ready.listed.reasoning,
                })
            })
            .collect();
        store.run_event(
            &run_id,
            "started",
            started,
            &json!({
                "label_version": doc.version(), "label_file_sha256": doc.file_sha256(),
                "states_index_sha256": index_sha256, "documents": docs.len(),
                "route_list_sha256": list.hex(), "labellers": labellers,
                "caps_micro_usd": {"run": caps.run, "day": caps.day, "total": caps.total},
            }),
        )?;
    }
    let stopped_by = store.unacked_cost_break()?.map(|_| "cost_estimate_broken");
    let spent = store.spent(&run_id, started)?;
    let mut run = Run {
        args,
        env,
        store,
        doc,
        caps,
        run_id,
        spent,
        planned_spent: spent,
        ordinal: 0,
        counts: Counts::default(),
        failed_in_a_row: vec![0; ready.len()],
        stopped_by,
        store_failure: None,
    };
    'documents: for (position, state_doc) in docs.iter().enumerate() {
        for (index, labeller) in ready.iter().enumerate() {
            match run.pair(position, state_doc, index, labeller) {
                Err(ShadowError::Store(why)) if run.counts.sent > 0 => {
                    run.store_failure = Some(why.to_string());
                    run.stopped_by = Some("store_failed");
                    break 'documents;
                }
                other => other?,
            }
        }
    }
    run.finish(&index_sha256, &ready, swept)
}

impl Run<'_> {
    fn pair(
        &mut self,
        position: usize,
        state_doc: &StateDoc,
        index: usize,
        labeller: &Ready,
    ) -> Result<(), ShadowError> {
        self.counts.pairs += 1;
        let request = label::build(
            &self.doc,
            &labeller.model,
            &labeller.listed,
            (labeller.input_price, labeller.output_price),
            &state_doc.state,
        )
        .map_err(unparseable)?;
        let over = state_doc.state.len() > STATE_CEILING_BYTES;
        let worst = worst_case_with_output(
            request.bytes.len(),
            labeller.input_price,
            MAX_OUTPUT_TOKENS,
            labeller.output_price,
        );
        let model = labeller.model.as_str();
        match self
            .store
            .label_request(&state_doc.accession, model, self.doc.version())?
        {
            Some(row) if row.idempotency_key != request.idempotency_key => {
                return Err(unparseable(format!(
                    "the state of {} for {model} is not the one an earlier run recorded",
                    state_doc.accession
                )));
            }
            Some(_) => {}
            None if self.args.dry_run => {}
            None => self.store.insert_label_request(&LabelRequestRow {
                idempotency_key: &request.idempotency_key,
                label_version: self.doc.version(),
                accession: &state_doc.accession,
                form: &state_doc.form,
                position,
                model,
                route: &labeller.listed.route,
                state: state_doc.state.as_bytes(),
                request: &request.bytes,
                worst_case_micro_usd: worst,
                refusal: over.then_some("state_over_context"),
                run_id: &self.run_id,
            })?,
        }
        if over {
            self.counts.state_over_context += 1;
            return Ok(());
        }
        if self.store.request_asked(&request.idempotency_key)? {
            self.counts.already_asked += 1;
            return Ok(());
        }
        if self.stopped_by.is_some() {
            self.counts.left += 1;
            return Ok(());
        }
        self.counts.planned += 1;
        self.counts.planned_worst_case += worst;
        if self.args.dry_run {
            if refusal(self.caps, self.planned_spent, worst).is_some() {
                self.counts.refused_by_cap += 1;
            } else {
                self.planned_spent.add(worst);
            }
            return Ok(());
        }
        match self.send(&request, worst, index)? {
            Sent::Answered(outcome) => match outcome {
                Outcome::Ok => self.counts.ok += 1,
                Outcome::Empty => self.counts.empty += 1,
                _ => self.counts.unparseable += 1,
            },
            Sent::Refused => self.counts.left += 1,
            Sent::Failed => self.counts.failed_pairs += 1,
        }
        Ok(())
    }

    /// Waits out a quiet minute; `Some` names why no send may follow.
    fn hold(&self) -> Option<&'static str> {
        for _ in 0..=QUIET_WAITS {
            let now = (self.env.now)();
            if closed_hours(now) {
                return Some("window_closed");
            }
            (self.env.sleep)(quiet_wait(now)?);
        }
        Some("window_closed")
    }

    fn send(
        &mut self,
        request: &LabelRequest,
        worst: i64,
        index: usize,
    ) -> Result<Sent, ShadowError> {
        for attempt in 1..=MAX_ATTEMPTS {
            if let Some(why) = self.hold() {
                self.stopped_by = Some(why);
                return Ok(Sent::Refused);
            }
            if refusal(self.caps, self.spent, worst).is_some() {
                self.counts.refused_by_cap += 1;
                self.stopped_by = Some("cost_cap_reached");
                return Ok(Sent::Refused);
            }
            let mut slot = AttemptSlot::open(
                &self.store,
                &Opening {
                    run_id: &self.run_id,
                    ordinal: self.ordinal,
                    idempotency_key: &request.idempotency_key,
                    worst_case_micro_usd: worst,
                    at: (self.env.now)(),
                },
            )?;
            self.ordinal += 1;
            self.spent.add(worst);
            let exchanged = self.env.exchange.send(slot.take_permit()?, &request.bytes);
            self.counts.sent += 1;
            let reading = match &exchanged.answer {
                Ok(answer) => read_generate(answer.status, &answer.body),
                Err(_) => Reading {
                    outcome: Outcome::Failed,
                    cost_micro_usd: None,
                    answering_model: None,
                },
            };
            slot.close(&self.store, &exchanged, &reading, (self.env.now)())?;
            if let Some(cost) = reading.cost_micro_usd {
                self.spent.add(cost - worst);
                if cost > worst {
                    let detail = json!({
                        "idempotency_key": request.idempotency_key,
                        "vendor_micro_usd": cost, "worst_case_micro_usd": worst,
                    });
                    self.store.run_event(
                        &self.run_id,
                        "cost_estimate_broken",
                        (self.env.now)(),
                        &detail,
                    )?;
                    self.stopped_by = Some("cost_estimate_broken");
                }
            }
            if reading.outcome.answered() {
                self.failed_in_a_row[index] = 0;
                return Ok(Sent::Answered(reading.outcome));
            }
            self.failed_in_a_row[index] += 1;
            if self.failed_in_a_row[index] >= FAILED_IN_A_ROW && self.stopped_by.is_none() {
                self.stopped_by = Some("vendor_failing");
            }
            let (retryable, retry_after) = match &exchanged.answer {
                Err(_) => (true, None),
                Ok(answer) => (
                    answer.status == TOO_MANY_REQUESTS || SERVER_ERRORS.contains(&answer.status),
                    answer.retry_after_seconds,
                ),
            };
            if !retryable || attempt == MAX_ATTEMPTS || self.stopped_by.is_some() {
                break;
            }
            let wait = retry_after.map_or(RETRY_WAIT, Duration::from_secs);
            if wait > RETRY_AFTER_CEILING {
                break;
            }
            (self.env.sleep)(wait);
        }
        Ok(Sent::Failed)
    }

    fn finish(
        self,
        index_sha256: &str,
        ready: &[Ready],
        swept: u64,
    ) -> Result<Finished, ShadowError> {
        let counts = &self.counts;
        let error_code = match self.stopped_by {
            Some(code @ ("store_failed" | "cost_estimate_broken" | "cost_cap_reached")) => {
                Some(code)
            }
            Some(_) => Some("partial_label"),
            None if counts.failed_pairs > 0 || counts.state_over_context > 0 => {
                Some("partial_label")
            }
            None if counts.empty + counts.unparseable > 0 => Some("unusable_answer"),
            None => None,
        };
        let exit = if error_code.is_some() {
            EXIT_INCOMPLETE
        } else {
            EXIT_OK
        };
        let labellers: Vec<Value> = ready
            .iter()
            .map(|ready| {
                json!({
                    "model": ready.model.as_str(), "route": ready.listed.route,
                    "reasoning_disabled": ready.listed.reasoning,
                })
            })
            .collect();
        let envelope = json!({
            "schema": RUN_SCHEMA,
            "dry_run": self.args.dry_run,
            "changed": !self.args.dry_run && counts.sent > 0,
            "run_id": self.run_id,
            "label_version": self.doc.version(),
            "label_document": self.doc.name(),
            "states_index_sha256": index_sha256,
            "labellers": labellers,
            "requests": {
                "pairs": counts.pairs, "planned": counts.planned, "sent": counts.sent,
                "already_asked": counts.already_asked,
                "state_over_context": counts.state_over_context,
                "refused_by_cap": counts.refused_by_cap, "left": counts.left,
                "ok": counts.ok, "empty": counts.empty, "unparseable": counts.unparseable,
                "failed_pairs": counts.failed_pairs,
            },
            "cost_micro_usd": {
                "run": self.spent.run, "day": self.spent.day, "total": self.spent.total,
                "run_cap": self.caps.run, "day_cap": self.caps.day, "total_cap": self.caps.total,
                "planned_worst_case": counts.planned_worst_case,
            },
            "store": {
                "attempts_abandoned_by_sweep": swept,
                "failure": self.store_failure,
            },
            "stopped_by": self.stopped_by,
            "exit": {"code": exit, "error_code": error_code},
        });
        if !self.args.dry_run {
            let detail = json!({"exit": envelope["exit"], "stopped_by": self.stopped_by});
            self.store
                .run_event(&self.run_id, "ended", (self.env.now)(), &detail)?;
        }
        Ok(Finished { envelope, exit })
    }
}

fn milliseconds(from: &str, to: &str) -> Option<i64> {
    let from = from.parse::<DateTime<Utc>>().ok()?;
    let to = to.parse::<DateTime<Utc>>().ok()?;
    Some((to - from).num_milliseconds())
}

/// Every (document, model) of a label store with its attempts read back, the answer's usability
/// checked against the state stored with it. Read-only; holds filing text (`start_words`).
pub fn export(root: &Path) -> Result<Value, ShadowError> {
    if !root.join(DB_FILE).is_file() {
        return Err(ShadowError::InputAbsent(format!(
            "{} holds no {DB_FILE}",
            root.display()
        )));
    }
    let store = Store::read_only_labels(root)?;
    let mut pairs = Vec::new();
    for row in store.label_requests()? {
        let attempts = store.label_attempts(&row.idempotency_key)?;
        let closing = attempts
            .iter()
            .rev()
            .find(|attempt| attempt.outcome.is_some());
        let closed = attempts.iter().any(|attempt| {
            attempt
                .outcome
                .as_deref()
                .is_some_and(|outcome| outcome != Outcome::Abandoned.name())
        });
        let mut answer = Value::Null;
        let mut unusable = Value::Null;
        let mut provider = Value::Null;
        if let Some(hex) = closing.and_then(|attempt| attempt.response_sha256.as_ref()) {
            let body: Value = serde_json::from_slice(&store.read_blob(hex)?).unwrap_or_default();
            provider = body["provider"].clone();
        }
        if let Some(hex) = closing
            .filter(|attempt| attempt.outcome.as_deref() == Some(Outcome::Ok.name()))
            .and_then(|attempt| attempt.response_sha256.as_ref())
        {
            let body = store.read_blob(hex)?;
            let state = String::from_utf8(store.read_blob(&row.state_sha256)?)
                .map_err(|_| unparseable(format!("state {} is not UTF-8", row.state_sha256)))?;
            match generated_text(&body).map(|text| label::usable(&text, &state)) {
                Some(Ok(read)) => answer = json!(read),
                Some(Err(why)) => unusable = json!(why.name()),
                None => unusable = json!(label::Unusable::NotTheSchema.name()),
            }
        }
        let latency = closing.and_then(|attempt| {
            milliseconds(
                attempt.requested_at.as_deref()?,
                attempt.received_at.as_deref()?,
            )
        });
        let cost: i64 = attempts.iter().filter_map(|a| a.cost_micro_usd).sum();
        let costless = attempts
            .iter()
            .filter(|a| a.outcome.is_some() && a.cost_micro_usd.is_none())
            .count();
        pairs.push(json!({
            "accession": row.accession, "form": row.form, "position": row.position,
            "model": row.model, "route": row.route, "label_version": row.label_version,
            "refusal": row.refusal,
            "worst_case_micro_usd": row.worst_case_micro_usd,
            "request_bytes": row.request_bytes,
            "attempts": attempts.len(),
            "closed": closed,
            "outcome": closing.and_then(|attempt| attempt.outcome.clone()),
            "http_status": closing.and_then(|attempt| attempt.http_status),
            "usable": answer.is_object(),
            "unusable": unusable,
            "answer": answer,
            "cost_micro_usd": cost,
            "costless_attempts": costless,
            "latency_ms": latency,
            "model_build": closing.and_then(|attempt| attempt.answering_model.clone()),
            "provider": provider,
        }));
    }
    let runs: Vec<Value> = store
        .runs()?
        .into_iter()
        .map(|run| {
            json!({
                "run_id": run.run_id,
                "ended": run.ended.is_some(),
                "stopped_by": run.ended.as_ref().map_or(Value::Null, |ended| ended["stopped_by"].clone()),
                "label_version": run.started["label_version"],
                "states_index_sha256": run.started["states_index_sha256"],
            })
        })
        .collect();
    Ok(json!({
        "schema": EXPORT_SCHEMA,
        "runs": runs,
        "pairs": pairs,
    }))
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::path::Path;
    use std::time::Duration;

    use canon::FileDigest;
    use chrono::{DateTime, TimeDelta, Utc};
    use rusqlite::Connection;
    use serde_json::{json, Value};
    use tempfile::TempDir;

    use super::{
        closed_hours, export, quiet_wait, run, LabelArgs, LabelEnv, Labeller, FAILED_IN_A_ROW,
        INDEX_FILE, STATES_SCHEMA,
    };
    use crate::cmd_shadow::{Finished, ShadowError};
    use crate::label::tests::{
        model_list, COMMITTED, DEEPSEEK_ROUTE, DEEPSEEK_SLUG, OPENAI_ROUTE, OPENAI_SLUG,
    };
    use crate::label::STATE_CEILING_BYTES;
    use crate::ledger::SendPermit;
    use crate::store::{Store, DB_FILE};
    use crate::wire::tests::{http, Loopback};
    use crate::wire::{Exchanged, HttpAnswer, ModelExchange, ModelList, RouteList};

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    const NOW: &str = "2026-12-03T12:10:00Z";
    const LATER: &str = "2026-12-03T12:20:00Z";
    /// 100 micro-USD: under every worst case here (a state of 100 bytes at OpenAI's listed
    /// input price is 40 micro-USD before the output term of 6,400).
    const COST_USD: f64 = 0.000_1;

    const ANSWER: &str = r#"{"section_present":true,"start_line":"L000002","start_words":"Item 1. Business","end_line":"L000004","pointer_only":false}"#;

    fn state(marker: &str) -> String {
        format!(
            "Form: 10-K\nL000001\t{marker}\nL000002\tItem 1. Business\nL000003\tWe make things.\nL000004\tItem 1A. Risk Factors\n"
        )
    }

    fn completion(model: &str, content: &str, cost: f64) -> String {
        json!({"model": model, "provider": "Vendor", "usage": {"cost": cost},
               "choices": [{"message": {"role": "assistant", "content": content}}]})
        .to_string()
    }

    /// A states directory as `filingvault sections label-states` writes it.
    fn states(dir: &Path, docs: &[(&str, &str, String)]) -> TestResult {
        let mut entries = Vec::new();
        for (accession, form, text) in docs {
            let file = format!("{accession}.state.txt");
            std::fs::write(dir.join(&file), text)?;
            entries.push(json!({"accession": accession, "form": form, "state": file,
                                "state_sha256": FileDigest::of(text.as_bytes()).hex()}));
        }
        let index = json!({"schema": STATES_SCHEMA, "documents": entries});
        std::fs::write(dir.join(INDEX_FILE), index.to_string())?;
        Ok(())
    }

    struct Fixture {
        root: TempDir,
    }

    impl Fixture {
        fn new(docs: &[(&str, &str, String)]) -> TestResult<Self> {
            let root = TempDir::new()?;
            std::fs::create_dir(root.path().join("states"))?;
            states(&root.path().join("states"), docs)?;
            std::fs::write(root.path().join("label.json"), COMMITTED)?;
            Ok(Self { root })
        }

        fn store(&self) -> std::path::PathBuf {
            self.root.path().join("store")
        }

        fn args(&self, caps: &str) -> LabelArgs {
            LabelArgs {
                states: self.root.path().join("states"),
                label_doc: self.root.path().join("label.json"),
                labellers: vec![
                    Labeller {
                        model: OPENAI_SLUG.to_owned(),
                        route: OPENAI_ROUTE.to_owned(),
                        input_price_per_mtok: "0.40".to_owned(),
                        output_price_per_mtok: "1.60".to_owned(),
                    },
                    Labeller {
                        model: DEEPSEEK_SLUG.to_owned(),
                        route: DEEPSEEK_ROUTE.to_owned(),
                        input_price_per_mtok: "0.0505".to_owned(),
                        output_price_per_mtok: "0.48".to_owned(),
                    },
                ],
                run_cap_usd: caps.to_owned(),
                day_cap_usd: caps.to_owned(),
                total_cap_usd: caps.to_owned(),
                store: self.store(),
                dry_run: false,
            }
        }

        fn rows(&self, sql: &str) -> TestResult<i64> {
            if !self.store().join(DB_FILE).is_file() {
                return Ok(0);
            }
            Ok(Connection::open(self.store().join(DB_FILE))?
                .query_row(sql, [], |row| row.get(0))?)
        }

        fn opened(&self) -> TestResult<i64> {
            self.rows("SELECT COUNT(*) FROM attempt_events WHERE event = 'opened'")
        }
    }

    /// A scripted exchange: one answer per send, in order, and the `model` of each body sent.
    struct Script {
        answers: RefCell<VecDeque<Result<HttpAnswer, &'static str>>>,
        sent_models: RefCell<Vec<String>>,
    }

    impl Script {
        fn new(answers: Vec<Result<HttpAnswer, &'static str>>) -> Self {
            Self {
                answers: RefCell::new(answers.into()),
                sent_models: RefCell::new(Vec::new()),
            }
        }

        fn sent(&self) -> Vec<String> {
            self.sent_models.borrow().clone()
        }
    }

    impl ModelExchange for Script {
        fn send(&self, permit: SendPermit, body: &[u8]) -> Exchanged {
            let parsed: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            self.sent_models
                .borrow_mut()
                .push(parsed["model"].as_str().unwrap_or_default().to_owned());
            let answer = self
                .answers
                .borrow_mut()
                .pop_front()
                .unwrap_or(Err("script_exhausted"));
            let at = DateTime::<Utc>::UNIX_EPOCH;
            Exchanged::new(permit, at, at + TimeDelta::milliseconds(1_500), answer)
        }
    }

    fn ok(model: &str) -> Result<HttpAnswer, &'static str> {
        Ok(HttpAnswer {
            status: 200,
            body: completion(model, ANSWER, COST_USD).into_bytes(),
            retry_after_seconds: None,
        })
    }

    fn status(code: u16, retry_after: Option<u64>) -> Result<HttpAnswer, &'static str> {
        Ok(HttpAnswer {
            status: code,
            body: br#"{"error":{"message":"no"}}"#.to_vec(),
            retry_after_seconds: retry_after,
        })
    }

    struct List(String);

    impl RouteList for List {
        fn list(&self) -> Result<HttpAnswer, &'static str> {
            Ok(HttpAnswer {
                status: 200,
                body: self.0.clone().into_bytes(),
                retry_after_seconds: None,
            })
        }
    }

    /// A clock that `sleep` moves forward, and the waits it was asked for.
    struct Clock {
        at: Cell<DateTime<Utc>>,
        waits: RefCell<Vec<Duration>>,
    }

    impl Clock {
        fn at(text: &str) -> TestResult<Self> {
            Ok(Self {
                at: Cell::new(text.parse()?),
                waits: RefCell::new(Vec::new()),
            })
        }
    }

    fn labelled(
        args: &LabelArgs,
        exchange: &dyn ModelExchange,
        list: &dyn RouteList,
        clock: &Clock,
    ) -> Result<Finished, ShadowError> {
        let now = || clock.at.get();
        let sleep = |wait: Duration| {
            clock.waits.borrow_mut().push(wait);
            let step = TimeDelta::from_std(wait).unwrap_or(TimeDelta::zero());
            clock.at.set(clock.at.get() + step);
        };
        run(
            args,
            &LabelEnv {
                exchange,
                list,
                now: &now,
                sleep: &sleep,
            },
        )
    }

    fn two_docs() -> Vec<(&'static str, &'static str, String)> {
        vec![
            ("0000000001-26-000001", "10-K", state("first")),
            ("0000000002-26-000002", "20-F", state("second")),
        ]
    }

    /// Section 12.4, row `order`: in sample order, OpenAI then DeepSeek per document.
    #[test]
    fn each_document_is_sent_to_each_labeller_in_sample_order_and_exported_usable() -> TestResult {
        let fixture = Fixture::new(&two_docs())?;
        let script = Script::new(vec![
            ok(OPENAI_SLUG),
            ok(DEEPSEEK_SLUG),
            ok(OPENAI_SLUG),
            ok(DEEPSEEK_SLUG),
        ]);
        let clock = Clock::at(NOW)?;
        let done = labelled(&fixture.args("4"), &script, &List(model_list()), &clock)?;
        assert_eq!(
            script.sent(),
            [OPENAI_ROUTE, DEEPSEEK_ROUTE, OPENAI_ROUTE, DEEPSEEK_ROUTE]
        );
        assert_eq!(done.exit, 0, "{}", done.envelope);
        assert_eq!(done.envelope["requests"]["ok"], 4);
        let exported = export(&fixture.store())?;
        let pairs = exported["pairs"].as_array().cloned().unwrap_or_default();
        let read: Vec<(Value, Value, Value, Value)> = pairs
            .iter()
            .map(|pair| {
                (
                    pair["accession"].clone(),
                    pair["model"].clone(),
                    pair["usable"].clone(),
                    pair["latency_ms"].clone(),
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                (
                    json!("0000000001-26-000001"),
                    json!(OPENAI_SLUG),
                    json!(true),
                    json!(1_500)
                ),
                (
                    json!("0000000001-26-000001"),
                    json!(DEEPSEEK_SLUG),
                    json!(true),
                    json!(1_500)
                ),
                (
                    json!("0000000002-26-000002"),
                    json!(OPENAI_SLUG),
                    json!(true),
                    json!(1_500)
                ),
                (
                    json!("0000000002-26-000002"),
                    json!(DEEPSEEK_SLUG),
                    json!(true),
                    json!(1_500)
                ),
            ]
        );
        assert_eq!(pairs[0]["answer"]["start_line"], "L000002");
        assert_eq!(pairs[0]["cost_micro_usd"], 100);
        assert_eq!(pairs[0]["model_build"], OPENAI_SLUG);
        assert_eq!(pairs[0]["provider"], "Vendor");
        Ok(())
    }

    /// Section 8 row MG20 over the real `ModelList` against a `127.0.0.1` listener: a list whose
    /// route serves another slug, lists a price above the registered one or lacks the route is
    /// refused before the store exists. Mutation 2026-12-03, the `check_route` call removed from
    /// `ready_labellers`: red (the run sends).
    #[test]
    fn a_wrong_slug_a_higher_price_or_a_missing_route_is_refused_with_no_attempt_row() -> TestResult
    {
        let cases = [
            (
                "slug",
                model_list().replace(OPENAI_SLUG, "openai/gpt-4.1-mini-2025-04-15"),
            ),
            ("price", model_list().replace("0.00000048", "0.00000049")),
            (
                "missing",
                model_list().replace(&format!("\"{OPENAI_ROUTE}\""), "\"openai/gpt-4.1\""),
            ),
        ];
        for (name, served_list) in cases {
            assert_ne!(served_list, model_list(), "{name}");
            let fixture = Fixture::new(&two_docs())?;
            let served = Loopback::serving(vec![http("200 OK", "", &served_list)])?;
            let list = ModelList::loopback(served.url.clone());
            let script = Script::new(vec![ok(OPENAI_SLUG); 4]);
            let refused = labelled(&fixture.args("4"), &script, &list, &Clock::at(NOW)?);
            assert!(
                matches!(&refused, Err(error) if error.code() == "model_route_mismatch" && error.exit() == 2),
                "{name}: {refused:?}"
            );
            assert_eq!(served.requests().len(), 1, "{name}");
            assert_eq!((script.sent().len(), fixture.opened()?), (0, 0), "{name}");
            assert!(!fixture.store().exists(), "{name}");
        }
        Ok(())
    }

    /// A list that counts its GETs.
    struct Counted(Cell<u32>);

    impl RouteList for Counted {
        fn list(&self) -> Result<HttpAnswer, &'static str> {
            self.0.set(self.0.get() + 1);
            List(model_list()).list()
        }
    }

    /// Section 8 row MG20, the registration: another build, route, price, order or label
    /// document is refused before the list is read. Mutations 2026-12-03, each red: the
    /// `registered` call removed; the `label_version` compare removed.
    #[test]
    fn labellers_or_a_label_document_other_than_section_12_4s_are_refused_before_the_list(
    ) -> TestResult {
        type Edit = fn(&mut LabelArgs);
        let cases: [(&str, Edit); 6] = [
            ("slug", |args| {
                args.labellers[0].model = "openai/gpt-4.1-mini-2025-04-15".to_owned();
            }),
            ("route", |args| {
                args.labellers[1].route = "deepseek/deepseek-v4.1-flash-1017".to_owned();
            }),
            ("price", |args| {
                args.labellers[1].output_price_per_mtok = "0.49".to_owned();
            }),
            ("order", |args| args.labellers.reverse()),
            ("one labeller", |args| {
                args.labellers.pop();
            }),
            ("label document", |args| {
                args.label_doc = args.label_doc.with_file_name("other.json");
            }),
        ];
        for (name, edit) in cases {
            let fixture = Fixture::new(&two_docs())?;
            let other = String::from_utf8(COMMITTED.to_vec())?.replace("Item 1, ", "Item 1 ");
            std::fs::write(fixture.root.path().join("other.json"), other)?;
            let list = Counted(Cell::new(0));
            let script = Script::new(vec![ok(OPENAI_SLUG); 4]);
            let mut args = fixture.args("4");
            edit(&mut args);
            let refused = labelled(&args, &script, &list, &Clock::at(NOW)?);
            assert!(
                matches!(&refused, Err(error) if error.code() == "invalid_argument"),
                "{name}: {refused:?}"
            );
            assert_eq!((list.0.get(), script.sent().len()), (0, 0), "{name}");
            assert!(!fixture.store().exists(), "{name}");
        }
        let fixture = Fixture::new(&two_docs()[..1])?;
        let mut args = fixture.args("4");
        args.labellers[0].input_price_per_mtok = "0.4".to_owned();
        let script = Script::new(vec![ok(OPENAI_SLUG), ok(DEEPSEEK_SLUG)]);
        labelled(&args, &script, &List(model_list()), &Clock::at(NOW)?)?;
        assert_eq!(script.sent().len(), 2, "0.4 is the registered 0.40");
        Ok(())
    }

    /// Section 8 row MG22, the cap before each send. The first OpenAI answer costs 6,000
    /// micro-USD, so the second document's OpenAI request (worst case above 6,400 by its output
    /// term alone) would pass 0.013 USD: refused with no attempt row, and the run stops.
    /// Mutation 2026-12-03, the `refusal` check removed from `send`: red (three sends).
    #[test]
    fn a_send_that_would_pass_the_cap_is_refused_with_no_attempt_row_and_the_run_stops(
    ) -> TestResult {
        let fixture = Fixture::new(&two_docs())?;
        let dearer = Ok(HttpAnswer {
            status: 200,
            body: completion(OPENAI_SLUG, ANSWER, 0.006).into_bytes(),
            retry_after_seconds: None,
        });
        let script = Script::new(vec![dearer, ok(DEEPSEEK_SLUG), ok(OPENAI_SLUG)]);
        let done = labelled(
            &fixture.args("0.013"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        assert_eq!(script.sent().len(), 2, "{}", done.envelope);
        assert_eq!(fixture.opened()?, 2);
        assert_eq!(done.envelope["stopped_by"], "cost_cap_reached");
        assert_eq!(done.envelope["requests"]["refused_by_cap"], 1);
        assert_eq!(done.envelope["requests"]["left"], 2);
        assert_eq!(done.exit, 8);
        Ok(())
    }

    /// The worst case has an output term: 4,000 tokens at the output price. Mutation 2026-12-03,
    /// `worst_case` in place of `worst_case_with_output` in `pair`: red.
    #[test]
    fn each_opened_row_states_the_worst_case_with_its_output_term() -> TestResult {
        let fixture = Fixture::new(&two_docs()[..1])?;
        let script = Script::new(vec![ok(OPENAI_SLUG), ok(DEEPSEEK_SLUG)]);
        labelled(
            &fixture.args("4"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        let worst = fixture
            .rows("SELECT MIN(worst_case_micro_usd) FROM attempt_events WHERE event = 'opened'")?;
        assert!(
            worst > 1_920,
            "{worst}: 4,000 tokens at 0.48 USD/Mtok alone are 1,920"
        );
        Ok(())
    }

    /// Section 8 row MG23. Mutation 2026-12-03, the `over` test removed from `pair`: red.
    #[test]
    fn a_state_over_the_ceiling_is_recorded_and_never_sent() -> TestResult {
        let long = format!("Form: 10-K\nL000001\t{}\n", "x".repeat(STATE_CEILING_BYTES));
        let fixture = Fixture::new(&[("0000000003-26-000003", "10-K", long)])?;
        let script = Script::new(vec![]);
        let done = labelled(
            &fixture.args("40"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        assert_eq!((script.sent().len(), fixture.opened()?), (0, 0));
        assert_eq!(done.envelope["requests"]["state_over_context"], 2);
        assert_eq!(done.envelope["exit"]["error_code"], "partial_label");
        assert_eq!(
            fixture
                .rows("SELECT COUNT(*) FROM label_requests WHERE refusal = 'state_over_context'")?,
            2
        );
        Ok(())
    }

    /// One retry after a 429 (its `Retry-After` honoured), a 5xx or a transport failure; none
    /// after a 400. Mutation 2026-12-03, `MAX_ATTEMPTS` 3: red.
    #[test]
    fn a_429_a_5xx_or_a_dropped_call_is_retried_once_and_a_400_never() -> TestResult {
        let fixture = Fixture::new(&two_docs())?;
        let script = Script::new(vec![
            status(429, Some(7)),
            ok(OPENAI_SLUG),
            status(503, None),
            status(503, None),
            Err("timeout"),
            ok(OPENAI_SLUG),
            status(400, None),
        ]);
        let clock = Clock::at(NOW)?;
        let done = labelled(&fixture.args("4"), &script, &List(model_list()), &clock)?;
        assert_eq!(script.sent().len(), 7, "{}", done.envelope);
        let most = "SELECT MAX(sends) FROM (SELECT COUNT(*) AS sends FROM attempt_events
                     WHERE event = 'opened' GROUP BY idempotency_key)";
        assert_eq!(fixture.rows(most)?, 2);
        assert_eq!(done.envelope["requests"]["failed_pairs"], 2);
        assert_eq!(
            clock.waits.borrow().clone(),
            [
                Duration::from_secs(7),
                Duration::from_secs(2),
                Duration::from_secs(2)
            ]
        );
        assert_eq!(done.envelope["exit"]["error_code"], "partial_label");
        Ok(())
    }

    /// Mutation 2026-12-03, one counter for both models (`failed_in_a_row[0]` whatever the
    /// labeller): red, DeepSeek's answers reset it and the run never stops.
    #[test]
    fn three_failed_pairs_in_a_row_from_one_model_stop_the_run() -> TestResult {
        let docs: Vec<(String, String)> = (1..=4)
            .map(|at| {
                (
                    format!("000000000{at}-26-00000{at}"),
                    state(&at.to_string()),
                )
            })
            .collect();
        let borrowed: Vec<(&str, &str, String)> = docs
            .iter()
            .map(|(accession, text)| (accession.as_str(), "10-K", text.clone()))
            .collect();
        let fixture = Fixture::new(&borrowed)?;
        let refused = || status(400, None);
        let script = Script::new(vec![
            refused(),
            ok(DEEPSEEK_SLUG),
            refused(),
            ok(DEEPSEEK_SLUG),
            refused(),
            ok(DEEPSEEK_SLUG),
        ]);
        let done = labelled(
            &fixture.args("4"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        assert_eq!(done.envelope["stopped_by"], "vendor_failing");
        assert_eq!(script.sent().len(), 5);
        assert_eq!(done.envelope["requests"]["left"], 3);
        assert_eq!(FAILED_IN_A_ROW, 3);
        Ok(())
    }

    /// Amended 2026-12-03: failed outcomes count per send, so a 503 and its retry are two.
    /// Mutation 2026-12-03, the counter moved back to one per failed pair: red (a fifth send).
    #[test]
    fn a_failed_send_and_its_retry_count_as_two_of_the_three_that_stop_the_run() -> TestResult {
        let fixture = Fixture::new(&two_docs())?;
        let script = Script::new(vec![
            status(503, None),
            status(503, None),
            ok(DEEPSEEK_SLUG),
            status(503, None),
            ok(OPENAI_SLUG),
        ]);
        let done = labelled(
            &fixture.args("4"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        assert_eq!(done.envelope["stopped_by"], "vendor_failing");
        assert_eq!(script.sent().len(), 4, "{}", done.envelope);
        assert_eq!(done.envelope["requests"]["left"], 1);
        Ok(())
    }

    /// Registered 2026-12-03: no start inside [06:00Z, 09:30Z) and no send in a quiet minute.
    /// Mutations 2026-12-03, each red: `closed_hours` always false; `hold` not called in `send`.
    #[test]
    fn no_run_starts_in_the_closed_hours_and_no_send_is_made_in_a_quiet_minute() -> TestResult {
        let fixture = Fixture::new(&two_docs()[..1])?;
        let script = Script::new(vec![ok(OPENAI_SLUG), ok(DEEPSEEK_SLUG)]);
        let refused = labelled(
            &fixture.args("4"),
            &script,
            &List(model_list()),
            &Clock::at("2026-12-03T07:00:00Z")?,
        );
        assert!(
            matches!(&refused, Err(error) if error.code() == "run_window_closed" && error.exit() == 7),
            "{refused:?}"
        );
        assert!(!fixture.store().exists());
        let clock = Clock::at("2026-12-03T12:59:30Z")?;
        labelled(&fixture.args("4"), &script, &List(model_list()), &clock)?;
        assert_eq!(clock.waits.borrow().clone(), [Duration::from_secs(150)]);
        assert_eq!(script.sent().len(), 2);
        Ok(())
    }

    #[test]
    fn the_quiet_minutes_and_the_closed_hours_are_the_registered_ones() -> TestResult {
        let wait = |text: &str| -> TestResult<Option<u64>> {
            Ok(quiet_wait(text.parse()?).map(|wait| wait.as_secs()))
        };
        assert_eq!(wait("2026-12-03T12:57:59Z")?, None);
        assert_eq!(wait("2026-12-03T12:58:00Z")?, Some(240));
        assert_eq!(wait("2026-12-03T13:01:59Z")?, Some(1));
        assert_eq!(wait("2026-12-03T13:02:00Z")?, None);
        assert_eq!(wait("2026-12-03T13:28:30Z")?, Some(210));
        assert_eq!(wait("2026-12-03T13:32:00Z")?, None);
        let closed = |text: &str| -> TestResult<bool> { Ok(closed_hours(text.parse()?)) };
        assert!(!closed("2026-12-03T05:59:59Z")?);
        assert!(closed("2026-12-03T06:00:00Z")?);
        assert!(closed("2026-12-03T09:29:59Z")?);
        assert!(!closed("2026-12-03T09:30:00Z")?);
        Ok(())
    }

    /// A later run sends nothing a run before it opened an attempt for, answered or not.
    #[test]
    fn a_later_run_does_not_send_a_pair_again() -> TestResult {
        let fixture = Fixture::new(&two_docs()[..1])?;
        let first = Script::new(vec![ok(OPENAI_SLUG), status(400, None)]);
        labelled(
            &fixture.args("4"),
            &first,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        let second = Script::new(vec![]);
        let done = labelled(
            &fixture.args("4"),
            &second,
            &List(model_list()),
            &Clock::at(LATER)?,
        )?;
        assert_eq!(second.sent().len(), 0);
        assert_eq!(done.envelope["requests"]["already_asked"], 2);
        Ok(())
    }

    /// Section 12.4's cap is over the trial store, so a later run reads what an earlier one
    /// spent: here the day and total caps refuse what the run cap alone would allow.
    /// Mutation 2026-12-03, `store.spent` replaced by `Spent::default()` in `run`: red.
    #[test]
    fn a_later_run_is_refused_by_what_an_earlier_run_spent() -> TestResult {
        let fixture = Fixture::new(&two_docs()[..1])?;
        let dearer = Ok(HttpAnswer {
            status: 200,
            body: completion(OPENAI_SLUG, ANSWER, 0.006).into_bytes(),
            retry_after_seconds: None,
        });
        let first = Script::new(vec![dearer, ok(DEEPSEEK_SLUG)]);
        let mut args = fixture.args("0.013");
        args.run_cap_usd = "4".to_owned();
        labelled(&args, &first, &List(model_list()), &Clock::at(NOW)?)?;
        assert_eq!(first.sent().len(), 2);
        states(&args.states, &two_docs())?;
        let second = Script::new(vec![ok(OPENAI_SLUG), ok(DEEPSEEK_SLUG)]);
        let done = labelled(&args, &second, &List(model_list()), &Clock::at(LATER)?)?;
        assert_eq!(second.sent().len(), 0, "{}", done.envelope);
        assert_eq!(done.envelope["stopped_by"], "cost_cap_reached");
        assert_eq!(done.envelope["cost_micro_usd"]["total"], 6_100);
        Ok(())
    }

    /// The worst case of the single request of a one-document run to OpenAI.
    fn first_worst_case(fixture: &Fixture) -> TestResult<i64> {
        let doc = crate::label::LabelDoc::parse(COMMITTED)?;
        let listed = crate::label::listed(model_list().as_bytes(), OPENAI_ROUTE)?;
        let model = crate::model::ModelId::parse(OPENAI_SLUG)?;
        let text = std::fs::read_to_string(
            fixture
                .root
                .path()
                .join("states")
                .join("0000000001-26-000001.state.txt"),
        )?;
        let request = crate::label::build(&doc, &model, &listed, (400_000, 1_600_000), &text)?;
        Ok(crate::cap::worst_case_with_output(
            request.bytes.len(),
            400_000,
            crate::label::MAX_OUTPUT_TOKENS,
            1_600_000,
        ))
    }

    /// The boundary of `cost_estimate_broken`: a cost equal to the worst case does not stop the
    /// run and one micro-USD more does. Mutation 2026-12-03, `cost > worst + 1`: red.
    #[test]
    fn a_cost_equal_to_the_worst_case_runs_on_and_one_micro_usd_more_stops() -> TestResult {
        for (extra, stopped) in [(0, Value::Null), (1, json!("cost_estimate_broken"))] {
            let fixture = Fixture::new(&two_docs()[..1])?;
            let worst = first_worst_case(&fixture)?;
            let cost = format!("0.{:06}", worst + extra);
            let body = format!(
                r#"{{"model":"{OPENAI_SLUG}","usage":{{"cost":{cost}}},"choices":[{{"message":{{"role":"assistant","content":{}}}}}]}}"#,
                Value::String(ANSWER.to_owned())
            );
            let script = Script::new(vec![
                Ok(HttpAnswer {
                    status: 200,
                    body: body.into_bytes(),
                    retry_after_seconds: None,
                }),
                ok(DEEPSEEK_SLUG),
            ]);
            let done = labelled(
                &fixture.args("4"),
                &script,
                &List(model_list()),
                &Clock::at(NOW)?,
            )?;
            assert_eq!(done.envelope["stopped_by"], stopped, "{extra}: {worst}");
        }
        Ok(())
    }

    /// A vendor cost above the worst case stops the run, as in the shadow (section 3.5).
    #[test]
    fn a_cost_above_the_worst_case_stops_the_run() -> TestResult {
        let fixture = Fixture::new(&two_docs())?;
        let dear = Ok(HttpAnswer {
            status: 200,
            body: completion(OPENAI_SLUG, ANSWER, 1.0).into_bytes(),
            retry_after_seconds: None,
        });
        let script = Script::new(vec![dear]);
        let done = labelled(
            &fixture.args("4"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        assert_eq!(script.sent().len(), 1);
        assert_eq!(done.envelope["stopped_by"], "cost_estimate_broken");
        assert_eq!(done.exit, 8);
        Ok(())
    }

    /// Section 8 row MG22: the label run's door refuses the production store's version.
    #[test]
    fn a_label_run_against_a_gate_store_is_refused_with_no_row() -> TestResult {
        let fixture = Fixture::new(&two_docs())?;
        drop(Store::open(&fixture.store())?);
        let script = Script::new(vec![ok(OPENAI_SLUG)]);
        let refused = labelled(
            &fixture.args("4"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        );
        assert!(
            matches!(&refused, Err(error) if error.code() == "input_schema_mismatch"),
            "{refused:?}"
        );
        assert_eq!((script.sent().len(), fixture.opened()?), (0, 0));
        Ok(())
    }

    /// An answer that names a line the state lacks is exported unusable, with its reason.
    #[test]
    fn an_answer_naming_an_unknown_line_is_exported_unusable() -> TestResult {
        let fixture = Fixture::new(&two_docs()[..1])?;
        let wrong = ANSWER.replace("L000004", "L000009");
        let script = Script::new(vec![
            Ok(HttpAnswer {
                status: 200,
                body: completion(OPENAI_SLUG, &wrong, COST_USD).into_bytes(),
                retry_after_seconds: None,
            }),
            ok(DEEPSEEK_SLUG),
        ]);
        labelled(
            &fixture.args("4"),
            &script,
            &List(model_list()),
            &Clock::at(NOW)?,
        )?;
        let exported = export(&fixture.store())?;
        assert_eq!(exported["pairs"][0]["usable"], false);
        assert_eq!(exported["pairs"][0]["unusable"], "unknown_line");
        assert_eq!(exported["pairs"][1]["usable"], true);
        Ok(())
    }
}
