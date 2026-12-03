//! Step 15b's label request, `generate` of `docs/design/architecture.md` section 3.5: the label
//! document, the route check against the public model list, the request bytes and the usability
//! check of an answer. The document's rules are section 12.4, "Step 15b's trial".

use std::collections::HashMap;

use canon::digest::{label_version, model_request, ModelRequestFields};
use canon::FileDigest;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::cap::per_mtok_of_token_price;
use crate::model::ModelId;

pub const KIND_GENERATE: &str = "generate";
/// The body's layout, `max_tokens`, temperature and the state ceiling, as one token in the key.
pub const LABEL_FORMAT: &str = "modelgate.label/1";
/// A state over this is `state_over_context` and nothing is sent (section 12.4, row `state`).
pub const STATE_CEILING_BYTES: usize = 2_800_000;
pub const MAX_OUTPUT_TOKENS: u32 = 4_000;
const TEMPERATURE: u32 = 0;
const SCHEMA_NAME: &str = "section_label";
/// A line of the state: `L`, six digits, a tab, the text (`filingvault sections label-states`).
const LINE_PREFIX: char = 'L';
const LINE_DIGITS: usize = 6;
const LINE_SEPARATOR: char = '\t';
/// The `supported_parameters` member that makes the run send `reasoning: {enabled: false}`.
const REASONING: &str = "reasoning";
/// JSON-schema types a label answer may not hold: a model is never asked for a quantity (MG8).
const NUMBER_TYPES: [&str; 2] = ["number", "integer"];
const MICROS_PER_UNIT: i64 = 1_000_000;

/// One labeller of section 12.4's model table, registered 2026-12-03.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegisteredLabeller {
    pub model: &'static str,
    pub route: &'static str,
    pub input_price_per_mtok: &'static str,
    pub output_price_per_mtok: &'static str,
}

/// The labellers in the registered order; a label run takes no other (section 8 row MG20).
pub const REGISTERED_LABELLERS: [RegisteredLabeller; 2] = [
    RegisteredLabeller {
        model: "openai/gpt-4.1-mini-2025-04-14",
        route: "openai/gpt-4.1-mini",
        input_price_per_mtok: "0.40",
        output_price_per_mtok: "1.60",
    },
    RegisteredLabeller {
        model: "deepseek/deepseek-v4.1-flash-20260910",
        route: "deepseek/deepseek-v4.1-flash",
        input_price_per_mtok: "0.0505",
        output_price_per_mtok: "0.48",
    },
];
/// Section 12.4, row `prompt`: the `label_version` of `labels/section-label-1.json`.
pub const REGISTERED_LABEL_VERSION: &str =
    "34caf21c5db85bdf4b7a4f3bfff8e89a2707461cc11ff6018b297287ecef070d";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LabelError {
    #[error("the label document is not JSON of name, instructions and schema: {0}")]
    Shape(String),
    #[error("the label document's {0} is empty")]
    Empty(&'static str),
    #[error("the label document's schema is not a JSON object")]
    SchemaNotObject,
    #[error("the label document's schema holds the type `{0}`: no label is a number")]
    NumberType(String),
    #[error("the label document has no digest: {0}")]
    Digest(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelFile {
    name: String,
    instructions: String,
    schema: Value,
}

/// A committed label document, `services/modelgate/labels/*.json`, and its digests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelDoc {
    name: String,
    instructions: String,
    schema: Value,
    /// The schema as sent, which is also what the version hashes.
    schema_text: String,
    version: String,
    file_sha256: String,
}

fn holds_a_number_type(value: &Value) -> Option<String> {
    match value {
        Value::Object(members) => members.iter().find_map(|(key, member)| {
            let named = |text: &str| NUMBER_TYPES.contains(&text).then(|| text.to_owned());
            let typed = match (key.as_str(), member) {
                ("type", Value::String(text)) => named(text),
                ("type", Value::Array(types)) => {
                    types.iter().filter_map(Value::as_str).find_map(named)
                }
                _ => None,
            };
            typed.or_else(|| holds_a_number_type(member))
        }),
        Value::Array(members) => members.iter().find_map(holds_a_number_type),
        _ => None,
    }
}

impl LabelDoc {
    pub fn parse(bytes: &[u8]) -> Result<Self, LabelError> {
        let file: LabelFile =
            serde_json::from_slice(bytes).map_err(|why| LabelError::Shape(why.to_string()))?;
        if file.name.is_empty() {
            return Err(LabelError::Empty("name"));
        }
        if file.instructions.is_empty() {
            return Err(LabelError::Empty("instructions"));
        }
        if !file.schema.is_object() {
            return Err(LabelError::SchemaNotObject);
        }
        if let Some(found) = holds_a_number_type(&file.schema) {
            return Err(LabelError::NumberType(found));
        }
        let schema_text = file.schema.to_string();
        let version = label_version(&file.name, &file.instructions, &schema_text)
            .map_err(|why| LabelError::Digest(why.to_string()))?
            .hex()
            .to_owned();
        Ok(Self {
            name: file.name,
            instructions: file.instructions,
            schema: file.schema,
            schema_text,
            version,
            file_sha256: FileDigest::of(bytes).hex().to_owned(),
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    #[must_use]
    pub fn file_sha256(&self) -> &str {
        &self.file_sha256
    }
}

/// What the model list states of one route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub route: String,
    pub slug: String,
    pub input_micro_usd_per_mtok: i64,
    pub output_micro_usd_per_mtok: i64,
    pub reasoning: bool,
}

/// Why a route is refused before any row or socket: section 5.1 `model_route_mismatch`, except
/// a list that does not read, which is `input_unparseable`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    #[error("the model list is not JSON with a `data` array: {0}")]
    ListUnreadable(String),
    #[error("the model list names no route `{0}`")]
    Missing(String),
    #[error("route `{route}`'s listed {what} does not read: {why}")]
    Unreadable {
        route: String,
        what: &'static str,
        why: String,
    },
    #[error("route `{route}` is listed with canonical_slug `{listed}`, not --model `{given}`")]
    SlugDiffers {
        route: String,
        listed: String,
        given: String,
    },
    #[error("route `{route}`'s listed {which} price is {listed} micro-USD per Mtok, above the {given} the cap is given")]
    PriceAbove {
        route: String,
        which: &'static str,
        listed: i64,
        given: i64,
    },
}

impl RouteError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::ListUnreadable(_) | Self::Unreadable { .. } => "input_unparseable",
            _ => "model_route_mismatch",
        }
    }
}

