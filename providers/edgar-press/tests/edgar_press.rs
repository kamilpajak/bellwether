//! Against committed fixtures and never the network. Each 403 body below is the shape measured by
//! curl on six consecutive dates 2026-11-12, which is why the planning tests exist at all.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use canon::digest::{item_id, story_id, ItemFields};
use canon::FileDigest;
use chrono::{DateTime, Utc};
use edgar_press::{read_listing, EdgarPress, Refusal, SOURCE};
use news_provider::conformance::{breaches, RecordingSink, Subject};
use news_provider::provider::{
    precision_of, stamp_of, BodyState, Cadence, Calendar, CollectedItem, Extracted, Listing,
    NotPlanned, Plan, PlanRefusal, Provenance, Provider, RawBlob, UnusableReason, ValidPrecision,
    ValidSource,
};
use news_provider::request::{Request, RequestPhase};
use news_provider::{
    AttemptEvent, AttemptSlot, RawResponse, RunId, TargetWindow, TransportError, TransportKind,
    Verdict,
};
use pit::datedness::Published;
use pit::{MeasuredLag, ObservationTime};
use sec_edgar::CONTACT_CREDENTIAL;

const CONTACT: &str = "Bellwether Research contact@bellwether.test";
const NO_CONTACT: &str = "bellwether-collector/0.1";
/// A run inside the 2026-11-10 session, so that day is a live ingest and no lag is needed.
const RUN_AT: &str = "2026-11-10T18:00:00Z";
const RUN: &str = "run-2026-11-10T18:00:00Z";
const SATURDAY: &str = "2026-11-07";
const VETERANS_DAY: &str = "2026-11-11";
const A_LISTED_SESSION: &str = "2026-11-10";
const A_SESSION_THE_LISTING_OMITS: &str = "2026-11-12";
const AN_ARCHIVED_SESSION: &str = "2026-11-09";
const A_WINDOW_SPANNING_ALL_FOUR: &str = "2026-11-09..2026-11-12";
const NOT_A_WINDOW: &str = "2026-QTR4";
const NOT_A_LISTING: &[u8] = b"<html>Request Rate Threshold Exceeded</html>";
const AN_INVERTED_WINDOW: &str = "2026-11-12..2026-11-09";
/// 16:32:15 New York on 2026-11-10, which is 21:32:15Z: an instant, not a fabricated midnight.
const APPLE_ACCEPTED_AT: &str = "2026-11-10T21:32:15Z";
/// `APPLE_ACCEPTED_AT` plus the 7,200 s `probed()` stands behind.
const APPLE_OBSERVED_AT: &str = "2026-11-10T23:32:15Z";
/// `AN_ARCHIVED_SESSION` ends at 05:00Z less one microsecond in New York; plus the same 7,200 s.
const ARCHIVED_DAY_OBSERVED_AT: &str = "2026-11-10T06:59:59.999999Z";
/// `AN_ARCHIVED_SESSION` as the `Date Filed` column spells it.
const ARCHIVED_DATE_FILED: &str = "20261109";
/// `A_LISTED_SESSION` as the column spells it: a `Date Filed` later than `AN_ARCHIVED_SESSION`.
const LISTED_DATE_FILED: &str = "20261110";
/// `A_LISTED_SESSION` ends at 05:00Z on 2026-11-11 less one microsecond; plus the same 7,200 s.
const LISTED_DAY_OBSERVED_AT: &str = "2026-11-11T06:59:59.999999Z";
/// Fits a `TimeDelta`, which holds `i64::MAX` milliseconds, and carries 2026 past year 262,143.
const SECONDS_PAST_THE_LAST_INSTANT: i64 = 1_000_000_000_000_000;
const APPLE_ACCESSION: &str = "0000320193-26-000071";
/// The second in-universe filing of the fixture index, which is the uncovered one in the
/// convergence tests below.
const MICROSOFT_ACCESSION: &str = "0000789019-26-000045";
const MICROSOFT_PATH: &str = "edgar/data/789019/0000789019-26-000045.txt";
/// One of the four `Date Filed` values §3.9 measured in the 2026-11-10 index, earlier than both
/// index days the late-row tests below read it under.
const LATE_DATE_FILED: &str = "20261102";
const LATE_FILED_DAY: &str = "2026-11-02";
/// 10:00:00 New York on `LATE_FILED_DAY`, which is 15:00:00Z: a week before the index lists it.
const LATE_ACCEPTANCE_RAW: &str = "20261102100000";
/// 16:32:15 New York on `AN_ARCHIVED_SESSION`, which is 21:32:15Z, inside that index's own day.
const ON_TIME_ACCEPTANCE_RAW: &str = "20261109163215";
/// `ON_TIME_ACCEPTANCE_RAW` plus the 7,200 s `probed()` stands behind.
const ON_TIME_OBSERVED_AT: &str = "2026-11-09T23:32:15Z";
/// 18:00:00 New York on Friday 2026-11-06, after hours, so its `Date Filed` is Monday's index day.
const AFTER_HOURS_ACCEPTANCE_RAW: &str = "20261106180000";
/// `AN_ARCHIVED_SESSION` starts at 05:00Z in New York; plus the same 7,200 s.
const ARCHIVED_DAY_START_OBSERVED_AT: &str = "2026-11-09T07:00:00Z";
/// ISO, which the real column never carries.
const NOT_A_DATE_FILED: &str = "2026-11-02";
/// The acceptance field as the filing header spells it, kept as `valid_raw` so a replay re-parses
/// the value rather than trusting the stored instant.
const APPLE_ACCEPTANCE_RAW: &str = "20261110163215";
const APPLE_TITLE: &str = "Apple Inc. 8-K";
const APPLE_URL: &str = "https://www.sec.gov/Archives/edgar/data/320193/0000320193-26-000071.txt";
const APPLE_CANONICAL_URL: &str = "/Archives/edgar/data/320193/0000320193-26-000071.txt";
/// The 2026-11-10 fixture index holds four rows: three 8-K and one 10-Q, and one of the 8-K rows
/// is a CIK the roster does not name.
const VENDOR_ROWS: u32 = 4;
const FILTERED_OUT: u32 = 2;
const IN_UNIVERSE: usize = 2;
/// The whole data layer of the fixture's `<script>`, which must not reach the body.
const SCRIPT_TEXT: &str = "dataLayer";
const A_TAG: &str = "<p>";
/// Measured 2026-11-13 by the test named after it, which is the construction: the two values are
/// 212 and 437, lower of the two middles. Two fixtures are not a corpus - this source's one real
/// figure is 14,039 characters over n=103, read through `newsvault day` on 2026-07-01.
const MEDIAN_BODY_CHARS: usize = 212;
const COMMITTED_FILINGS: usize = 2;
const FIRST_ATTEMPT: u32 = 0;
const SERVER_ERROR: u16 = 503;
const TOO_MANY: u16 = 429;
const REQUEST_TIMEOUT: u16 = 408;
const FORBIDDEN: u16 = 403;
const OK: u16 = 200;
/// RFC 9110's 3xx codes but 305 (deprecated) and 306 (unused), as open-web's test names them.
const REDIRECTS: [u16; 7] = [300, 301, 302, 303, 304, 307, 308];
/// Every sink type this crate may not hold, asserted over its own source. The clock half of this
/// pair moved to `repo-invariants::clocks` on 2026-11-13: a repo-wide grep that lives inside one
/// of the crates it checks covers no other provider (CONTRIBUTING.md, "Everything else").
const NO_SINK: [&str; 2] = ["dyn Sink", "impl Sink"];

