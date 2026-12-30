//! No command prints a price, a volume or a return (architecture.md section 13.5). Every command
//! `schema` lists is run in process over a stub that answers bodies of marked values, and its
//! result is written through `cli::render`, the function the binary writes its streams with;
//! `ledger check` and the backup's commands are run from their argv through `cli::run`, the
//! binary's dispatch. A dry run of `sessions collect` is written over each store the run left.
//! The backup's commands run over each store twice: whole, then with a marked blob's file cut.

mod support;

use std::path::Path;

use marketvault::cli::{self, render, schema, Format};
use marketvault::collect::dry_run;
use marketvault::error::MarketError;
use marketvault::store::{BLOBS, WRITE_POLICY};
use serde_json::{json, Value};
use support::*;
use tempfile::TempDir;
use vault_core::blobs::BlobStore;

/// The fixed token every marked row's name holds after `ZZ`, and the digits every marked number
/// starts with: long enough that no count, day, digest or attempt id of a report holds either.
const TOKEN: &str = "QJXMARKEDVALUE7F3A9C1E";
const NUMBER: u64 = 918_273_645_546;
/// The commands this test runs: equal to `schema`'s list, or the test is red.
const COMMANDS: [&[&str]; 6] = [
    &["sessions", "collect"],
    &["ledger", "check"],
    &["snapshot"],
    &["blobs", "verify"],
    &["blobs", "pack"],
    &["schema"],
];
/// After every run below has ended: `ledger check` reads each attempt the run closed.
const CHECKED_AT: &str = "2025-01-24T12:00:00Z";
/// Each form the backup's commands are run in over each store.
const FORMATS: [&str; 2] = ["human", "json"];
/// Each form `ledger check` is run in over each store; the third names no attempt.
const CHECK_FORMATS: [&str; 3] = [FORMATS[0], FORMATS[1], "prometheus"];

/// The token, the number's digits, and the token as a `{:?}` print of its bytes shows it.
fn needles() -> [String; 3] {
    let bytes = format!("{:?}", TOKEN.as_bytes());
    [
        TOKEN.to_owned(),
        NUMBER.to_string(),
        bytes.trim_matches(['[', ']']).to_owned(),
    ]
}

/// A body that is no grouped-daily answer and holds a marked string and a marked number under
/// `results`.
fn marked(shape: &str) -> Vec<u8> {
    shape
        .replace("NAME", &format!("ZZ{TOKEN}"))
        .replace("NUMBER", &NUMBER.to_string())
        .into_bytes()
}

/// One command from its words through `cli::parse` and `cli::run`: its exit and its two streams.
fn dispatched(words: &[&str]) -> Result<(u8, [String; 2]), clap::Error> {
    let argv: Vec<String> = [&["marketvault"], words]
        .concat()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let exit = cli::run(&cli::parse(&argv)?, &argv, &mut out, &mut err);
    let shown = [out, err].map(|stream| String::from_utf8_lossy(&stream).into_owned());
    Ok((exit, shown))
}

/// The backup's commands over `store` in each format, the copy and the pack written under `work`
/// with `tag` in their names, the folder empty: each exit in turn, and every stream into `texts`.
fn backed_up(
    store: &Path,
    work: &Path,
    tag: &str,
    texts: &mut Vec<String>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let store = store.to_str().unwrap_or_default();
    let (have, manifests) = (work.join("have"), work.join("manifests"));
    std::fs::write(&have, "")?;
    std::fs::create_dir_all(&manifests)?;
    let folder = [have, manifests].map(|path| path.to_string_lossy().into_owned());
    let mut exits = Vec::new();
    for format in FORMATS {
        let copy = work.join(format!("{tag}-{format}.sqlite3"));
        let copy = copy.to_str().unwrap_or_default();
        let tar = work.join(format!("{tag}-{format}.tar"));
        let tar = tar.to_str().unwrap_or_default();
        let pack = ["blobs", "pack", "--store", store, "--log", copy];
        let stated = [
            "--have",
            &folder[0],
            "--manifests",
            &folder[1],
            "--out",
            tar,
        ];
        for words in [
            vec!["snapshot", "--store", store, "--out", copy],
            vec!["blobs", "verify", "--store", store],
            [pack, stated].concat(),
        ] {
            let (exit, shown) = dispatched(&[&words[..], &["--format", format]].concat())?;
            exits.push(exit);
            texts.extend(shown);
        }
    }
    Ok(exits)
}