/// The route's entry in the list's bytes.
pub fn listed(body: &[u8], route: &str) -> Result<Listed, RouteError> {
    let parsed: Value =
        serde_json::from_slice(body).map_err(|why| RouteError::ListUnreadable(why.to_string()))?;
    let entries = parsed["data"]
        .as_array()
        .ok_or_else(|| RouteError::ListUnreadable("no `data` array".to_owned()))?;
    let entry = entries
        .iter()
        .find(|entry| entry["id"].as_str() == Some(route))
        .ok_or_else(|| RouteError::Missing(route.to_owned()))?;
    let unreadable = |what: &'static str, why: String| RouteError::Unreadable {
        route: route.to_owned(),
        what,
        why,
    };
    let slug = entry["canonical_slug"]
        .as_str()
        .ok_or_else(|| unreadable("canonical_slug", "absent".to_owned()))?;
    let price = |what: &'static str, key: &str| {
        let text = entry["pricing"][key]
            .as_str()
            .ok_or_else(|| unreadable(what, "absent".to_owned()))?;
        per_mtok_of_token_price(text).map_err(|why| unreadable(what, why.to_string()))
    };
    let reasoning = entry["supported_parameters"]
        .as_array()
        .is_some_and(|names| names.iter().any(|name| name.as_str() == Some(REASONING)));
    Ok(Listed {
        route: route.to_owned(),
        slug: slug.to_owned(),
        input_micro_usd_per_mtok: price("input", "prompt")?,
        output_micro_usd_per_mtok: price("output", "completion")?,
        reasoning,
    })
}

