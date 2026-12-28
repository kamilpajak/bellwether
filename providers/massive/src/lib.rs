//! What is true of Massive's host for its one caller, `marketvault` (architecture.md section
//! 13.6): where it serves, how fast it may be asked, how its key travels, and how a grouped-daily
//! answer reads. It holds no store, no session rule, no row floor and no body limit, and declares
//! no HTTP dependency.

use std::time::Duration;

use chrono::NaiveDate;
use serde_json::Value;
use vendor_wire::request::{HeaderName, HeaderValue};
use vendor_wire::wire::{RawResponse, Timeouts, TransportError, TransportKind, TransportProfile};
use vendor_wire::{CredentialRef, RequestBudget};

/// The host every item here is a fact of; the pace's per-host bucket is keyed on it.
pub const HOST: &str = "api.massive.com";
/// The credential a run holds; its value is [`authorization`]'s, and a request carries the NAME.
pub const KEY_CREDENTIAL: &str = "massive_key";
/// Names the project and no person: the probes' rule (section 10, the Massive probe).
pub const USER_AGENT: &str = "bellwether-marketvault";
/// 13 s: the Basic plan allows 5 requests a minute, and both probes kept this pace (section 13.4).
pub const INTERVAL: Duration = Duration::from_secs(13);
/// Every timeout, as one value. Assumed, not measured: no probe timed an answer.
const VENDOR_PATIENCE: Duration = Duration::from_secs(30);
const AUTHORIZATION: &str = "Authorization";
const BEARER: &str = "Bearer ";
const ROBOTS_PATH: &str = "/robots.txt";
const GROUPED_DAILY_PATH: &str = "/v2/aggs/grouped/locale/us/market/stocks";
const DAY: &str = "%Y-%m-%d";
/// The member of a usable body that holds its rows (section 13.2, measured 2026-12-28).
const RESULTS: &str = "results";
/// The member of a body that says how the vendor read the request (the same measurement).
const STATUS: &str = "status";
const STATUS_OK: &str = "OK";
const NOT_AUTHORIZED: &str = "NOT_AUTHORIZED";
const ADJUSTED: &str = "adjusted";
const OK: u16 = 200;
const FORBIDDEN: u16 = 403;
const REQUEST_TIMEOUT: u16 = 408;
const TOO_MANY_REQUESTS: u16 = 429;
const SERVER_ERRORS: std::ops::RangeInclusive<u16> = 500..=599;

/// The host's transport: paced per host and not per IP, since the vendor counts requests per key.
/// The body limit is the caller's.
#[must_use]
pub fn transport(body_limit: u64) -> TransportProfile {
    TransportProfile {
        user_agent: HeaderValue::Literal(USER_AGENT.to_owned()),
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
        budget: RequestBudget {
            min_interval: None,
            per_host: Some(INTERVAL),
        },
    }
}

/// The value held under [`KEY_CREDENTIAL`]: `Wire` sends a credential's value as the whole header.
#[must_use]
pub fn authorization(key: &str) -> String {
    format!("{BEARER}{key}")
}

/// The header a keyed request names: the credential by name, never its value.
#[must_use]
pub fn authorization_header() -> (HeaderName, HeaderValue) {
    (
        HeaderName::new(AUTHORIZATION),
        HeaderValue::FromCredential(CredentialRef::new(KEY_CREDENTIAL)),
    )
}

#[must_use]
pub fn robots_url() -> String {
    format!("https://{HOST}{ROBOTS_PATH}")
}

/// One session of the whole market. Both parameters are the caller's choice (section 13.3).
#[must_use]
pub fn grouped_daily_url(day: NaiveDate, adjusted: bool, include_otc: bool) -> String {
    format!(
        "https://{HOST}{GROUPED_DAILY_PATH}/{}?adjusted={adjusted}&include_otc={include_otc}",
        day.format(DAY)
    )
}