type Outcome = Result<(), Box<dyn std::error::Error>>;

/// The real capture and its row count: 100 leading rows plus all 391 8-K and 8-K/A rows.
const REAL_INDEX: &str = "form.20261110.real.idx";
const REAL_ROWS: u32 = 491;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixtures().join(name)).unwrap_or_default()
}

fn rules_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("rules/edgar-press.rules.json")
}

fn open_with(roster: &str, rules: &Path, contact: &str) -> Result<EdgarPress, Refusal> {
    EdgarPress::open(&fixtures().join(roster), rules, contact)
}

fn provider() -> Result<EdgarPress, Refusal> {
    open_with("roster.json", &rules_path(), CONTACT)
}

/// The same provider with a lag a probe stands behind, which is what a window holding a day
/// earlier than the run needs: without it `plan` refuses, which is decision D5 and its own test.
fn probed() -> Result<EdgarPress, Refusal> {
    Ok(provider()?.with_observation_lag(MeasuredLag {
        probe_id: "pplx-2026-11-11".to_owned(),
        probes: 69,
        leaks: 0,
        seconds: 7_200,
    }))
}

fn at(text: &str) -> ObservationTime {
    ObservationTime::new(text.parse().unwrap_or(DateTime::<Utc>::UNIX_EPOCH))
}

fn calendar() -> Result<Calendar, news_provider::CalendarError> {
    Calendar::read(&fixture("calendar.json"))
}

fn listing() -> Result<Listing, Refusal> {
    read_listing(&fixture("quarter_index.json"))
}

/// One plan over the four-day window, which holds a weekend, a holiday, a listed session and a
/// session the listing does not name.
fn plan_over(window: &str, provider: &EdgarPress) -> Result<Plan, Box<dyn std::error::Error>> {
    Ok(provider.plan(
        &TargetWindow::new(window),
        Some(&calendar()?),
        Some(&listing()?),
        at(RUN_AT),
    )?)
}

fn reason(plan: &Plan, day: &str) -> Option<NotPlanned> {
    plan.not_planned
        .iter()
        .find(|(window, _)| window.as_str() == day)
        .map(|(_, reason)| *reason)
}

fn asked_for(plan: &Plan) -> Vec<String> {
    plan.requests
        .iter()
        .map(|request| request.target_window.as_str().to_owned())
        .collect()
}

fn index_request(provider: &EdgarPress, day: &str) -> Result<Request, Box<dyn std::error::Error>> {
    let plan = plan_over(day, provider)?;
    plan.requests
        .first()
        .cloned()
        .ok_or_else(|| format!("no request was planned for {day}").into())
}

/// The verdict for one answer, opened through a real slot so the attempt id on the response is
/// the one the ledger holds.
fn verdict(
    provider: &EdgarPress,
    request: &Request,
    status: u16,
    body: &[u8],
) -> Result<Verdict, Box<dyn std::error::Error>> {
    let mut sink = RecordingSink::default();
    let slot = AttemptSlot::open(
        &mut sink,
        request,
        None,
        &RunId::new(RUN),
        FIRST_ATTEMPT,
        at(RUN_AT),
    )?;
    let answer = Ok(RawResponse::new(
        slot.attempt_id().clone(),
        status,
        body.to_vec(),
        at(RUN_AT),
        at(RUN_AT),
    ));
    Ok(provider.classify(request, &answer))
}

/// A document request inside a window the run reads AFTER the fact, which is the arm that needs a
/// lag. The day is `AN_ARCHIVED_SESSION` and the run instant is `RUN_AT`.
fn archived_document_request(provider: &EdgarPress) -> Result<Request, Box<dyn std::error::Error>> {
    let index = index_request(provider, AN_ARCHIVED_SESSION)?;
    let extracted = provider.extract(&index, &blob("form.20261110.idx"));
    extracted
        .follow_ups
        .first()
        .cloned()
        .ok_or_else(|| "the fixture index yielded no follow-up".to_string().into())
}

fn document_request(
    provider: &EdgarPress,
    day: &str,
) -> Result<Request, Box<dyn std::error::Error>> {
    let index = index_request(provider, day)?;
    let extracted = provider.extract(&index, &blob("form.20261110.idx"));
    extracted
        .follow_ups
        .first()
        .cloned()
        .ok_or_else(|| "the fixture index yielded no follow-up".to_string().into())
}

fn blob(name: &str) -> RawBlob {
    let bytes = fixture(name);
    RawBlob {
        digest: FileDigest::of(&bytes).hex().to_owned(),
        bytes,
    }
}

fn only_item(extracted: &Extracted) -> Result<CollectedItem, Box<dyn std::error::Error>> {
    extracted
        .items
        .first()
        .cloned()
        .ok_or_else(|| format!("expected one item, got {extracted:?}").into())
}

fn identity(item: &CollectedItem) -> String {
    let body_ref = item
        .body
        .as_ref()
        .map(|body| FileDigest::of(body.text.as_bytes()).hex().to_owned());
    let Some(valid) = stamp_of(&item.valid) else {
        return "no publication value, so no item_id".to_owned();
    };
    match item_id(&ItemFields {
        source: SOURCE,
        source_item_id: &item.source_item_id,
        url: &item.url,
        valid,
        title: &item.title,
        body_ref: body_ref.as_deref(),
    }) {
        Ok(digest) => digest.hex().to_owned(),
        Err(why) => format!("refused: {why}"),
    }
}

/// The body of the first filing a provider opened with `rules` extracts from the Apple fixture.
fn body_under(rules: &Path) -> Result<CollectedItem, Box<dyn std::error::Error>> {
    let provider = open_with("roster.json", rules, CONTACT)?;
    let request = document_request(&provider, A_LISTED_SESSION)?;
    only_item(&provider.extract(&request, &blob("filing_8k_apple.txt")))
}