/// Section 8 row MG20: the route serves the build named, at no more than the prices the cap reads.
pub fn check_route(
    listed: &Listed,
    model: &ModelId,
    input_price: i64,
    output_price: i64,
) -> Result<(), RouteError> {
    if listed.slug != model.as_str() {
        return Err(RouteError::SlugDiffers {
            route: listed.route.clone(),
            listed: listed.slug.clone(),
            given: model.as_str().to_owned(),
        });
    }
    for (which, listed_price, given) in [
        ("input", listed.input_micro_usd_per_mtok, input_price),
        ("output", listed.output_micro_usd_per_mtok, output_price),
    ] {
        if listed_price > given {
            return Err(RouteError::PriceAbove {
                route: listed.route.clone(),
                which,
                listed: listed_price,
                given,
            });
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelRequest {
    pub bytes: Vec<u8>,
    pub request_sha256: String,
    pub state_digest: String,
    pub idempotency_key: String,
}

/// The state cannot enter a canonical form; no state a renderer writes can cause it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the label request has no idempotency key: {0}")]
pub struct LabelRequestError(String);

/// Micro-USD as a JSON number of USD, `50_500` as `0.0505`.
fn usd_number(micros: i64) -> Result<Value, LabelRequestError> {
    let text = format!(
        "{}.{:06}",
        micros / MICROS_PER_UNIT,
        micros % MICROS_PER_UNIT
    );
    serde_json::from_str(&text).map_err(|why| LabelRequestError(why.to_string()))
}

/// The chat-completions body: system = the instructions, user = the state, strict JSON schema,
/// temperature 0, at most [`MAX_OUTPUT_TOKENS`], and `reasoning` off only where the route lists it.
/// `provider` routes only to a provider that takes every parameter sent and charges at most
/// `max_price`, micro-USD per Mtok of input and output (section 12.4, row `models`).
pub fn build(
    doc: &LabelDoc,
    model: &ModelId,
    listed: &Listed,
    max_price: (i64, i64),
    state: &str,
) -> Result<LabelRequest, LabelRequestError> {
    let mut body = json!({
        "model": listed.route,
        "messages": [
            {"role": "system", "content": doc.instructions},
            {"role": "user", "content": state},
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": {"name": SCHEMA_NAME, "strict": true, "schema": doc.schema},
        },
        "temperature": TEMPERATURE,
        "max_tokens": MAX_OUTPUT_TOKENS,
        "provider": {
            "require_parameters": true,
            "max_price": {"prompt": usd_number(max_price.0)?, "completion": usd_number(max_price.1)?},
        },
    });
    if listed.reasoning {
        body["reasoning"] = json!({"enabled": false});
    }
    let bytes = body.to_string().into_bytes();
    let state_digest = FileDigest::of(state.as_bytes()).hex().to_owned();
    let idempotency_key = model_request(&ModelRequestFields {
        kind: KIND_GENERATE,
        request_format: LABEL_FORMAT,
        question_version: doc.version(),
        state_digest: &state_digest,
        model: model.as_str(),
        repeat_index: 0,
    })
    .map_err(|why| LabelRequestError(why.to_string()))?
    .hex()
    .to_owned();
    Ok(LabelRequest {
        request_sha256: FileDigest::of(&bytes).hex().to_owned(),
        bytes,
        state_digest,
        idempotency_key,
    })
}

/// The answer the schema asks for. Every member is required; `null` is an absent line.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub section_present: bool,
    pub start_line: Option<String>,
    pub start_words: Option<String>,
    pub end_line: Option<String>,
    pub pointer_only: bool,
}

/// Why an answer is not a usable label (section 12.4, row `answer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    /// Not one JSON object of exactly the five members.
    NotTheSchema,
    /// A start, words or an end, or `pointer_only`, given with `section_present` false.
    SpanWithoutSection,
    /// `section_present` true and no start line or no words.
    NoStart,
    UnknownLine,
    EndNotAfterStart,
    WordsNotOnLine,
}

impl Unusable {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotTheSchema => "not_the_schema",
            Self::SpanWithoutSection => "span_without_section",
            Self::NoStart => "no_start",
            Self::UnknownLine => "unknown_line",
            Self::EndNotAfterStart => "end_not_after_start",
            Self::WordsNotOnLine => "words_not_on_line",
        }
    }
}

