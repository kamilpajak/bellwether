//! What leaves through this context's `Wire`: where it reserves (section 8 row R19, hole 2),
//! under which pace and limit, and the header a keyed request carries on a loopback socket.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use chrono::{NaiveDate, TimeDelta};
use marketvault::cli::{parse, Command, SessionsAction, KEY_FILE_VARIABLE};
use marketvault::collect::{session_request, transport, wire_for, SOURCE};
use pit::ObservationTime;
use tempfile::TempDir;
use vendor_wire::credential::{self, Secret};
use vendor_wire::wire::testing::{answered_by, serve_recording, HeadsAsked};
use vendor_wire::{
    AttemptEvent, AttemptSlot, Clock, LedgerError, PaceRoot, Provenance, Request, RequestPhase,
    Reservation, RunId, Sink, SourceId, SystemClock, TargetWindow,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A made-up value no other text of this crate holds.
const KEY: &str = "zz-made-up-key-0b6e2a94";
const OWNER_ONLY: u32 = 0o600;
/// The vendor's pace, written out: a changed constant must not move the test.
const PACE: TimeDelta = TimeDelta::seconds(13);

struct Nowhere;

impl Sink for Nowhere {
    fn write(&mut self, _event: &AttemptEvent) -> Result<(), LedgerError> {
        Ok(())
    }
}

/// The key as the binary reads it: from a file its variable names.
fn key(dir: &Path) -> Result<Secret, Box<dyn std::error::Error>> {
    let path = dir.join("key");
    std::fs::write(&path, format!("{KEY}\n"))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(OWNER_ONLY))?;
    Ok(credential::read(KEY_FILE_VARIABLE, |_| {
        Some(path.clone().into_os_string())
    })?)
}

/// The pace root the binary resolves from its own option.
fn resolved(store: &Path, root: &Path) -> Result<PaceRoot, Box<dyn std::error::Error>> {
    let argv = [
        "marketvault",
        "sessions",
        "collect",
        "--store",
        &store.display().to_string(),
        "--pace-root",
        &root.display().to_string(),
        "--calendar",
        "sessions.json",
    ]
    .map(str::to_owned);
    let Command::Sessions {
        action: SessionsAction::Collect(args),
    } = parse(&argv)?.command
    else {
        return Err("not sessions collect".into());
    };
    Ok(args.pace.resolve(&args.store)?)
}

/// `Wire::reserve` writes the pace files and opens no socket, and the wire `wire_for` returns
/// keeps the vendor's pace: a second session's slot opens 13 s after the first, past a deadline
/// 1 s ahead. Mutations 2026-12-28, each red here: the option module resolving
/// `PaceRoot::resolve(None, store)`; the profile pacing per IP; `wire_for` pacing the host at 0 s.
#[test]
fn the_market_wire_reserves_in_the_deployables_pace_root_under_its_own_host_bucket() -> TestResult {
    let (store, root) = (TempDir::new()?, TempDir::new()?);
    let wire = wire_for(&key(store.path())?, &resolved(store.path(), root.path())?);
    let session = NaiveDate::from_ymd_opt(2025, 1, 15).unwrap_or_default();
    let before = SystemClock.now();
    let reserved = wire.reserve(&session_request(session).1, &SystemClock, None)?;
    let after = SystemClock.now();
    let next = session.succ_opt().unwrap_or_default();
    let soon = after + TimeDelta::seconds(1);
    let second = wire.reserve(&session_request(next).1, &SystemClock, Some(soon))?;
    let Reservation::PastDeadline { go_at, by_server } = second else {
        return Err(format!("the second session is not past its deadline: {second:?}").into());
    };
    assert_eq!(
        (
            reserved,
            (before + PACE..=after + PACE).contains(&go_at),
            by_server,
            root.path().join("pace/api.massive.com.per-host").exists(),
            root.path().join(format!("pace/{SOURCE}.per-ip")).exists(),
            store.path().join("pace").exists(),
        ),
        (Reservation::Go, true, false, true, false, false)
    );
    Ok(())
}

/// Section 13.4: 13 s a host, and 8 MiB, 6 times the largest body measured. Mutation
/// 2026-12-28, `BODY_LIMIT` 1 MiB, under that body: red here.
#[test]
fn the_market_wire_takes_the_vendors_pace_and_this_contexts_body_limit() {
    let profile = transport();
    assert_eq!(
        (profile.budget.per_host, profile.body_limit),
        (Some(Duration::from_secs(13)), 8 * 1_024 * 1_024)
    );
}

/// A request naming the key as `session_request` does, sent through the real `wire_for` to a
/// loopback server that records the request head. Mutations 2026-12-28, each red here:
/// `wire_for` holding the bare key; the server recording no head.
#[test]
fn the_header_that_leaves_the_machine_is_bearer_and_the_key() -> TestResult {
    let (store, root) = (TempDir::new()?, TempDir::new()?);
    let wire = wire_for(&key(store.path())?, &resolved(store.path(), root.path())?);
    let asked = HeadsAsked::default();
    let (url, served) =
        serve_recording(vec![("200 OK".to_owned(), b"{}".to_vec())], asked.clone())?;
    let request = Request {
        source: SourceId::new(SOURCE),
        target_window: TargetWindow::new("grouped_daily/2025-01-15"),
        phase: RequestPhase::Index,
        provenance: Provenance::VendorArchive,
        url,
        headers: vec![massive::authorization_header()],
        params: Vec::new(),
    };
    let at = ObservationTime::new(SystemClock.now());
    let mut slot = AttemptSlot::open(&mut Nowhere, &request, &RunId::new("a-run"), 0, at)?;
    let status = wire
        .send(slot.take_permit()?, &request, &SystemClock)
        .map(|response| response.status());
    let answered = answered_by(served)?;
    let heads = asked.lock().map(|heads| heads.clone()).unwrap_or_default();
    let head = heads.first().cloned().unwrap_or_default();
    let header = |name: &str| -> Vec<String> {
        head.lines()
            .filter_map(|line| line.split_once(": "))
            .filter(|(named, _)| named.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.to_owned())
            .collect()
    };
    assert_eq!(
        (
            status.ok(),
            answered,
            header("authorization"),
            header("user-agent"),
            head.lines().next().is_some_and(|line| !line.contains(KEY)),
        ),
        (
            Some(200),
            1,
            vec![format!("Bearer {KEY}")],
            vec![massive::USER_AGENT.to_owned()],
            true
        )
    );
    Ok(())
}