#[test]
fn a_non_session_day_produces_no_request_and_one_not_planned_row() -> Outcome {
    let provider = probed()?;
    let plan = plan_over(A_WINDOW_SPANNING_ALL_FOUR, &provider)?;
    assert_eq!(
        reason(&plan, VETERANS_DAY),
        Some(NotPlanned::CalendarClosed)
    );
    assert!(!asked_for(&plan).contains(&VETERANS_DAY.to_owned()));
    Ok(())
}

/// A Saturday, a Sunday, a federal holiday and an unpublished day all answer 403 with the same
/// generic S3 body, so the calendar is the only thing that can tell the first three apart.
#[test]
fn a_weekend_day_is_zero_requests_rather_than_a_403_nobody_can_read() -> Outcome {
    let provider = provider()?;
    let plan = plan_over(SATURDAY, &provider)?;
    assert_eq!(reason(&plan, SATURDAY), Some(NotPlanned::CalendarClosed));
    assert_eq!(plan.requests.len(), 0);
    Ok(())
}

#[test]
fn a_day_the_quarter_listing_does_not_name_produces_a_window_not_published_row() -> Outcome {
    let provider = probed()?;
    let plan = plan_over(A_WINDOW_SPANNING_ALL_FOUR, &provider)?;
    assert_eq!(
        reason(&plan, A_SESSION_THE_LISTING_OMITS),
        Some(NotPlanned::WindowNotPublished)
    );
    assert_eq!(
        asked_for(&plan),
        vec![AN_ARCHIVED_SESSION.to_owned(), A_LISTED_SESSION.to_owned()]
    );
    Ok(())
}

/// Both reasons keep a run's exit at 0 and an empty window does not, which is the arm that would
/// otherwise let a 30-day wrong-calendar run stay green.
#[test]
fn a_window_naming_no_day_is_an_unclean_reason_while_a_closed_market_is_a_clean_one() -> Outcome {
    let provider = provider()?;
    let plan = plan_over(AN_INVERTED_WINDOW, &provider)?;
    assert_eq!(
        reason(&plan, AN_INVERTED_WINDOW),
        Some(NotPlanned::PlanEmpty)
    );
    assert!(!NotPlanned::PlanEmpty.clean());
    assert!(NotPlanned::CalendarClosed.clean() && NotPlanned::WindowNotPublished.clean());
    Ok(())
}

#[test]
fn a_window_that_is_not_a_day_or_a_range_is_refused_rather_than_planned_as_nothing() -> Outcome {
    let provider = provider()?;
    let refused = provider.plan(
        &TargetWindow::new(NOT_A_WINDOW),
        Some(&calendar()?),
        Some(&listing()?),
        at(RUN_AT),
    );
    assert_eq!(
        refused.err(),
        Some(PlanRefusal::TargetWindowUnreadable(NOT_A_WINDOW.to_owned()))
    );
    Ok(())
}

/// §8 row R11: a backfilled item is dated by `from_backfill`, never by the fetch clock.
#[test]
fn a_backfilled_item_observes_at_its_publication_plus_the_probed_lag_and_not_at_the_fetch(
) -> Outcome {
    let provider = probed()?;
    let request = archived_document_request(&provider)?;
    let item = only_item(&provider.extract(&request, &blob("filing_8k_apple.txt")))?;
    assert_eq!(item.provenance, Provenance::VendorArchive);
    // The Apple fixture is accepted at 21:32:15Z and the probed lag is 7,200 s.
    assert_eq!(item.observed, Some(at(APPLE_OBSERVED_AT)));
    Ok(())
}

/// §8 row R11, the day arm: a row filed on the day its index lists it observes at the END of that
/// day in New York plus the lag.
#[test]
fn a_backfilled_day_dated_item_observes_at_the_end_of_its_own_day_plus_the_probed_lag() -> Outcome {
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, ARCHIVED_DATE_FILED)?;
    let item =
        only_item(&provider.extract(&request, &blob("filing_8k_microsoft_no_acceptance.txt")))?;
    assert_eq!(
        (item.valid, item.observed),
        (
            Published::On {
                day: AN_ARCHIVED_SESSION.parse()?,
                tz: "America/New_York"
            },
            Some(at(ARCHIVED_DAY_OBSERVED_AT))
        )
    );
    Ok(())
}

/// §8 row R11: a lag `probed_lag` admits can still carry a publication past the last instant
/// chrono holds. The row is filed unusable under its own reason, never as an undated item.
#[test]
fn an_archived_item_whose_observation_no_instant_can_hold_is_unusable_and_says_why() -> Outcome {
    let provider = provider()?.with_observation_lag(MeasuredLag {
        probe_id: "pplx-2026-11-11".to_owned(),
        probes: 69,
        leaks: 0,
        seconds: SECONDS_PAST_THE_LAST_INSTANT,
    });
    let request = archived_document_request(&provider)?;
    let extracted = provider.extract(&request, &blob("filing_8k_apple.txt"));
    let reasons: Vec<UnusableReason> = extracted.unusable.iter().map(|row| row.reason).collect();
    assert_eq!(
        (extracted.items.len(), reasons),
        (0, vec![UnusableReason::NoRepresentableObservation])
    );
    Ok(())
}

/// A live ingest carries none of its own: the driver's fetch instant is the observation, and an
/// item that placed one would be overriding the only clock that knows when we read it.
#[test]
fn a_live_ingest_item_places_no_observation_of_its_own() -> Outcome {
    let provider = probed()?;
    let request = document_request(&provider, A_LISTED_SESSION)?;
    let item = only_item(&provider.extract(&request, &blob("filing_8k_apple.txt")))?;
    assert_eq!(
        (item.provenance, item.observed),
        (Provenance::LiveIngest, None)
    );
    Ok(())
}

/// Decision D5. A window the run reads after the fact is a `vendor_archive` window, and dating one
/// through an unprobed lag puts the item's observation at its own publication instant.
#[test]
fn a_vendor_archive_window_is_refused_until_a_probed_lag_stands_behind_it() -> Outcome {
    let provider = provider()?;
    assert_eq!(
        provider.provenance(&TargetWindow::new(AN_ARCHIVED_SESSION), at(RUN_AT)),
        Provenance::VendorArchive
    );
    assert_eq!(
        provider
            .plan(
                &TargetWindow::new(AN_ARCHIVED_SESSION),
                Some(&calendar()?),
                Some(&listing()?),
                at(RUN_AT)
            )
            .err(),
        Some(PlanRefusal::ObservationLagAbsent {
            source_id: SOURCE.to_owned(),
            window: AN_ARCHIVED_SESSION.to_owned(),
            why: "no lag entry"
        })
    );
    assert_eq!(
        asked_for(&plan_over(AN_ARCHIVED_SESSION, &probed()?)?),
        vec![AN_ARCHIVED_SESSION.to_owned()]
    );
    Ok(())
}