/// How an answer reads before its body is parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status<'a> {
    /// A 200, with the body [`grouped_daily`] reads.
    Body(&'a [u8]),
    /// A body over the caller's limit, whatever its status.
    OverLimit,
    /// 408, 429, a 5xx, a timeout or a transport error.
    Transient,
    /// A 403 whose body is a JSON object with `status` exactly `NOT_AUTHORIZED`: the session is
    /// not served to this key (section 10, Q7).
    NotAuthorized,
    /// Every other status: 401 and any other 403 among them, and a 2xx that is not 200.
    Refused,
}

fn says_not_authorized(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .is_ok_and(|read| read.get(STATUS).and_then(Value::as_str) == Some(NOT_AUTHORIZED))
}

#[must_use]
pub fn status_of(answer: &Result<RawResponse, TransportError>) -> Status<'_> {
    let response = match answer {
        Ok(response) => response,
        Err(failed) if failed.kind() == TransportKind::BodyOverLimit => return Status::OverLimit,
        Err(_) => return Status::Transient,
    };
    match response.status() {
        OK => Status::Body(response.body()),
        REQUEST_TIMEOUT | TOO_MANY_REQUESTS => Status::Transient,
        status if SERVER_ERRORS.contains(&status) => Status::Transient,
        FORBIDDEN if says_not_authorized(response.body()) => Status::NotAuthorized,
        _ => Status::Refused,
    }
}

/// Why a 200 body is no grouped-daily answer: a closed list, never a text from the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Malformed {
    NotJson,
    NotAnObject,
    ResultsNoArray,
}

impl Malformed {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NotJson => "not_json",
            Self::NotAnObject => "not_an_object",
            Self::ResultsNoArray => "results_no_array",
        }
    }
}

/// What a body with a `results` array holds and states of itself. No row is read and no stated
/// count: the rows are counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rows {
    /// The length of `results`.
    pub count: usize,
    /// The `adjusted` member; `None` when it is absent or no boolean.
    pub adjusted: Option<bool>,
    /// The `status` member is exactly `OK`.
    pub status_ok: bool,
}

/// A 200 body, read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grouped {
    Rows(Rows),
    /// An object with no `results` member: never "zero rows".
    ResultsAbsent,
    Unparseable(Malformed),
}