/// The state's lines by id, and each id's position. A line not of the id form is skipped.
#[must_use]
pub fn state_lines(state: &str) -> HashMap<&str, (usize, &str)> {
    state
        .lines()
        .filter_map(|line| {
            let (id, text) = line.split_once(LINE_SEPARATOR)?;
            let digits = id.strip_prefix(LINE_PREFIX)?;
            let shaped =
                digits.len() == LINE_DIGITS && digits.bytes().all(|byte| byte.is_ascii_digit());
            let position = digits.parse::<usize>().ok().filter(|_| shaped)?;
            Some((id, (position, text)))
        })
        .collect()
}

fn normalised(text: &str) -> String {
    text.split_whitespace().collect::<Vec<&str>>().join(" ")
}

/// The usability check of section 12.4: the ids exist, the end is after the start, and the words
/// are a whitespace-normalised prefix of the start line. Run on the bytes stored, when read.
pub fn usable(content: &str, state: &str) -> Result<Answer, Unusable> {
    let answer: Answer = serde_json::from_str(content).map_err(|_| Unusable::NotTheSchema)?;
    if !answer.section_present {
        let empty = answer.start_line.is_none()
            && answer.start_words.is_none()
            && answer.end_line.is_none()
            && !answer.pointer_only;
        return if empty {
            Ok(answer)
        } else {
            Err(Unusable::SpanWithoutSection)
        };
    }
    let (Some(start), Some(words)) = (&answer.start_line, &answer.start_words) else {
        return Err(Unusable::NoStart);
    };
    let lines = state_lines(state);
    let (start_at, start_text) = *lines.get(start.as_str()).ok_or(Unusable::UnknownLine)?;
    if let Some(end) = &answer.end_line {
        let (end_at, _) = *lines.get(end.as_str()).ok_or(Unusable::UnknownLine)?;
        if end_at <= start_at {
            return Err(Unusable::EndNotAfterStart);
        }
    }
    let words = normalised(words);
    if words.is_empty() || !normalised(start_text).starts_with(&words) {
        return Err(Unusable::WordsNotOnLine);
    }
    Ok(answer)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{
        build, check_route, listed, usable, LabelDoc, LabelError, Listed, RouteError, Unusable,
        MAX_OUTPUT_TOKENS, REGISTERED_LABELLERS, REGISTERED_LABEL_VERSION,
    };
    use crate::model::ModelId;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    pub(crate) const COMMITTED: &[u8] = include_bytes!("../labels/section-label-1.json");
    pub(crate) const OPENAI_ROUTE: &str = "openai/gpt-4.1-mini";
    pub(crate) const OPENAI_SLUG: &str = "openai/gpt-4.1-mini-2025-04-14";
    pub(crate) const DEEPSEEK_ROUTE: &str = "deepseek/deepseek-v4.1-flash";
    pub(crate) const DEEPSEEK_SLUG: &str = "deepseek/deepseek-v4.1-flash-20260910";

    /// The two entries in the shape of the list of 2026-12-03, trimmed to what is read.
    pub(crate) fn model_list() -> String {
        serde_json::json!({"data": [
            {"id": OPENAI_ROUTE, "canonical_slug": OPENAI_SLUG,
             "pricing": {"prompt": "0.0000004", "completion": "0.0000016"},
             "supported_parameters": ["max_tokens", "response_format", "structured_outputs"]},
            {"id": DEEPSEEK_ROUTE, "canonical_slug": DEEPSEEK_SLUG,
             "pricing": {"prompt": "0.0000000505", "completion": "0.00000048"},
             "supported_parameters": ["reasoning", "response_format", "structured_outputs"]},
        ]})
        .to_string()
    }

    /// DeepSeek's registered prices, micro-USD per Mtok.
    const PRICES: (i64, i64) = (50_500, 480_000);

    const STATE: &str = "Form: 10-K\nL000001\tPART I\nL000002\tItem 1.  Business\n\
                         L000003\tWe make things.\nL000004\tItem 1A. Risk Factors\n";

    #[test]
    fn the_committed_label_document_parses_and_holds_no_number_type() -> TestResult {
        let doc = LabelDoc::parse(COMMITTED)?;
        assert_eq!(doc.name(), "section-label/1");
        let numbered = String::from_utf8(COMMITTED.to_vec())?.replace("\"boolean\"", "\"integer\"");
        assert!(matches!(
            LabelDoc::parse(numbered.as_bytes()),
            Err(LabelError::NumberType(_))
        ));
        let typed_list = String::from_utf8(COMMITTED.to_vec())?
            .replace("[\n          \"string\",", "[\n          \"number\",");
        assert!(matches!(
            LabelDoc::parse(typed_list.as_bytes()),
            Err(LabelError::NumberType(_))
        ));
        let extra = String::from_utf8(COMMITTED.to_vec())?
            .replace("\"name\":", "\"threshold\": 1,\n  \"name\":");
        assert!(matches!(
            LabelDoc::parse(extra.as_bytes()),
            Err(LabelError::Shape(_))
        ));
        Ok(())
    }

    /// Section 12.4, row `prompt`: the committed file's digests are the registered ones, so the
    /// file moves only with that row.
    #[test]
    fn the_committed_label_documents_digests_are_the_registered_ones() -> TestResult {
        let doc = LabelDoc::parse(COMMITTED)?;
        let design = include_str!("../../../docs/design/architecture.md");
        let registered = format!(
            "file sha256 `{}`, `label_version` `{}`",
            doc.file_sha256(),
            doc.version()
        );
        assert!(design.contains(&registered), "{registered}");
        assert_eq!(doc.version(), REGISTERED_LABEL_VERSION);
        for labeller in REGISTERED_LABELLERS {
            let row = format!("| `{}` | `{}` |", labeller.route, labeller.model);
            let prices = format!(
                "| {} / {} |",
                labeller.input_price_per_mtok, labeller.output_price_per_mtok
            );
            assert!(design.contains(&row), "{row}");
            assert!(design.contains(&prices), "{prices}");
        }
        Ok(())
    }

    /// The version moves with each of its three inputs and not with the file's spacing.
    #[test]
    fn the_label_version_moves_with_the_name_the_instructions_and_the_schema() -> TestResult {
        let text = String::from_utf8(COMMITTED.to_vec())?;
        let base = LabelDoc::parse(COMMITTED)?;
        for edited in [
            text.replace("section-label/1", "section-label/2"),
            text.replace("Item 1, ", "Item 1 "),
            text.replace("copied exactly.\"", "copied.\""),
        ] {
            assert_ne!(
                LabelDoc::parse(edited.as_bytes())?.version(),
                base.version()
            );
        }
        let respaced = text.replace("\n  ", "\n    ");
        let same = LabelDoc::parse(respaced.as_bytes())?;
        assert_eq!(same.version(), base.version());
        assert_ne!(same.file_sha256(), base.file_sha256());
        Ok(())
    }

    fn openai() -> Result<Listed, RouteError> {
        listed(model_list().as_bytes(), OPENAI_ROUTE)
    }

    /// Section 8 row MG20, the comparison. Mutation 2026-12-03, `check_route` returning `Ok`
    /// at once: red.
    #[test]
    fn a_route_is_refused_for_another_slug_a_higher_price_or_no_entry() -> TestResult {
        let route = openai()?;
        assert_eq!(
            (
                route.input_micro_usd_per_mtok,
                route.output_micro_usd_per_mtok
            ),
            (400_000, 1_600_000)
        );
        let model = ModelId::parse(OPENAI_SLUG)?;
        assert_eq!(check_route(&route, &model, 400_000, 1_600_000), Ok(()));
        let other = ModelId::parse("openai/gpt-4.1-mini-2025-04-15")?;
        assert!(matches!(
            check_route(&route, &other, 400_000, 1_600_000),
            Err(RouteError::SlugDiffers { .. })
        ));
        for (input, output, which) in [
            (399_999, 1_600_000, "input"),
            (400_000, 1_599_999, "output"),
        ] {
            assert!(matches!(
                check_route(&route, &model, input, output),
                Err(RouteError::PriceAbove { which: found, .. }) if found == which
            ));
        }
        let missing = listed(model_list().as_bytes(), "openai/gpt-4.1");
        assert!(matches!(missing, Err(RouteError::Missing(_))));
        assert_eq!(
            missing.map_err(|why| why.code()).err(),
            Some("model_route_mismatch")
        );
        Ok(())
    }

    /// The route is the body's `model`; the slug is in the key. `reasoning` is sent only for a
    /// route that lists it. Mutation 2026-12-03, `reasoning` sent whatever the list says: red.
    #[test]
    fn the_body_names_the_route_and_disables_reasoning_only_where_it_is_listed() -> TestResult {
        let doc = LabelDoc::parse(COMMITTED)?;
        let deepseek = listed(model_list().as_bytes(), super::tests::DEEPSEEK_ROUTE)?;
        let built = |listed: &Listed,
                     slug: &str|
         -> Result<serde_json::Value, Box<dyn std::error::Error>> {
            let request = build(&doc, &ModelId::parse(slug)?, listed, PRICES, STATE)?;
            Ok(serde_json::from_slice(&request.bytes)?)
        };
        let openai_body = built(&openai()?, OPENAI_SLUG)?;
        let deepseek_body = built(&deepseek, DEEPSEEK_SLUG)?;
        assert_eq!(openai_body["model"], OPENAI_ROUTE);
        assert_eq!(openai_body["messages"][1]["content"], STATE);
        assert_eq!(openai_body["temperature"], 0);
        assert_eq!(openai_body["max_tokens"], MAX_OUTPUT_TOKENS);
        assert_eq!(
            openai_body["response_format"]["json_schema"]["strict"],
            true
        );
        assert!(openai_body.get("reasoning").is_none());
        assert_eq!(deepseek_body["reasoning"]["enabled"], false);
        assert_eq!(
            deepseek_body["provider"],
            serde_json::json!({"require_parameters": true,
                               "max_price": {"prompt": 0.0505, "completion": 0.48}})
        );
        let one = build(
            &doc,
            &ModelId::parse(OPENAI_SLUG)?,
            &openai()?,
            PRICES,
            STATE,
        )?;
        let two = build(
            &doc,
            &ModelId::parse(DEEPSEEK_SLUG)?,
            &deepseek,
            PRICES,
            STATE,
        )?;
        assert_ne!(one.idempotency_key, two.idempotency_key);
        assert_eq!(one.state_digest, two.state_digest);
        Ok(())
    }

    /// Section 8 row MG21. Mutations 2026-12-03, each red: the `end_at <= start_at` test removed;
    /// the words compared without normalising whitespace; an unknown end id accepted.
    #[test]
    fn an_answer_is_usable_only_when_its_ids_exist_its_end_follows_and_its_words_are_on_the_line() {
        let answer = |start: &str, words: &str, end: &str| {
            format!(
                r#"{{"section_present":true,"start_line":{start},"start_words":{words},"end_line":{end},"pointer_only":false}}"#
            )
        };
        let verdict = |content: String| usable(&content, STATE).map(|_| ()).map_err(Unusable::name);
        assert_eq!(
            verdict(answer("\"L000002\"", "\"Item 1. Business\"", "\"L000004\"")),
            Ok(())
        );
        assert_eq!(
            verdict(answer("\"L000002\"", "\"Item 1.\"", "null")),
            Ok(())
        );
        assert_eq!(
            verdict(answer("\"L000009\"", "\"Item 1.\"", "null")),
            Err("unknown_line")
        );
        assert_eq!(
            verdict(answer("\"L000002\"", "\"Item 1.\"", "\"L000099\"")),
            Err("unknown_line")
        );
        assert_eq!(
            verdict(answer("\"L000002\"", "\"Item 1.\"", "\"L000002\"")),
            Err("end_not_after_start")
        );
        assert_eq!(
            verdict(answer("\"L000002\"", "\"Item 7.\"", "null")),
            Err("words_not_on_line")
        );
        assert_eq!(
            verdict(answer("\"L000002\"", "\"\"", "null")),
            Err("words_not_on_line")
        );
        assert_eq!(verdict(answer("null", "null", "null")), Err("no_start"));
        let absent = r#"{"section_present":false,"start_line":null,"start_words":null,"end_line":null,"pointer_only":false}"#;
        assert_eq!(verdict(absent.to_owned()), Ok(()));
        assert_eq!(
            verdict(absent.replace("\"pointer_only\":false", "\"pointer_only\":true")),
            Err("span_without_section")
        );
        assert_eq!(verdict("not json".to_owned()), Err("not_the_schema"));
        assert_eq!(
            verdict(absent.replace('}', ",\"confidence\":\"high\"}")),
            Err("not_the_schema")
        );
    }
}