#[test]
fn a_403_on_a_day_the_listing_named_closes_a_permanent_failure_and_not_a_quiet_day() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    assert_eq!(
        verdict(
            &provider,
            &request,
            FORBIDDEN,
            &fixture("error_403_access_denied.xml")
        )?,
        Verdict::PermanentFailure
    );
    Ok(())
}

#[test]
fn a_shared_ip_traffic_403_closes_a_transient_failure_so_a_later_run_retries_it() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    assert_eq!(
        verdict(
            &provider,
            &request,
            FORBIDDEN,
            &fixture("error_403_traffic.html")
        )?,
        Verdict::TransientFailure
    );
    Ok(())
}

/// `Wire` reads `BODY_LIMIT` bytes and refuses the rest, so only a lost connection is retried.
#[test]
fn a_body_over_the_limit_is_permanent_and_a_lost_connection_transient() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    for (kind, expected) in [
        (TransportKind::Conversation, Verdict::TransientFailure),
        (TransportKind::BodyOverLimit, Verdict::PermanentFailure),
    ] {
        let mut sink = RecordingSink::default();
        let slot = AttemptSlot::open(
            &mut sink,
            &request,
            None,
            &RunId::new(RUN),
            FIRST_ATTEMPT,
            at(RUN_AT),
        )?;
        let failed = Err(TransportError::new(
            slot.attempt_id().clone(),
            at(RUN_AT),
            at(RUN_AT),
            format!("{kind:?}"),
        )
        .of_kind(kind));
        assert_eq!(provider.classify(&request, &failed), expected, "{kind:?}");
    }
    Ok(())
}

#[test]
fn a_429_and_a_5xx_both_close_transient_failures() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    for status in [TOO_MANY, SERVER_ERROR] {
        assert_eq!(
            verdict(&provider, &request, status, b"")?,
            Verdict::TransientFailure,
            "{status}"
        );
    }
    Ok(())
}

/// Owner decision of 2026-11-15 (§10): a 408 is retried in-run and never held.
#[test]
fn a_408_request_timeout_closes_a_transient_failure() -> Outcome {
    let provider = provider()?;
    for request in [
        index_request(&provider, A_LISTED_SESSION)?,
        document_request(&provider, A_LISTED_SESSION)?,
    ] {
        assert_eq!(
            verdict(&provider, &request, REQUEST_TIMEOUT, b"")?,
            Verdict::TransientFailure,
            "{:?}",
            request.phase
        );
    }
    Ok(())
}

#[test]
fn a_200_carrying_the_vendors_own_error_text_closes_a_permanent_failure() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    assert_eq!(
        verdict(
            &provider,
            &request,
            OK,
            &fixture("error_200_vendor_text.html")
        )?,
        Verdict::PermanentFailure
    );
    Ok(())
}

#[test]
fn an_empty_daily_index_closes_empty_and_writes_its_row() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    let empty = fixture("form.20261112.idx");
    assert_eq!(verdict(&provider, &request, OK, &empty)?, Verdict::Empty);
    let mut sink = RecordingSink::default();
    let slot = AttemptSlot::open(
        &mut sink,
        &request,
        None,
        &RunId::new(RUN),
        FIRST_ATTEMPT,
        at(RUN_AT),
    )?;
    let answer = Ok(RawResponse::new(
        slot.attempt_id().clone(),
        OK,
        empty,
        at(RUN_AT),
        at(RUN_AT),
    ));
    let outcome = news_provider::Outcome::decide(
        &provider.classify(&request, &answer),
        news_provider::Counts {
            vendor_rows: 0,
            listing_unusable: 0,
            robots_disallowed: 0,
        },
        &news_provider::Baseline::from_trailing_ok(&[]),
    );
    let closed = slot.close(&mut sink, outcome, &answer, at(RUN_AT))?;
    assert_eq!(closed.outcome().kind(), news_provider::OutcomeKind::Empty);
    assert_eq!(
        sink.written
            .iter()
            .map(AttemptEvent::name)
            .collect::<Vec<_>>(),
        vec!["opened", "answered", "finalised"]
    );
    Ok(())
}

#[test]
fn a_user_agent_without_a_contact_is_refused_at_startup_and_never_recorded_as_a_vendor_event(
) -> Outcome {
    let mut sink = RecordingSink::default();
    assert_eq!(
        open_with("roster.json", &rules_path(), NO_CONTACT).err(),
        Some(Refusal::ContactMissing)
    );
    assert_eq!(sink.written, Vec::new());
    assert_eq!(
        provider()?.transport().user_agent,
        news_provider::HeaderValue::FromCredential(news_provider::CredentialRef::new(
            CONTACT_CREDENTIAL
        ))
    );
    let _ = &mut sink;
    Ok(())
}

/// R19. The SEC ceiling paces our address and the SEC host both, so the per-host bucket is the
/// one a second SEC source would share; without it each source holds a per-IP file of its own.
/// 110 ms, a margin under SEC's 10 a second (owner decision 2026-11-26, architecture.md 12.6).
#[test]
fn the_sec_profile_paces_both_our_address_and_the_sec_host_under_ten_a_second() -> Outcome {
    let sec_interval = std::time::Duration::from_millis(110);
    assert_eq!(
        provider()?.transport().budget,
        news_provider::RequestBudget {
            min_interval: Some(sec_interval),
            per_host: Some(sec_interval),
        }
    );
    Ok(())
}

/// `Wire` follows no redirect (§8 row R19), so a 3xx reaches `classify` as the answer; on either
/// phase it is permanent and never retried, the open-web rule (§11.2, owner decision v, §10).
#[test]
fn a_redirect_is_permanent_never_transient() -> Outcome {
    let provider = provider()?;
    let index = index_request(&provider, A_LISTED_SESSION)?;
    let document = document_request(&provider, A_LISTED_SESSION)?;
    for request in [index, document] {
        for status in REDIRECTS {
            assert_eq!(
                verdict(&provider, &request, status, b"")?,
                Verdict::PermanentFailure,
                "{status}"
            );
        }
    }
    Ok(())
}

/// R6. The predecessor's own roster read catches the unparseable case, logs a warning and returns
/// an empty map, and the run then reports a quiet day.
#[test]
fn an_absent_or_unparseable_roster_is_refused_before_the_first_request() -> Outcome {
    let absent = open_with("roster_missing.json", &rules_path(), CONTACT);
    assert!(
        matches!(absent.err(), Some(Refusal::RosterAbsent(_))),
        "an absent roster was not refused"
    );
    let truncated = open_with("roster_truncated.json", &rules_path(), CONTACT);
    assert!(
        matches!(truncated.err(), Some(Refusal::RosterUnparseable { .. })),
        "a truncated roster was not refused"
    );
    let empty = open_with("roster_empty.json", &rules_path(), CONTACT);
    assert!(
        matches!(empty.err(), Some(Refusal::RosterEmpty(_))),
        "an empty roster was not refused"
    );
    Ok(())
}