#[must_use]
pub fn grouped_daily(body: &[u8]) -> Grouped {
    let Ok(read) = serde_json::from_slice::<Value>(body) else {
        return Grouped::Unparseable(Malformed::NotJson);
    };
    let Some(members) = read.as_object() else {
        return Grouped::Unparseable(Malformed::NotAnObject);
    };
    match members.get(RESULTS) {
        None => Grouped::ResultsAbsent,
        Some(Value::Array(rows)) => Grouped::Rows(Rows {
            count: rows.len(),
            adjusted: members.get(ADJUSTED).and_then(Value::as_bool),
            status_ok: members.get(STATUS).and_then(Value::as_str) == Some(STATUS_OK),
        }),
        Some(_) => Grouped::Unparseable(Malformed::ResultsNoArray),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;
    use pit::ObservationTime;
    use vendor_wire::AttemptId;

    const THREE_ROWS: &[u8] = include_bytes!("../tests/fixtures/grouped_daily.3rows.json");
    const NOT_SERVED: &[u8] = include_bytes!("../tests/fixtures/not_authorized.json");
    const A_BODY_LIMIT: u64 = 4_096;
    const A_KEY: &str = "zz-made-up-key";

    fn at() -> ObservationTime {
        ObservationTime::new(DateTime::UNIX_EPOCH)
    }

    fn answered(status: u16, body: &[u8]) -> Result<RawResponse, TransportError> {
        Ok(RawResponse::new(
            AttemptId::recorded("a"),
            status,
            body.to_vec(),
            at(),
            at(),
        ))
    }

    fn failed() -> TransportError {
        TransportError::new(AttemptId::recorded("a"), at(), at(), "stub".to_owned())
    }

    /// Section 13.3's request. Mutations 2026-12-28, each red here: `include_otc` written from
    /// `adjusted`; the day formatted `%Y%m%d`.
    #[test]
    fn the_grouped_daily_url_names_the_host_the_session_and_both_parameters() {
        let day = NaiveDate::from_ymd_opt(2025, 1, 15).unwrap_or_default();
        assert_eq!(
            (
                grouped_daily_url(day, false, false),
                grouped_daily_url(day, true, false),
                grouped_daily_url(day, false, true),
                robots_url()
            ),
            (
                "https://api.massive.com/v2/aggs/grouped/locale/us/market/stocks/2025-01-15?adjusted=false&include_otc=false".to_owned(),
                "https://api.massive.com/v2/aggs/grouped/locale/us/market/stocks/2025-01-15?adjusted=true&include_otc=false".to_owned(),
                "https://api.massive.com/v2/aggs/grouped/locale/us/market/stocks/2025-01-15?adjusted=false&include_otc=true".to_owned(),
                "https://api.massive.com/robots.txt".to_owned()
            )
        );
    }

    /// Section 13.4's pace row. Mutations 2026-12-28, each red here: `INTERVAL` 12 s; the
    /// interval stated per IP; the body limit a constant of this crate.
    #[test]
    fn the_profile_paces_the_host_at_13_seconds_states_no_per_ip_interval_and_takes_the_callers_body_limit(
    ) {
        let profile = transport(A_BODY_LIMIT);
        assert_eq!(
            (
                profile.budget.per_host,
                profile.budget.min_interval,
                profile.body_limit,
                profile.user_agent
            ),
            (
                Some(Duration::from_secs(13)),
                None,
                A_BODY_LIMIT,
                HeaderValue::Literal("bellwether-marketvault".to_owned())
            )
        );
    }

    /// Mutations 2026-12-28, each red here: the header's value a literal; the value without
    /// `Bearer `.
    #[test]
    fn the_key_travels_by_name_and_its_value_is_bearer_and_the_key() {
        let (name, value) = authorization_header();
        assert_eq!(
            (name.as_str(), value, authorization(A_KEY)),
            (
                "Authorization",
                HeaderValue::FromCredential(CredentialRef::new(KEY_CREDENTIAL)),
                format!("Bearer {A_KEY}")
            )
        );
    }

    /// The committed body holds the members section 13.2 measured, and states 3 rows three times;
    /// the second body states 9 and holds 2. Mutation 2026-12-28, `resultsCount` read as the
    /// count: red here.
    #[test]
    fn a_200_body_reads_as_the_length_of_its_results_whatever_else_it_holds() {
        let disagreeing = br#"{"resultsCount": 9, "results": [{}, 7], "new_member": [1]}"#;
        let counted = [THREE_ROWS, disagreeing, br#"{"results": []}"#].map(|body| {
            match grouped_daily(body) {
                Grouped::Rows(rows) => Some(rows.count),
                _ => None,
            }
        });
        assert_eq!(counted, [Some(3), Some(2), Some(0)]);
    }

    /// What a body states of itself is read as two closed values and no text.
    /// Mutations: architecture.md section 13.8, "Step 3a-3 as built".
    #[test]
    fn a_200_body_states_its_adjusted_member_and_whether_its_status_is_ok() {
        let stated = [
            THREE_ROWS,
            br#"{"results": [], "adjusted": true, "status": "OK"}"#,
            br#"{"results": []}"#,
            br#"{"results": [], "adjusted": "false", "status": "ok"}"#,
            br#"{"results": [], "adjusted": 0, "status": "DELAYED"}"#,
            br#"{"results": [], "adjusted": false, "status": ["OK"]}"#,
            br#"{"results": [], "adjusted": null, "status": " OK "}"#,
            br#"{"results": [], "adjusted": false, "status": "NOT_OK"}"#,
        ]
        .map(|body| match grouped_daily(body) {
            Grouped::Rows(rows) => Some((rows.adjusted, rows.status_ok)),
            _ => None,
        });
        assert_eq!(
            stated,
            [
                Some((Some(false), true)),
                Some((Some(true), true)),
                Some((None, false)),
                Some((None, false)),
                Some((None, false)),
                Some((Some(false), false)),
                Some((None, false)),
                Some((Some(false), false)),
            ]
        );
    }

    /// Mutations 2026-12-28, each red here: an array read as an object with no `results`; a
    /// `results` that is no array read as `Rows(0)`; two reasons given one name.
    #[test]
    fn a_body_that_is_no_object_or_whose_results_is_no_array_is_unparseable() {
        let read = [
            &b"<html>not json</html>"[..],
            b"",
            b"[1, 2]",
            br#"{"results": null}"#,
            br#"{"results": {"T": "ZZA"}}"#,
        ]
        .map(grouped_daily);
        let names = [
            Malformed::NotJson,
            Malformed::NotAnObject,
            Malformed::ResultsNoArray,
        ]
        .map(Malformed::name);
        assert_eq!(
            (read, names),
            (
                [
                    Grouped::Unparseable(Malformed::NotJson),
                    Grouped::Unparseable(Malformed::NotJson),
                    Grouped::Unparseable(Malformed::NotAnObject),
                    Grouped::Unparseable(Malformed::ResultsNoArray),
                    Grouped::Unparseable(Malformed::ResultsNoArray),
                ],
                ["not_json", "not_an_object", "results_no_array"]
            )
        );
    }

    /// The answer table of section 13.4, but its 403 row. Mutations 2026-12-28, each red here: a
    /// 408 refused; a 5xx refused; a 401 transient; a 204 read as a body; a body over the limit
    /// transient.
    #[test]
    fn each_status_reads_as_a_body_a_transient_failure_or_a_refusal() {
        let read = |status: u16| status_of(&answered(status, b"{}")) == Status::Refused;
        let refused = [201, 204, 301, 400, 401, 403, 404, 410].map(read);
        let transient = [408, 429, 500, 503, 599]
            .map(|status| status_of(&answered(status, b"{}")) == Status::Transient);
        let over = Err(failed()
            .with_status(OK)
            .of_kind(TransportKind::BodyOverLimit));
        assert_eq!(
            (
                status_of(&answered(200, b"{}")),
                refused,
                transient,
                status_of(&Err(failed())),
                status_of(&Err(failed().with_status(403))),
                status_of(&over)
            ),
            (
                Status::Body(b"{}"),
                [true; 8],
                [true; 5],
                Status::Transient,
                Status::Transient,
                Status::OverLimit
            )
        );
    }

    /// Section 13.4's 403 row: the committed body, and each body that is not it.
    /// Mutations: architecture.md section 13.8, "Step 3a-3 as built".
    #[test]
    fn a_403_reads_not_authorized_only_by_its_bodys_status_member() {
        let read = |status: u16, body: &[u8]| match status_of(&answered(status, body)) {
            Status::NotAuthorized => "not_authorized",
            Status::Refused => "refused",
            Status::Body(_) => "body",
            Status::OverLimit | Status::Transient => "other",
        };
        let others = [
            &br#"{"status": "not_authorized"}"#[..],
            br#"{"status": "NOT_AUTHORIZED_YET"}"#,
            br#"{"message": "NOT_AUTHORIZED"}"#,
            br#"{"error": {"status": "NOT_AUTHORIZED"}}"#,
            br#"[{"status": "NOT_AUTHORIZED"}]"#,
            br#"{"status": ["NOT_AUTHORIZED"]}"#,
            b"NOT_AUTHORIZED",
            b"",
            br#"{"status": " NOT_AUTHORIZED "}"#,
            br#"{"status": "KEY_NOT_AUTHORIZED"}"#,
            br#"{"Status": "NOT_AUTHORIZED"}"#,
        ]
        .map(|body| read(403, body));
        assert_eq!(
            (
                read(403, NOT_SERVED),
                others,
                [401, 404, 400].map(|status| read(status, NOT_SERVED)),
                read(200, NOT_SERVED)
            ),
            ("not_authorized", ["refused"; 11], ["refused"; 3], "body")
        );
    }
}