/// Every text one command's result is written as: its `{:?}`, and both streams of both formats.
fn written(debug: String, answered: &Result<(Value, u8), MarketError>) -> Vec<String> {
    let mut texts = vec![debug];
    for format in [Format::Human, Format::Json] {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let argv = ["marketvault".to_owned()];
        texts.push(render(answered, format, &argv, &mut out, &mut err).to_string());
        texts.push(String::from_utf8_lossy(&out).into_owned());
        texts.push(String::from_utf8_lossy(&err).into_owned());
    }
    texts
}

/// Every command over stores of marked bodies, a dry run after each run. A report names an
/// attempt, in each form, exactly when its run left a session it asked missing.
/// Mutations: architecture.md section 13.8, "Step 3a-2", "3a-2b", "3a-3" and "Step 3a-5 as built".
#[test]
fn every_command_the_schema_lists_is_run_over_a_store_of_marked_values_and_prints_none(
) -> TestResult {
    let first = session_url("2025-01-15");
    let held = Reply::Status(OK, grouped_body(FLOOR, TOKEN, NUMBER));
    let after_one_held = |reply: Reply| {
        Stub::serving(&[])
            .answering(&first, held.clone())
            .answering(&session_url("2025-01-16"), reply)
    };
    let asking = [
        after_one_held(Reply::Status(
            OK,
            marked(r#"{"results":{"T":"NAME","c":NUMBER}}"#),
        )),
        after_one_held(Reply::Status(
            OK,
            marked(r#"[{"results":[{"T":"NAME","c":NUMBER.5}]}]"#),
        )),
        after_one_held(Reply::Status(
            OK,
            marked(r#"{"results":[{"T":"NAME","c":NUMBER},"#),
        )),
        after_one_held(Reply::Status(
            OK,
            marked(r#"{"status":"OK","message":"NAME NUMBER"}"#),
        )),
        after_one_held(Reply::Status(OK, grouped_body(FLOOR - 1, TOKEN, NUMBER))),
        after_one_held(Reply::Status(
            OK,
            grouped_body_saying(
                FLOOR,
                FLOOR,
                (TOKEN, NUMBER),
                r#""adjusted":false,"#,
                &format!("ZZ{TOKEN}"),
            ),
        )),
        after_one_held(Reply::Status(
            OK,
            grouped_body_saying(
                FLOOR,
                FLOOR,
                (TOKEN, NUMBER),
                &format!(r#""adjusted":"ZZ{TOKEN}","#),
                "OK",
            ),
        )),
        after_one_held(Reply::Status(
            403,
            marked(r#"{"status":"NOT_AUTHORIZED","message":"NAME NUMBER"}"#),
        )),
        after_one_held(Reply::Status(503, marked("NAME NUMBER"))),
        after_one_held(Reply::OverLimit(OK, grouped_body(3, TOKEN, NUMBER))),
        Stub::serving(&[]).answering(&first, Reply::Status(OK, grouped_body(3, TOKEN, NUMBER))),
        Stub::serving(&[]).answering(&first, Reply::Status(401, marked("NAME NUMBER"))),
    ];
    let closing = [Stub::serving(&[])
        .answering(
            &first,
            Reply::Status(
                403,
                marked(r#"{"status":"NOT_AUTHORIZED","message":"NAME NUMBER"}"#),
            ),
        )
        .answering(&session_url("2025-01-16"), held.clone())
        .answering(&session_url("2025-01-17"), held.clone())];
    let stopped_at_robots = [
        Stub::serving(&[]).replacing(
            &massive::robots_url(),
            Reply::Status(OK, marked("<html>NAME NUMBER")),
        ),
        Stub::serving(&[]).replacing(
            &massive::robots_url(),
            Reply::Status(OK, marked("User-agent: *\nCrawl-delay: NAME NUMBER\n")),
        ),
        Stub::serving(&[]).replacing(
            &massive::robots_url(),
            Reply::Status(503, marked("NAME NUMBER")),
        ),
    ];
    let mut texts = Vec::new();
    let mut blobs_marked = Vec::new();
    let mut naming_an_attempt = Vec::new();
    let mut gauged = 0;
    let mut listing = Vec::new();
    let (mut whole, mut cut) = (Vec::new(), Vec::new());
    for stub in asking.iter().chain(&closing).chain(&stopped_at_robots) {
        let temp = TempDir::new()?;
        let ended = run(temp.path(), stub, RUN)?;
        let debug = format!("{ended:?}");
        let report = match &ended {
            Ok(report) => report.value.clone(),
            Err(
                MarketError::RobotsRefused { report, .. }
                | MarketError::RobotsStopped { report, .. }
                | MarketError::VendorUnreachable { report, .. },
            ) => report.clone(),
            Err(other) => return Err(format!("another error: {other:?}").into()),
        };
        texts.extend(written(
            debug,
            &ended.map(|report| (report.value, report.exit)),
        ));
        let planned = dry_run(&ask(temp.path())?, &Tick::at(CHECKED_AT)?);
        let again = planned
            .as_ref()
            .map_or(0, |plan| plan.value["plan"].as_array().map_or(0, Vec::len));
        listing.push((
            report["unusable"].as_array().map_or(0, Vec::len),
            report["sessions"]["closed_outside"].clone(),
            again,
        ));
        texts.extend(written(
            format!("{planned:?}"),
            &planned.map(|plan| (plan.value, plan.exit)),
        ));
        texts.push(format!("{:?}", checked(temp.path(), CHECKED_AT)?));
        let backup = TempDir::new()?;
        for format in CHECK_FORMATS {
            let store = temp.path().to_str().unwrap_or_default();
            let check = ["ledger", "check", "--at", CHECKED_AT, "--store", store];
            let (exit, shown) = dispatched(
                &[
                    &check[..],
                    &["--calendar", COMMITTED_CALENDAR, "--format", format],
                ]
                .concat(),
            )?;
            texts.push(exit.to_string());
            naming_an_attempt.push(shown[0].contains(r#""last_attempt":{"#));
            gauged += usize::from(shown[0].starts_with("# TYPE marketvault_"));
            texts.extend(shown);
        }
        whole.push(backed_up(temp.path(), backup.path(), "whole", &mut texts)?);
        let blobs = BlobStore::new(temp.path().join(BLOBS), WRITE_POLICY);
        let mut marked = None;
        for digest in rows(temp.path(), "SELECT digest FROM blobs")? {
            let digest = blobs.named(&digest).ok_or("a blob row names no blob")?;
            let payload = String::from_utf8_lossy(&blobs.read_verified(&digest)?).into_owned();
            if needles()[..2].iter().all(|needle| payload.contains(needle)) {
                marked = Some(blobs.compressed_path_of(&digest));
            }
        }
        blobs_marked.push(marked.is_some());
        if let Some(frame) = marked {
            let stored = std::fs::read(&frame)?;
            std::fs::write(&frame, &stored[..stored.len() / 2])?;
        }
        cut.push(backed_up(temp.path(), backup.path(), "cut", &mut texts)?);
    }
    let listed = schema(&[])?;
    texts.push(listed.to_string());
    let ran: Vec<Value> = COMMANDS.iter().map(|path| json!(path)).collect();
    let stores = asking.len() + closing.len() + stopped_at_robots.len();
    let leaks: Vec<&String> = texts
        .iter()
        .filter(|text| needles().iter().any(|needle| text.contains(needle)))
        .collect();
    let told = |attempts: usize, closed: u64, planned: usize| (attempts, json!(closed), planned);
    assert_eq!(
        (
            blobs_marked,
            listing,
            (naming_an_attempt, gauged),
            (whole, cut),
            listed["commands"].as_array().map(|commands| commands
                .iter()
                .map(|command| command["path"].clone())
                .collect()),
            leaks
        ),
        (
            vec![true; stores],
            [
                vec![told(2, 0, 2); 8],
                vec![told(1, 0, 2), told(2, 0, 2), told(2, 0, 3), told(1, 0, 3)],
                vec![told(1, 1, 0)],
                vec![told(0, 0, 3); 3]
            ]
            .concat(),
            (
                [
                    vec![[true, true, false]; asking.len()],
                    vec![[false; 3]; closing.len() + stopped_at_robots.len()]
                ]
                .concat()
                .concat(),
                stores
            ),
            (
                vec![vec![0, 0, 0, 0, 0, 0]; stores],
                vec![vec![0, 1, 8, 0, 1, 8]; stores]
            ),
            Some(ran),
            Vec::new()
        )
    );
    Ok(())
}