#[test]
fn a_rules_file_naming_a_zone_this_binary_does_not_know_is_refused_at_startup() -> Outcome {
    let unknown = open_with(
        "roster.json",
        &fixtures().join("rules_unknown_zone.json"),
        CONTACT,
    );
    assert!(
        matches!(unknown.err(), Some(Refusal::RulesZoneUnknown { .. })),
        "an unknown zone was not refused"
    );
    Ok(())
}

#[test]
fn a_run_whose_roster_digest_changed_is_distinguishable_from_one_whose_payload_changed() -> Outcome
{
    let narrow = provider()?;
    let wide = open_with("roster_wider.json", &rules_path(), CONTACT)?;
    let (narrow_request, wide_request) = (
        index_request(&narrow, A_LISTED_SESSION)?,
        index_request(&wide, A_LISTED_SESSION)?,
    );
    assert_ne!(
        narrow_request.filter_params(),
        wide_request.filter_params(),
        "a roster change has to move filter_params"
    );
    assert_eq!(narrow.universe_version(), narrow_request.universe_version);
    let document = document_request(&narrow, A_LISTED_SESSION)?;
    let one_payload = only_item(&narrow.extract(&document, &blob("filing_8k_apple.txt")))?;
    let another =
        only_item(&narrow.extract(&document, &blob("filing_8k_microsoft_no_acceptance.txt")))?;
    assert_ne!(
        identity(&one_payload),
        identity(&another),
        "a payload change has to move item_id"
    );
    assert_eq!(
        narrow_request.filter_params().ok(),
        index_request(&narrow, A_LISTED_SESSION)?
            .filter_params()
            .ok(),
        "and a payload change must not move filter_params"
    );
    Ok(())
}

#[test]
fn a_filing_whose_acceptance_instant_parses_lands_as_an_instant() -> Outcome {
    let provider = provider()?;
    let request = document_request(&provider, A_LISTED_SESSION)?;
    let item = only_item(&provider.extract(&request, &blob("filing_8k_apple.txt")))?;
    assert_eq!(
        item.valid,
        Published::At(pit::ValidTime::new(at(APPLE_ACCEPTED_AT).inner()))
    );
    assert_eq!(precision_of(&item.valid), ValidPrecision::Instant);
    assert_eq!(item.valid_raw, APPLE_ACCEPTANCE_RAW);
    assert_eq!(item.valid_field, "ACCEPTANCE-DATETIME");
    assert_eq!(
        (
            item.source_item_id.as_str(),
            item.title.as_str(),
            item.url.as_str(),
            item.canonical_url.as_str(),
            item.valid_source,
            item.provenance
        ),
        (
            APPLE_ACCESSION,
            APPLE_TITLE,
            APPLE_URL,
            APPLE_CANONICAL_URL,
            ValidSource::VendorPublished,
            Provenance::LiveIngest
        )
    );
    assert_eq!(item.source.as_str(), SOURCE);
    Ok(())
}

/// The fatal arm. A `day` value folded into midnight was visible at 02:00 on its own publication
/// day in the predecessor's lake, 13 h of admitted lookahead; here the date is carried as a date
/// in the zone the rules name, and `pit` makes it visible only past the end of THAT day.
#[test]
fn a_filing_whose_acceptance_instant_does_not_parse_lands_as_a_day_and_never_as_midnight() -> Outcome
{
    let provider = provider()?;
    let request = document_request(&provider, A_LISTED_SESSION)?;
    let item =
        only_item(&provider.extract(&request, &blob("filing_8k_microsoft_no_acceptance.txt")))?;
    assert_eq!(
        item.valid,
        Published::On {
            day: A_LISTED_SESSION.parse()?,
            tz: "America/New_York"
        }
    );
    assert_eq!(precision_of(&item.valid), ValidPrecision::Day);
    assert_eq!(item.valid_field, "Date Filed");
    assert_eq!(
        item.valid.lower_bound(),
        Some(at("2026-11-10T05:00:00Z").inner())
    );
    Ok(())
}

#[test]
fn a_blank_source_item_id_lands_as_an_unusable_row_carrying_its_whole_item() -> Outcome {
    let provider = provider()?;
    let request = document_request(&provider, A_LISTED_SESSION)?;
    let raw = blob("filing_8k_blank_accession.txt");
    let extracted = provider.extract(&request, &raw);
    let row = extracted
        .unusable
        .first()
        .ok_or_else(|| format!("expected one unusable row, got {extracted:?}"))?;
    assert_eq!(
        (
            row.reason,
            row.raw_blob.as_str(),
            row.item.source_item_id.as_str()
        ),
        (UnusableReason::BlankSourceItemId, raw.digest.as_str(), "")
    );
    assert!(row.item.body.is_some(), "the whole item, body included");
    assert_eq!((extracted.items.len(), extracted.vendor_rows), (0, 1));
    Ok(())
}

/// The other unusable arm: a document whose acceptance instant does not parse AND whose index row
/// carries no readable `Date Filed` has no publication value at all, so there is no `item_id` to
/// take over it - and the index's own day is never substituted for the missing one.
#[test]
fn a_filing_with_no_acceptance_instant_and_no_readable_date_filed_is_unusable_rather_than_undated(
) -> Outcome {
    let provider = provider()?;
    for listed in [None, Some(NOT_A_DATE_FILED.to_owned())] {
        let mut request = document_request(&provider, A_LISTED_SESSION)?;
        request.listed_date = listed.clone();
        let extracted = provider.extract(&request, &blob("filing_8k_microsoft_no_acceptance.txt"));
        let row = extracted.unusable.first().ok_or_else(|| {
            format!("expected one unusable row for {listed:?}, got {extracted:?}")
        })?;
        assert_eq!(
            (
                row.reason,
                precision_of(&row.item.valid),
                row.item.valid_raw.clone()
            ),
            (
                UnusableReason::NoParseableValidTime,
                ValidPrecision::Unknown,
                listed.unwrap_or_default()
            )
        );
    }
    Ok(())
}

/// §8 row R11: an archived row with no publication value has nothing to add the lag to, so its
/// unusable row places no observation rather than one taken from the index's day.
#[test]
fn an_archived_filing_with_no_readable_date_filed_places_no_observation() -> Outcome {
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, NOT_A_DATE_FILED)?;
    let extracted = provider.extract(&request, &blob("filing_8k_microsoft_no_acceptance.txt"));
    assert_eq!(
        extracted
            .unusable
            .iter()
            .map(|row| (row.reason, row.item.observed))
            .collect::<Vec<_>>(),
        vec![(UnusableReason::NoParseableValidTime, None)]
    );
    Ok(())
}

/// One index row in the vendor's layout carrying `date_filed`, whatever day's index lists it.
fn one_row_index(date_filed: &str) -> RawBlob {
    let bytes = format!(
        "Form Type   Company Name           CIK         Date Filed  File Name\n\
         ---------------------------------------------------------------------\n\
         8-K         Microsoft Corporation  789019      {date_filed}    {MICROSOFT_PATH}\n"
    )
    .into_bytes();
    RawBlob {
        digest: FileDigest::of(&bytes).hex().to_owned(),
        bytes,
    }
}

fn listed_document_request(
    provider: &EdgarPress,
    index_day: &str,
    date_filed: &str,
) -> Result<Request, Box<dyn std::error::Error>> {
    let index = index_request(provider, index_day)?;
    provider
        .extract(&index, &one_row_index(date_filed))
        .follow_ups
        .first()
        .cloned()
        .ok_or_else(|| "the one-row index yielded no follow-up".to_string().into())
}

/// §3.9: the 2026-11-10 index carries `Date Filed` 20261102, 20261103, 20261105 and 20261110. A
/// late row's day fallback is its own `Date Filed`, as the column reads, never the index's day.
#[test]
fn a_late_row_with_no_acceptance_instant_lands_on_its_own_date_filed_and_not_the_index_day(
) -> Outcome {
    let provider = provider()?;
    let request = listed_document_request(&provider, A_LISTED_SESSION, LATE_DATE_FILED)?;
    let item =
        only_item(&provider.extract(&request, &blob("filing_8k_microsoft_no_acceptance.txt")))?;
    assert_eq!(
        (
            item.valid,
            item.valid_raw.as_str(),
            item.valid_field.as_str()
        ),
        (
            Published::On {
                day: LATE_FILED_DAY.parse()?,
                tz: "America/New_York"
            },
            LATE_DATE_FILED,
            "Date Filed"
        )
    );
    Ok(())
}

/// §8 row R11: a late row was first listed on its index's day, so the backfill bound is the end of
/// THAT day and not of its earlier `Date Filed`.
#[test]
fn a_late_rows_backfilled_observation_is_dated_by_its_index_day_and_not_its_date_filed() -> Outcome
{
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, LATE_DATE_FILED)?;
    let item =
        only_item(&provider.extract(&request, &blob("filing_8k_microsoft_no_acceptance.txt")))?;
    assert_eq!(
        (precision_of(&item.valid), item.observed),
        (ValidPrecision::Day, Some(at(ARCHIVED_DAY_OBSERVED_AT)))
    );
    Ok(())
}

/// §8 row R11: a `Date Filed` later than the index listing it still bounds the observation, so an
/// item is never observed before its own publication day has closed.
#[test]
fn a_rows_backfilled_observation_is_not_before_the_end_of_a_date_filed_later_than_its_index_day(
) -> Outcome {
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, LISTED_DATE_FILED)?;
    let item =
        only_item(&provider.extract(&request, &blob("filing_8k_microsoft_no_acceptance.txt")))?;
    assert_eq!(
        (item.valid_raw.as_str(), item.observed),
        (LISTED_DATE_FILED, Some(at(LISTED_DAY_OBSERVED_AT)))
    );
    Ok(())
}

/// The Apple filing with its acceptance field rewritten to `acceptance`, as the header spells it.
fn filing_accepted_at(acceptance: &str) -> RawBlob {
    let text = String::from_utf8_lossy(&fixture("filing_8k_apple.txt"))
        .replace(APPLE_ACCEPTANCE_RAW, acceptance);
    let bytes = text.into_bytes();
    RawBlob {
        digest: FileDigest::of(&bytes).hex().to_owned(),
        bytes,
    }
}

/// §8 row R11: a late row's acceptance instant precedes the index that first lists it by days, so
/// its observation is bounded by the END of that index's day plus the lag, as the day arm's is.
#[test]
fn a_late_row_with_an_acceptance_instant_is_not_observed_before_the_end_of_its_index_day_plus_the_lag(
) -> Outcome {
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, LATE_DATE_FILED)?;
    let item = only_item(&provider.extract(&request, &filing_accepted_at(LATE_ACCEPTANCE_RAW)))?;
    assert_eq!(
        (precision_of(&item.valid), item.observed),
        (ValidPrecision::Instant, Some(at(ARCHIVED_DAY_OBSERVED_AT)))
    );
    Ok(())
}

/// §8 row R11: a row whose `Date Filed` is its index's day is the population the lag was probed
/// on, so it keeps acceptance plus the lag and is not moved to the end of the day.
#[test]
fn an_on_time_row_with_an_acceptance_instant_observes_at_its_acceptance_plus_the_lag() -> Outcome {
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, ARCHIVED_DATE_FILED)?;
    let item = only_item(&provider.extract(&request, &filing_accepted_at(ON_TIME_ACCEPTANCE_RAW)))?;
    assert_eq!(item.observed, Some(at(ON_TIME_OBSERVED_AT)));
    Ok(())
}

/// §8 row R11: a row the index lists on its own day but accepted on an earlier one, here a Friday
/// after hours listed on Monday, is not observed before its index's day starts plus the lag.
#[test]
fn an_on_time_row_accepted_before_its_index_day_is_not_observed_before_that_day_starts_plus_the_lag(
) -> Outcome {
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, ARCHIVED_DATE_FILED)?;
    let item =
        only_item(&provider.extract(&request, &filing_accepted_at(AFTER_HOURS_ACCEPTANCE_RAW)))?;
    assert_eq!(item.observed, Some(at(ARCHIVED_DAY_START_OBSERVED_AT)));
    Ok(())
}

/// §8 row R11: a row with an acceptance instant and no readable `Date Filed` is not known to be
/// on time, so it is bounded by the end of its index's day plus the lag, as a late row is.
#[test]
fn an_acceptance_instant_row_with_no_readable_date_filed_is_bounded_by_its_index_days_end(
) -> Outcome {
    let provider = probed()?;
    let request = listed_document_request(&provider, AN_ARCHIVED_SESSION, NOT_A_DATE_FILED)?;
    let item = only_item(&provider.extract(&request, &filing_accepted_at(LATE_ACCEPTANCE_RAW)))?;
    assert_eq!(item.observed, Some(at(ARCHIVED_DAY_OBSERVED_AT)));
    Ok(())
}

#[test]
fn a_fixture_index_yields_follow_ups_equal_to_the_in_universe_subset() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    let extracted = provider.extract(&request, &blob("form.20261110.idx"));
    assert_eq!(
        (
            extracted.vendor_rows,
            extracted.filtered_out,
            extracted.follow_ups.len()
        ),
        (VENDOR_ROWS, FILTERED_OUT, IN_UNIVERSE)
    );
    assert!(extracted
        .follow_ups
        .iter()
        .all(|follow_up| follow_up.phase == RequestPhase::Document
            && follow_up.provenance == request.provenance
            && follow_up.universe_version == request.universe_version));
    Ok(())
}

/// Both in-universe follow-ups the fixture index yields, under the provenance `day` gives them.
fn index_follow_ups(
    provider: &EdgarPress,
    day: &str,
) -> Result<Vec<Request>, Box<dyn std::error::Error>> {
    let index = index_request(provider, day)?;
    Ok(provider
        .extract(&index, &blob("form.20261110.idx"))
        .follow_ups)
}

/// The covered set the archive would hand in, over the accessions named here.
fn covered(accessions: &[&str]) -> BTreeSet<String> {
    accessions
        .iter()
        .filter_map(|accession| story_id(SOURCE, accession).ok())
        .map(|digest| digest.hex().to_owned())
        .collect()
}

/// The accession each follow-up url ends in, in order, so the exclusion is checked by the vendor
/// row identity and not by url string.
fn accessions_of(follow_ups: &[Request]) -> Vec<String> {
    follow_ups
        .iter()
        .filter_map(|follow_up| follow_up.url.rsplit('/').next())
        .map(|last| last.trim_end_matches(".txt").to_owned())
        .collect()
}

/// §8 row R20. A backfill re-run is handed the stories it already committed; a `vendor_archive`
/// follow-up whose story is covered is dropped and the uncovered one is kept. That is what makes a
/// re-run converge on full coverage instead of re-fetching the whole day.
#[test]
fn a_vendor_archive_follow_up_whose_story_is_covered_is_dropped_and_an_uncovered_one_is_kept(
) -> Outcome {
    let provider = probed()?;
    let follow_ups = index_follow_ups(&provider, AN_ARCHIVED_SESSION)?;
    assert!(follow_ups
        .iter()
        .all(|follow_up| follow_up.provenance == Provenance::VendorArchive));
    let issued = provider.follow_ups_to_issue(follow_ups, &covered(&[APPLE_ACCESSION]));
    assert_eq!(accessions_of(&issued), vec![MICROSOFT_ACCESSION.to_owned()]);
    Ok(())
}

/// §8 row R16. A live ingest polls every matched row, so coverage never drops a follow-up even
/// when the story is already committed: the covered set is consulted for the archive arm alone.
#[test]
fn a_live_follow_up_is_issued_even_when_its_story_is_already_covered() -> Outcome {
    let provider = provider()?;
    let follow_ups = index_follow_ups(&provider, A_LISTED_SESSION)?;
    assert!(follow_ups
        .iter()
        .all(|follow_up| follow_up.provenance == Provenance::LiveIngest));
    let issued = provider.follow_ups_to_issue(
        follow_ups,
        &covered(&[APPLE_ACCESSION, MICROSOFT_ACCESSION]),
    );
    assert_eq!(
        accessions_of(&issued),
        vec![APPLE_ACCESSION.to_owned(), MICROSOFT_ACCESSION.to_owned()]
    );
    Ok(())
}

/// The capture that the hand-written fixture could not stand in for. Taken 2026-11-13 from
/// `form.20261110.idx` through the predecessor's own SEC client: the real file is 1,057,192 bytes
/// and 5,429 filing rows, the vendor WRAPS its heading across two lines, rows are 191 to 194 bytes
/// wide and `Date Filed` is `YYYYMMDD`. A reader requiring the five headings on one line returned
/// no rows for that day and the run closed `failed` with exit 8 - the collector reporting that the
/// vendor refused when the truth was that we could not read what it sent. This fixture is a SUBSET
/// of real lines: the heading, the separator, the first 100 rows and all 391 8-K and 8-K/A rows.
#[test]
fn the_real_daily_index_parses_although_its_heading_is_wrapped_across_two_lines() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    let extracted = provider.extract(&request, &blob(REAL_INDEX));
    assert_eq!(extracted.vendor_rows, REAL_ROWS);
    Ok(())
}

/// Every 8-K row of that day reaches the universe filter, so a heading change cannot quietly cut
/// the follow-ups to zero while the counts still look like a quiet day.
#[test]
fn every_eight_k_row_of_the_real_index_is_either_followed_up_or_filtered_out() -> Outcome {
    let provider = provider()?;
    let request = index_request(&provider, A_LISTED_SESSION)?;
    let extracted = provider.extract(&request, &blob(REAL_INDEX));
    assert_eq!(
        extracted.follow_ups.len() + usize::try_from(extracted.filtered_out)?,
        usize::try_from(REAL_ROWS)?
    );
    assert!(
        extracted.filtered_out > 0,
        "a roster that filters nothing is not a roster"
    );
    Ok(())
}

/// R17: matching runs over article body text, so what is extracted may not be page HTML. The
/// `<script>` data layer of the Apple fixture reads as prose once its tags are stripped.
#[test]
fn the_extracted_body_is_article_text_and_never_page_html_or_a_script_payload() -> Outcome {
    let item = body_under(&rules_path())?;
    let body = item.body.ok_or("the Apple fixture extracted no body")?;
    assert!(!body.text.contains(SCRIPT_TEXT), "{}", body.text);
    assert!(!body.text.contains(A_TAG), "{}", body.text);
    assert!(body.text.contains("supply agreement with Bellwether"));
    assert!(body.text.contains('"'), "the entity table was not applied");
    assert_eq!(
        body.state,
        BodyState::Present {
            bytes: body.text.len() as u64
        }
    );
    Ok(())
}

#[test]
fn one_byte_changed_in_the_rules_file_changes_the_extracted_body_and_therefore_the_item_id(
) -> Outcome {
    let under_the_committed_rules = body_under(&rules_path())?;
    let one_byte = fixtures().join("rules_one_byte_changed.json");
    let under_one_byte_less = body_under(&one_byte)?;
    assert_ne!(
        under_the_committed_rules.body, under_one_byte_less.body,
        "dropping a byte from drop_elements must change the body"
    );
    assert_ne!(
        identity(&under_the_committed_rules),
        identity(&under_one_byte_less)
    );
    assert_ne!(
        provider()?.extract_rules_version(),
        open_with("roster.json", &one_byte, CONTACT)?.extract_rules_version()
    );
    Ok(())
}

/// The false claim the adversaries found: `extract_rules_version` is not an `item_id` input, so a
/// rules edit reaches the identity only through the bytes it changes.
#[test]
fn a_rules_edit_that_leaves_the_bytes_identical_leaves_every_item_id_identical() -> Outcome {
    let extra_key = fixtures().join("rules_extra_key.json");
    let under_the_extra_key = body_under(&extra_key)?;
    assert_eq!(
        identity(&body_under(&rules_path())?),
        identity(&under_the_extra_key)
    );
    assert_ne!(
        provider()?.extract_rules_version(),
        open_with("roster.json", &extra_key, CONTACT)?.extract_rules_version(),
        "and the rules version still moves"
    );
    Ok(())
}

/// The number, with its construction: this test IS the construction, and it fails when the
/// extraction changes rather than reporting a new median.
#[test]
fn the_median_extracted_body_length_over_the_committed_filings_is_measured() -> Outcome {
    let provider = provider()?;
    let request = document_request(&provider, A_LISTED_SESSION)?;
    let mut lengths: Vec<usize> = [
        "filing_8k_apple.txt",
        "filing_8k_microsoft_no_acceptance.txt",
    ]
    .into_iter()
    .filter_map(|name| {
        only_item(&provider.extract(&request, &blob(name)))
            .ok()?
            .body
            .map(|body| body.text.chars().count())
    })
    .collect();
    lengths.sort_unstable();
    assert_eq!(lengths.len(), COMMITTED_FILINGS);
    assert_eq!(
        lengths.get(lengths.len().saturating_sub(1) / 2).copied(),
        Some(MEDIAN_BODY_CHARS),
        "{lengths:?}"
    );
    Ok(())
}

#[test]
fn the_quarter_listing_names_only_the_days_its_form_index_files_name() -> Outcome {
    let listing = listing()?;
    assert_eq!(listing.len(), 2);
    assert!(listing.names(A_LISTED_SESSION.parse()?));
    assert!(listing.names(AN_ARCHIVED_SESSION.parse()?));
    assert!(!listing.names(A_SESSION_THE_LISTING_OMITS.parse()?));
    Ok(())
}

/// The seam of section 12.8 step 6: `sec_edgar::ListingUnparseable` reaches a run as this
/// adapter's refusal, its reason kept. Before this test the listing read as empty and the reason
/// dropped were each 0 red of 1,307 (2026-11-25). JSON with no `directory.item` array is refused
/// too (owner decision 2026-11-27): the empty fallback restored, red here.
#[test]
fn a_quarter_listing_that_is_no_directory_listing_is_refused_with_its_reason() {
    for body in [NOT_A_LISTING, b"{}"] {
        let refused = read_listing(body).err();
        assert!(
            matches!(&refused, Some(Refusal::ListingUnparseable(why)) if !why.is_empty()),
            "{refused:?}"
        );
    }
    let shared = sec_edgar::ListingUnparseable("why".to_owned());
    assert_eq!(shared.to_string(), Refusal::from(shared).to_string());
}

/// The urls, pinned: the 30-day incident the planning rules exist for began with a run asking the
/// wrong path and reading the answer as a quiet day.
#[test]
fn the_urls_name_the_quarter_listing_and_the_days_own_form_index() -> Outcome {
    assert_eq!(
        sec_edgar::listing_url(A_LISTED_SESSION.parse()?),
        "https://www.sec.gov/Archives/edgar/daily-index/2026/QTR4/index.json"
    );
    assert_eq!(
        index_request(&provider()?, A_LISTED_SESSION)?.url,
        "https://www.sec.gov/Archives/edgar/daily-index/2026/QTR4/form.20261110.idx"
    );
    Ok(())
}

#[test]
fn the_conformance_harness_finds_no_breach_in_this_provider() -> Outcome {
    let provider = probed()?;
    let calendar = calendar()?;
    let listing = listing()?;
    let payloads = [
        (
            index_request(&provider, A_LISTED_SESSION)?,
            blob("form.20261110.idx"),
        ),
        (
            document_request(&provider, A_LISTED_SESSION)?,
            blob("filing_8k_apple.txt"),
        ),
        (
            document_request(&provider, A_LISTED_SESSION)?,
            blob("filing_8k_blank_accession.txt"),
        ),
    ];
    let subject = Subject {
        target: TargetWindow::new(A_WINDOW_SPANNING_ALL_FOUR),
        calendar: Some(&calendar),
        listing: Some(&listing),
        at: at(RUN_AT),
        payloads: &payloads,
    };
    assert_eq!(breaches(&provider, &subject), Vec::new());
    Ok(())
}

/// Architecture.md section 11.2: the declaration is what keeps the harness's listed-session check
/// on this provider, which an `EveryUtcDay` here would switch off.
#[test]
fn edgar_press_declares_itself_session_bound() -> Outcome {
    assert_eq!(provider()?.cadence(), Cadence::SessionBound);
    Ok(())
}

/// S7-D6's cap is open-web's (architecture.md section 11.2): an EDGAR day of 502 documents
/// (2026-11-13) is asked whole, and its archive arm converges by §8 row R20.
#[test]
fn edgar_press_declares_no_follow_up_cap() -> Outcome {
    assert_eq!(provider()?.follow_up_cap(), None);
    Ok(())
}

/// S7-D5's carry is open-web's: a deferred EDGAR document is rebuilt as nothing.
#[test]
fn edgar_press_carries_no_deferred_document() -> Outcome {
    let carried = provider()?.carried(
        &TargetWindow::new(A_LISTED_SESSION),
        "https://www.sec.gov/Archives/edgar/data/320193/0000320193-26-000071.txt",
        None,
    );
    assert_eq!(carried, None);
    Ok(())
}

#[test]
fn a_plan_with_no_calendar_is_refused_and_names_what_is_missing() -> Outcome {
    let refused = provider()?.plan(
        &TargetWindow::new(A_LISTED_SESSION),
        None,
        Some(&listing()?),
        at(RUN_AT),
    );
    assert_eq!(
        refused.err(),
        Some(PlanRefusal::InputsDoNotMatchCadence {
            source_id: SOURCE.to_owned(),
            cadence: "session_bound",
            why: "has no calendar",
        })
    );
    Ok(())
}

/// Adding a sink to `lib.rs` turns this red. The clock half is `repo-invariants`'s row R4 check,
/// which covers this crate and every later provider.
#[test]
fn the_provider_holds_no_sink() {
    let source = include_str!("../src/lib.rs");
    for forbidden in NO_SINK {
        assert!(!source.contains(forbidden), "{forbidden}");
    }
}

/// The rules file's `acceptance` is `sec-edgar`'s constant, which `filingvault` reads a manifest's
/// acceptance by (architecture.md section 12.3). The field leaves the file at its next version.
/// Mutation 2026-11-28, `ACCEPTANCE_FORMAT` changed to `%Y%m%d%H%M`: red here.
#[test]
fn the_rules_files_acceptance_format_is_sec_edgars_constant() {
    let read: serde_json::Value =
        serde_json::from_str(include_str!("../rules/edgar-press.rules.json")).unwrap_or_default();
    assert_eq!(
        (
            read["acceptance"]["format"].as_str(),
            read["acceptance"]["tz"].as_str()
        ),
        (
            Some(sec_edgar::ACCEPTANCE_FORMAT),
            Some(sec_edgar::ACCEPTANCE_ZONE)
        )
    );
}
