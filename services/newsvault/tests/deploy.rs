//! The files under `deploy/` against the code they schedule and the metrics they read
//! (architecture.md section 11.5 step 7, PR 6): a unit, a cron line or an alert rule that drifts
//! from `schedule::SLOTS` or from the watchdog's metric families is red here, not on the VPS.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::{DateTime, TimeDelta, Utc};
use news_provider::Provider;
use newsvault::cmd_ledger::PROMETHEUS_FAMILIES;
use newsvault::schedule::{self, SLOTS};
use open_web_feed::OpenWebFeed;
use sha2::{Digest as _, Sha256};

type TestResult = Result<(), Box<dyn Error>>;

/// S7-D9: `TimeoutStartSec` is the longest window plus 2 min.
const TIMEOUT_MARGIN: TimeDelta = TimeDelta::seconds(120);
/// The watchdog timer's interval, an `OnCalendar` firing once an hour.
const WATCHDOG_INTERVAL_S: i64 = 3_600;
const CONTACT: &str = "bellwether collector contact@example.test";
/// A bind `--mount`, which refuses a missing source where `--volume` creates it as root's directory.
const CONTACT_MOUNT: &str =
    "--mount type=bind,src=%h/.config/bellwether/feed-contact,dst=/run/secrets/feed-contact,readonly";
const STORE_LOCK: &str =
    "/usr/bin/flock --nonblock --conflict-exit-code 7 %t/bellwether-store.lock";
/// The Dockerfile's base image and the runner of every workflow job: one Ubuntu release.
const UBUNTU_IMAGE: &str = "ARG UBUNTU=ubuntu:noble-";
const UBUNTU_RUNNER: &str = "ubuntu-24.04";
const WORKFLOWS: [&str; 3] = ["ci.yml", "image.yml", "deploy.yml"];
/// Each workflow job that links or ships SQLite, and so checks it is 3.45.
const SQLITE_JOBS: [(&str, &str); 3] = [
    ("ci.yml", "check"),
    ("image.yml", "build"),
    ("image.yml", "publish"),
];
const SQLITE_CHECK: &str = r"--show libsqlite3-0 | grep -E '^3\.45\.'";
/// Each validator `deploy.yml` runs, by job, as the tail of its `run` line.
const VALIDATORS: [(&str, &str); 9] = [
    (
        "prometheus-rules",
        "--entrypoint /bin/promtool \"$PROMETHEUS\" check rules newsvault.rules.yml",
    ),
    (
        "prometheus-rules",
        "run: cd deploy/prometheus && printf '%s\\n' *.rules.test.yml | xargs -P 4 -I '{}' \
         docker run --rm --volume \"$PWD:/rules:ro\" --workdir /rules \
         --entrypoint /bin/promtool \"$PROMETHEUS\" test rules '{}'",
    ),
    (
        "kubernetes-manifests",
        "./kubeconform -strict -summary -kubernetes-version 1.34.12 deploy/k8s/",
    ),
    (
        "systemd-units",
        "run: shellcheck deploy/systemd/newsvault-watchdog deploy/systemd/newsvault-backup \
         deploy/systemd/newsvault-unit-result deploy/systemd/modelgate-shadow \
         deploy/systemd/filingvault-coverage deploy/systemd/marketvault-coverage \
         deploy/monitoring/newsvault-monitoring-check",
    ),
    (
        "systemd-units",
        "systemd-analyze --user --man=no verify deploy/systemd/*.service deploy/systemd/*.timer",
    ),
    (
        "monitoring-check",
        "run: MONITORING_DIR=\"$RUNNER_TEMP/monitoring\" sh deploy/monitoring/newsvault-monitoring-check",
    ),
    (
        "monitoring-check",
        "sh deploy/monitoring/newsvault-monitoring-check >\"$RUNNER_TEMP/drift.out\" || status=$?",
    ),
    ("monitoring-check", "test \"$status\" -eq 1"),
    (
        "monitoring-check",
        "grep -Ec '^drift (prometheus_reload|route NewsvaultHostHeld|repeat_interval):' \
         \"$RUNNER_TEMP/drift.out\" | grep -x 3",
    ),
];
/// The Dockerfile's two lines that build and copy every binary.
const IMAGE_BUILDS: &str =
    "RUN cargo build --locked --release -p newsvault -p modelgate -p filingvault -p marketvault";
const IMAGE_BINARIES: &str =
    "COPY --from=build /src/target/release/newsvault /src/target/release/modelgate \
     /src/target/release/filingvault /src/target/release/marketvault /usr/local/bin/";
const IMAGE_IDENTITY: &str =
    "docker inspect --format '{{.Config.User}} {{json .Config.Entrypoint}}'";
const IMAGE_IDENTITY_EXPECTED: &str =
    "| grep -Fx '10001 [\"/usr/bin/tini\",\"--\",\"/usr/local/bin/newsvault\"]'";
const SERVICES: [&str; 12] = [
    "filingvault-backup.service",
    "filingvault-collect.service",
    "filingvault-extract.service",
    "marketvault-backup.service",
    "marketvault-collect.service",
    "modelgate-backup.service",
    "modelgate-shadow.service",
    "newsvault-collect.service",
    "newsvault-robots-refresh.service",
    "newsvault-watchdog.service",
    "newsvault-backup.service",
    "newsvault-roster.service",
];
const ENV_FILE: &str = "%h/.config/bellwether/newsvault.env";
/// systemd's `DefaultTimeoutStopSec`: the stop a start past its timeout is given before SIGKILL.
const DEFAULT_TIMEOUT_STOP_S: i64 = 90;
const NTP_CHECK: &str = "/bin/sh -c 'test \"$$(timedatectl show --property=NTPSynchronized \
     --value)\" = yes || { echo \"the clock is not NTP-synchronised\" >&2; exit 1; }'";
const TINI_COMMAND: &str = "command: [\"/usr/bin/tini\", \"-g\", \"--\", \"/bin/sh\", \"-c\"]";
const WATCHDOG_DOCKER: &str = "/usr/bin/docker run";
const PROM: &str = "newsvault.prom";
const OLD_METRICS: &str = "newsvault_old 1\n";
/// Stands in for docker: lists the textfile directory while its stdout is open, records its
/// arguments one per line, and prints one sample naming its exit.
const DOCKER_STUB: &str = r#"ls -a "$NEWSVAULT_TEXTFILE_DIR" >"$STUB_SEEN"
printf '%s\n' "$@" >"$STUB_ARGS"
printf 'newsvault_stub{exit="%s"} 1\n' "$STUB_EXIT"
exit "$STUB_EXIT"
"#;
/// UTC+14, so a `date` without `-u` is 14 h from the UTC now.
const FAR_ZONE: &str = "Pacific/Kiritimati";
const AT_TOLERANCE_S: i64 = 600;
const UNIT_RESULT_FAMILIES: [&str; 3] = [
    "newsvault_unit_result_timestamp_seconds",
    "newsvault_unit_result_success",
    "newsvault_unit_exit_status",
];
const BACKUP_FAMILIES: [&str; 3] = [
    "newsvault_backup_last_success_timestamp_seconds",
    "newsvault_backup_last_success_bytes",
    "newsvault_backup_packs_bytes",
];
/// `deploy/systemd/newsvault-backup modelgate`'s.
const GATE_BACKUP_FAMILIES: [&str; 2] = [
    "modelgate_backup_last_success_timestamp_seconds",
    "modelgate_backup_last_success_bytes",
];
/// `deploy/systemd/modelgate-shadow`'s, from the run's envelope.
const SHADOW_FAMILIES: [&str; 4] = [
    "modelgate_shadow_spent_micro_usd",
    "modelgate_shadow_cap_micro_usd",
    "modelgate_shadow_cost_cap_reached",
    "modelgate_shadow_last_success_timestamp_seconds",
];
/// The shadow timer's interval: two firings an hour.
const SHADOW_INTERVAL_S: i64 = 1_800;
/// The image jobs' modelgate smoke: the wrapper's container flags, then a dry run's envelope.
const MODELGATE_SMOKE: (&str, &str) = (
    "run: docker run --rm --read-only --network none --user 1000:1000 --entrypoint /usr/bin/tini ",
    "--dry-run --format json | jq -e '.dry_run and .question_document == \"ripple-shadow/3\"'",
);
/// `filingvault ledger check --format prometheus`'s (`filingvault::ledger::GAUGES` and the read's
/// instant), through `deploy/systemd/filingvault-coverage`; `filingvault`'s own test holds the two.
const COVERAGE_FAMILIES: [&str; 9] = [
    "filingvault_ledger_at_timestamp_seconds",
    "filingvault_forward_days_not_complete",
    "filingvault_listing_days_without_form_index",
    "filingvault_forward_closed",
    "filingvault_backfill_days_not_complete",
    "filingvault_blob_raw_bytes",
    "filingvault_blob_stored_bytes",
    "filingvault_sections_cut_through_timestamp_seconds",
    "filingvault_open_filings_failed_again",
];
/// `marketvault ledger check --format prometheus`'s, through `deploy/systemd/marketvault-coverage`;
/// `services/marketvault/tests/cli.rs` holds the text the command writes.
const MARKET_COVERAGE_FAMILIES: [&str; 4] = [
    "marketvault_ledger_at_timestamp_seconds",
    "marketvault_sessions_missing",
    "marketvault_sessions_missing_from_an_earlier_run",
    "marketvault_blob_stored_bytes",
];
/// `deploy/systemd/newsvault-backup filingvault`'s.
const FILINGS_BACKUP_FAMILIES: [&str; 3] = [
    "filingvault_backup_last_success_timestamp_seconds",
    "filingvault_backup_last_success_bytes",
    "filingvault_backup_packs_bytes",
];
/// `deploy/systemd/newsvault-backup marketvault`'s.
const MARKET_BACKUP_FAMILIES: [&str; 3] = [
    "marketvault_backup_last_success_timestamp_seconds",
    "marketvault_backup_last_success_bytes",
    "marketvault_backup_packs_bytes",
];
/// Written for a person reading the textfile or a dashboard; no alert reads them. The filings
/// fill's open days page nobody (section 12.2).
const UNREAD_FAMILIES: [&str; 12] = [
    "newsvault_backup_last_success_bytes",
    "newsvault_backup_packs_bytes",
    "modelgate_backup_last_success_bytes",
    "filingvault_forward_closed",
    "filingvault_backfill_days_not_complete",
    "filingvault_blob_raw_bytes",
    "filingvault_blob_stored_bytes",
    "filingvault_backup_last_success_bytes",
    "filingvault_backup_packs_bytes",
    "marketvault_blob_stored_bytes",
    "marketvault_backup_last_success_bytes",
    "marketvault_backup_packs_bytes",
];
/// The roster fetch's requests: one robots.txt and one file (`cmd_roster::FILES`).
const ROSTER_REQUESTS: i32 = 2;
const DAY_S: i64 = 86_400;
const SCRIPTS: &str = "%h/.local/lib/bellwether";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> Result<String, Box<dyn Error>> {
    Ok(std::fs::read_to_string(repo().join(relative))?)
}

/// Every value of `key` in a unit file, comment lines skipped and `\` continuations joined.
fn unit_values(text: &str, key: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut open = String::new();
    for line in text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
    {
        match line.strip_suffix('\\') {
            Some(head) => open.push_str(head),
            None => {
                open.push_str(line);
                lines.push(std::mem::take(&mut open));
            }
        }
    }
    let prefix = format!("{key}=");
    lines
        .iter()
        .filter_map(|line| line.strip_prefix(&prefix))
        .map(|value| value.split_whitespace().collect::<Vec<&str>>().join(" "))
        .collect()
}

/// The lines of one section of a unit file: systemd reads a key only under its own.
fn section(text: &str, name: &str) -> String {
    let header = format!("[{name}]");
    text.lines()
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .map(|line| format!("{line}\n"))
        .collect()
}

fn slots() -> Vec<(u32, u32)> {
    SLOTS.iter().map(|slot| (slot.hour, slot.minute)).collect()
}

fn patience() -> Result<TimeDelta, Box<dyn Error>> {
    let feed = OpenWebFeed::open(
        &repo().join("providers/open-web-feed/hosts/open_web_wires.hosts.json"),
        &repo().join("providers/open-web-feed/rules/open-web-feed.rules.json"),
        CONTACT,
    )?;
    Ok(TimeDelta::from_std(feed.transport().timeouts.global)?)
}

/// `TimeoutStartSec` derived, never fitted: section 11.2's longest window plus the margin.
fn derived_timeout() -> Result<i64, Box<dyn Error>> {
    let patience = patience()?;
    let schedule = schedule::committed(patience)?;
    Ok((schedule.longest_window(patience) + TIMEOUT_MARGIN).num_seconds())
}

fn integers(values: &[String]) -> Vec<i64> {
    values
        .iter()
        .filter_map(|value| value.parse().ok())
        .collect()
}

#[test]
fn the_collect_timer_fires_at_exactly_the_schedules_slots_in_utc() -> TestResult {
    let timer = read("deploy/systemd/newsvault-collect.timer")?;
    let fired: Vec<Option<(u32, u32)>> = unit_values(&timer, "OnCalendar")
        .iter()
        .map(|line| {
            let time = line.strip_prefix("*-*-* ")?.strip_suffix(":00 UTC")?;
            let (hour, minute) = time.split_once(':')?;
            Some((hour.parse().ok()?, minute.parse().ok()?))
        })
        .collect();
    assert_eq!(
        (
            fired,
            unit_values(&timer, "AccuracySec"),
            unit_values(&timer, "RandomizedDelaySec").len(),
            unit_values(&timer, "Persistent").len(),
        ),
        (
            slots().into_iter().map(Some).collect(),
            vec!["1s".to_owned()],
            0,
            0
        )
    );
    Ok(())
}

/// 2,670 s + 120 s = 2,790 s on the committed schedule; the refresh unit and the Kubernetes
/// jobs are held to the same bound.
#[test]
fn every_run_bound_is_the_longest_window_plus_two_minutes() -> TestResult {
    let timeout = derived_timeout()?;
    let collect = read("deploy/systemd/newsvault-collect.service")?;
    let refresh = read("deploy/systemd/newsvault-robots-refresh.service")?;
    let jobs = read("deploy/k8s/newsvault-collect.yaml")?;
    let deadlines: Vec<i64> = jobs
        .lines()
        .filter_map(|line| line.trim().strip_prefix("activeDeadlineSeconds: "))
        .filter_map(|value| value.parse().ok())
        .collect();
    assert_eq!(
        (
            timeout,
            integers(&unit_values(&collect, "TimeoutStartSec")),
            integers(&unit_values(&refresh, "TimeoutStartSec")),
            deadlines,
        ),
        (2_790, vec![timeout], vec![timeout], vec![timeout, timeout])
    );
    Ok(())
}

/// S7-D8 and S7-D9: exit 8 succeeds, nothing restarts, the run is expected once per slot, and the
/// contact reaches the container as a file, never as a value.
#[test]
fn the_collect_unit_succeeds_on_exit_8_never_restarts_and_mounts_the_contact() -> TestResult {
    let collect = read("deploy/systemd/newsvault-collect.service")?;
    let start = unit_values(&collect, "ExecStart").join(" ");
    let expected_runs = format!("--expected-runs {}", SLOTS.len());
    assert_eq!(
        (
            unit_values(&collect, "SuccessExitStatus"),
            unit_values(&collect, "Restart").len(),
            start.contains(&expected_runs),
            start.contains("--name newsvault-collect"),
            start.contains("--env BELLWETHER_FEED_CONTACT_FILE=/run/secrets/feed-contact"),
            start.contains("BELLWETHER_FEED_CONTACT="),
            start.contains(CONTACT_MOUNT),
        ),
        (vec!["8".to_owned()], 0, true, true, true, false, true)
    );
    Ok(())
}

/// One cron field of plain numbers, ranges and commas, as the two committed lines write it.
fn expand(field: &str) -> Option<Vec<u32>> {
    let mut values = Vec::new();
    for part in field.split(',') {
        match part.split_once('-') {
            Some((from, to)) => values.extend(from.parse::<u32>().ok()?..=to.parse().ok()?),
            None => values.push(part.parse().ok()?),
        }
    }
    Some(values)
}

/// Text from `jobTemplate:` to the end of its YAML document.
fn job_templates(jobs: &str) -> Vec<String> {
    jobs.split("\n---\n")
        .filter_map(|document| {
            let at = document.find("  jobTemplate:")?;
            document
                .get(at..)
                .map(|template| template.trim_end().to_owned())
        })
        .collect()
}

#[test]
fn the_kubernetes_cron_lines_cover_exactly_the_slots_and_share_one_job() -> TestResult {
    let jobs = read("deploy/k8s/newsvault-collect.yaml")?;
    let mut fired: Vec<(u32, u32)> = Vec::new();
    for line in jobs.lines() {
        let Some(cron) = line.trim().strip_prefix("schedule: ") else {
            continue;
        };
        let fields: Vec<&str> = cron.trim_matches('"').split(' ').collect();
        let [minute, hour, "*", "*", "*"] = fields.as_slice() else {
            return Err(format!("not a daily cron line: {line}").into());
        };
        let (minutes, hours) = (expand(minute).ok_or(line)?, expand(hour).ok_or(line)?);
        for hour in &hours {
            fired.extend(minutes.iter().map(|minute| (*hour, *minute)));
        }
    }
    fired.sort_unstable();
    let templates = job_templates(&jobs);
    let zones: Vec<&str> = jobs
        .lines()
        .filter_map(|line| line.trim().strip_prefix("timeZone: "))
        .collect();
    assert_eq!(
        (
            fired,
            zones,
            templates.len(),
            templates.windows(2).all(|pair| pair[0] == pair[1]),
            jobs.contains(&format!("--expected-runs {}", SLOTS.len())),
        ),
        (slots(), vec!["Etc/UTC"; 2], 2, true, true)
    );
    Ok(())
}

/// Every `newsvault_`, `modelgate_`, `filingvault_` and `marketvault_` name an alert rule's `expr`
/// reads.
fn read_families(rules: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for word in rules.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if ["newsvault_", "modelgate_", "filingvault_", "marketvault_"]
            .iter()
            .any(|prefix| word.starts_with(prefix))
        {
            found.insert(word.to_owned());
        }
    }
    found
}

/// Each family the watchdog and the scripts write has a rule reading it, but those written for a
/// person only, and each rule reads one of them; each script writes exactly its own families.
#[test]
fn every_metric_written_has_an_alert_rule_and_no_rule_reads_another() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let exprs: String = rules
        .split("- alert: ")
        .skip(1)
        .filter_map(|rule| rule.split("labels:").next())
        .collect();
    let owned = |families: &[&str]| -> BTreeSet<String> {
        families.iter().map(|family| (*family).to_owned()).collect()
    };
    let read_by_rules: BTreeSet<String> = PROMETHEUS_FAMILIES
        .iter()
        .chain(&UNIT_RESULT_FAMILIES)
        .chain(&BACKUP_FAMILIES)
        .chain(&GATE_BACKUP_FAMILIES)
        .chain(&SHADOW_FAMILIES)
        .chain(&COVERAGE_FAMILIES)
        .chain(&MARKET_COVERAGE_FAMILIES)
        .chain(&FILINGS_BACKUP_FAMILIES)
        .chain(&MARKET_BACKUP_FAMILIES)
        .filter(|family| !UNREAD_FAMILIES.contains(family))
        .map(|family| (*family).to_owned())
        .collect();
    assert_eq!(
        (
            read_families(&exprs),
            read_families(&read("deploy/systemd/newsvault-unit-result")?),
            read_families(&read("deploy/systemd/newsvault-backup")?),
            read_families(&read("deploy/systemd/modelgate-shadow")?),
        ),
        (
            read_by_rules,
            owned(&UNIT_RESULT_FAMILIES),
            owned(
                &[
                    &BACKUP_FAMILIES[..],
                    &GATE_BACKUP_FAMILIES[..],
                    &FILINGS_BACKUP_FAMILIES[..],
                    &MARKET_BACKUP_FAMILIES[..]
                ]
                .concat()
            ),
            owned(&SHADOW_FAMILIES)
        )
    );
    Ok(())
}

/// The first `> N` threshold of one alert's `expr`.
fn threshold(rules: &str, alert: &str) -> Option<i64> {
    let rule = rules.split(&format!("- alert: {alert}\n")).nth(1)?;
    let expr = rule.split("labels:").next()?;
    let after = expr.split("> ").nth(1)?;
    after.split_whitespace().next()?.parse().ok()
}

/// Collect stale = two longest poll periods with no request (more than one slot missed); watchdog
/// stale = two of its hourly intervals with no fresh read.
#[test]
fn each_staleness_threshold_is_two_of_the_intervals_it_watches() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let timer = read("deploy/systemd/newsvault-watchdog.timer")?;
    let longest = schedule::committed(patience()?)?
        .longest_period()
        .num_seconds();
    let hourly = unit_values(&timer, "OnCalendar").iter().all(|line| {
        line.strip_prefix("*-*-* *:")
            .and_then(|rest| rest.strip_suffix(":00 UTC"))
            .is_some_and(|minute| minute.parse::<u32>().is_ok_and(|minute| minute < 60))
    });
    assert_eq!(
        (
            threshold(&rules, "NewsvaultCollectStale"),
            threshold(&rules, "NewsvaultWatchdogStale"),
            hourly,
            unit_values(&timer, "OnCalendar").len(),
        ),
        (Some(2 * longest), Some(2 * WATCHDOG_INTERVAL_S), true, 1)
    );
    Ok(())
}

/// The words of a unit's `ExecStart` before the image, the container's `--name` value replaced.
fn container_shape(unit: &str) -> (Vec<String>, Option<String>) {
    let start = unit_values(unit, "ExecStart").join(" ");
    let mut words = start
        .split(' ')
        .take_while(|word| *word != "${NEWSVAULT_IMAGE}");
    let mut shape = Vec::new();
    let mut name = None;
    while let Some(word) = words.next() {
        shape.push(word.to_owned());
        if word == "--name" {
            name = words.next().map(str::to_owned);
            shape.push("<name>".to_owned());
        }
    }
    (shape, name)
}

/// S7-D10's scheduler lock: a refresh, a roster fetch and a collect take one lock and run one
/// container shape, so none writes the store while another does.
#[test]
fn the_collect_and_refresh_units_share_one_lock_and_one_container_shape() -> TestResult {
    let (collect, collect_name) =
        container_shape(&read("deploy/systemd/newsvault-collect.service")?);
    let (refresh, refresh_name) =
        container_shape(&read("deploy/systemd/newsvault-robots-refresh.service")?);
    let (roster, roster_name) = container_shape(&read("deploy/systemd/newsvault-roster.service")?);
    let shape = collect.join(" ");
    assert_eq!(
        (
            collect == refresh,
            collect == roster,
            collect_name,
            refresh_name,
            roster_name,
            shape.starts_with(STORE_LOCK),
            shape.contains(CONTACT_MOUNT),
        ),
        (
            true,
            true,
            Some("newsvault-collect".to_owned()),
            Some("newsvault-robots-refresh".to_owned()),
            Some("newsvault-roster".to_owned()),
            true,
            true
        )
    );
    Ok(())
}

/// S7-D8's watchdog reads yesterday, which `NewsvaultRunsMissed` alerts on, with every slot due, so
/// a day no run reached is a shortfall of 31; `--check` gives the findings the rules read.
#[test]
fn the_watchdog_checks_yesterday_and_today_with_every_slot_expected() -> TestResult {
    let script = read("deploy/systemd/newsvault-watchdog")?.replace("\\\n", " ");
    let call = script
        .lines()
        .find(|line| line.contains(" ledger "))
        .map(|line| line.split_whitespace().collect::<Vec<&str>>().join(" "))
        .unwrap_or_default();
    let ask = format!(
        "ledger --at \"$at\" --from \"$yesterday\" --to \"$today\" --expected-runs {} --check \
         --format prometheus",
        SLOTS.len()
    );
    assert_eq!(
        (
            call.contains(&ask),
            call.contains("--network none"),
            call.contains("--mount \"type=bind,src=$HOME/.bellwether/vault,dst=/vault,readonly\""),
            script.contains("yesterday=$(date -u -d \"$today -1 day\" +%Y-%m-%d)"),
        ),
        (true, true, true, true),
        "{call}"
    );
    Ok(())
}

/// No host path reaches a container through `--volume`, which creates a missing one as root's.
#[test]
fn no_unit_or_script_mounts_a_host_path_with_volume() -> TestResult {
    let mut volumes = Vec::new();
    for file in [
        "deploy/systemd/newsvault-collect.service",
        "deploy/systemd/newsvault-robots-refresh.service",
        "deploy/systemd/newsvault-roster.service",
        "deploy/systemd/newsvault-watchdog",
        "deploy/systemd/newsvault-backup",
        "deploy/systemd/modelgate-shadow",
        "deploy/systemd/filingvault-collect.service",
        "deploy/systemd/filingvault-backup.service",
        "deploy/systemd/filingvault-extract.service",
        "deploy/systemd/filingvault-coverage",
        "deploy/systemd/marketvault-collect.service",
        "deploy/systemd/marketvault-backup.service",
        "deploy/systemd/marketvault-coverage",
    ] {
        let text = read(file)?;
        volumes.extend(
            text.lines()
                .filter(|line| !line.trim_start().starts_with('#'))
                .filter(|line| line.contains("--volume") || line.contains(" -v "))
                .map(|line| format!("{file}: {line}")),
        );
    }
    assert_eq!(volumes, Vec::<String>::new());
    Ok(())
}

/// The gate links the system SQLite of the release the image is built on (3.45 on 24.04);
/// measured 2026-11-18, `ubuntu-latest` was 26.04, whose SQLite is 3.46.1.
#[test]
fn every_workflow_job_runs_on_the_images_ubuntu_release() -> TestResult {
    let mut runners = Vec::new();
    for workflow in WORKFLOWS {
        let text = read(&format!(".github/workflows/{workflow}"))?;
        let used: BTreeSet<String> = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("runs-on: "))
            .map(str::to_owned)
            .collect();
        runners.push((workflow, used.into_iter().collect::<Vec<String>>()));
    }
    let mut unchecked = Vec::new();
    for (workflow, name) in SQLITE_JOBS {
        let lines = job(&read(&format!(".github/workflows/{workflow}"))?, name);
        if !lines.iter().any(|line| line.ends_with(SQLITE_CHECK)) {
            unchecked.push(format!("{workflow} {name}"));
        }
    }
    assert_eq!(
        (
            runners,
            read("Dockerfile")?.contains(UBUNTU_IMAGE),
            unchecked
        ),
        (
            WORKFLOWS
                .iter()
                .map(|workflow| (*workflow, vec![UBUNTU_RUNNER.to_owned()]))
                .collect::<Vec<_>>(),
            true,
            Vec::<String>::new()
        )
    );
    Ok(())
}

/// Each line trimmed, comment lines dropped.
fn trimmed(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// Whether `lines` holds `run` as consecutive lines.
fn holds(lines: &[String], run: &[&str]) -> bool {
    lines.windows(run.len()).any(|window| window == run)
}

/// One workflow job's lines, trimmed, from its `  name:` header to the next job.
fn job(workflow: &str, name: &str) -> Vec<String> {
    let header = format!("  {name}:");
    let body: Vec<&str> = workflow
        .lines()
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| line.is_empty() || line.starts_with("   "))
        .collect();
    trimmed(&body.join("\n"))
}

/// The lines under one top-level key of a workflow, trimmed.
fn top_level(workflow: &str, key: &str) -> Vec<String> {
    let header = format!("{key}:");
    workflow
        .lines()
        .skip_while(|line| *line != header)
        .skip(1)
        .take_while(|line| line.starts_with(' '))
        .map(|line| line.trim().to_owned())
        .collect()
}

/// `deploy.yml` runs each tool on the file it checks; a dropped step or flag is red here.
#[test]
fn the_deploy_workflow_runs_each_validator_on_its_file() -> TestResult {
    let deploy = read(".github/workflows/deploy.yml")?;
    let missing: Vec<&str> = VALIDATORS
        .iter()
        .filter(|(name, command)| {
            !job(&deploy, name)
                .iter()
                .any(|line| line.ends_with(command))
        })
        .map(|(_, command)| *command)
        .collect();
    assert_eq!(missing, Vec::<&str>::new());
    Ok(())
}

/// Only a `v*` tag on a commit of main with a green `ci.yml` run publishes, and only that job
/// holds `packages: write`.
#[test]
fn only_a_tag_on_a_green_main_commit_publishes_and_only_that_job_writes_packages() -> TestResult {
    let image = read(".github/workflows/image.yml")?;
    let publish = job(&image, "publish");
    assert_eq!(
        (
            top_level(&image, "permissions"),
            publish.first().cloned(),
            image.matches("packages: write").count(),
            publish.contains(&"packages: write".to_owned()),
            holds(
                &publish,
                &[
                    "run: |",
                    "git merge-base --is-ancestor \"$GITHUB_SHA\" origin/main",
                    "green=$(gh api \"repos/$GITHUB_REPOSITORY/actions/workflows/ci.yml/runs?\
                     head_sha=$GITHUB_SHA&status=success\" --jq '.total_count')",
                    "test \"$green\" -gt 0",
                ]
            ),
            trimmed(&image).contains(&"tags: [\"v*\"]".to_owned()),
        ),
        (
            vec!["contents: read".to_owned()],
            Some("if: startsWith(github.ref, 'refs/tags/v')".to_owned()),
            1,
            true,
            true,
            true
        )
    );
    Ok(())
}

/// The Dockerfile's user and entrypoint, and each image job reading both back from the built
/// image; that reading runs only in CI.
#[test]
fn the_image_runs_as_user_10001_under_tini() -> TestResult {
    let dockerfile = trimmed(&read("Dockerfile")?);
    let image = read(".github/workflows/image.yml")?;
    let read_back: Vec<bool> = ["build", "publish"]
        .iter()
        .map(|name| {
            job(&image, name).iter().any(|line| {
                line.contains(IMAGE_IDENTITY) && line.ends_with(IMAGE_IDENTITY_EXPECTED)
            })
        })
        .collect();
    assert_eq!(
        (
            dockerfile.contains(&"USER 10001".to_owned()),
            dockerfile.contains(
                &"ENTRYPOINT [\"/usr/bin/tini\", \"--\", \"/usr/local/bin/newsvault\"]".to_owned()
            ),
            read_back,
        ),
        (true, true, vec![true, true])
    );
    Ok(())
}

/// A `simple` unit counts as started once its process forks, so `TimeoutStartSec` would bound
/// nothing; each unit reads the one env file.
#[test]
fn every_service_is_a_oneshot_reading_the_env_file() -> TestResult {
    let mut seen = Vec::new();
    for service in SERVICES {
        let unit = read(&format!("deploy/systemd/{service}"))?;
        seen.push((
            service,
            unit_values(&unit, "Type"),
            unit_values(&unit, "EnvironmentFile"),
        ));
    }
    assert_eq!(
        seen,
        SERVICES
            .map(|service| (
                service,
                vec!["oneshot".to_owned()],
                vec![ENV_FILE.to_owned()]
            ))
            .to_vec()
    );
    Ok(())
}

/// A hung read is stopped, its stop timeout included, before the next hourly firing, which a
/// still-active unit would swallow.
#[test]
fn a_hung_watchdog_is_stopped_before_its_next_firing() -> TestResult {
    let unit = read("deploy/systemd/newsvault-watchdog.service")?;
    let bounded: Vec<bool> = integers(&unit_values(&unit, "TimeoutStartSec"))
        .iter()
        .map(|start| start + DEFAULT_TIMEOUT_STOP_S < WATCHDOG_INTERVAL_S)
        .collect();
    assert_eq!(bounded, vec![true]);
    Ok(())
}

#[test]
fn each_timer_starts_its_own_service() -> TestResult {
    let mut started = Vec::new();
    for timer in [
        "newsvault-collect.timer",
        "newsvault-watchdog.timer",
        "newsvault-backup.timer",
        "newsvault-roster.timer",
        "modelgate-shadow.timer",
        "modelgate-backup.timer",
        "filingvault-collect.timer",
        "filingvault-backup.timer",
        "filingvault-extract.timer",
        "marketvault-collect.timer",
        "marketvault-backup.timer",
    ] {
        let unit = read(&format!("deploy/systemd/{timer}"))?;
        started.push((timer, unit_values(&unit, "Unit")));
    }
    assert_eq!(
        started,
        vec![
            (
                "newsvault-collect.timer",
                vec!["newsvault-collect.service".to_owned()]
            ),
            (
                "newsvault-watchdog.timer",
                vec!["newsvault-watchdog.service".to_owned()]
            ),
            (
                "newsvault-backup.timer",
                vec!["newsvault-backup.service".to_owned()]
            ),
            (
                "newsvault-roster.timer",
                vec!["newsvault-roster.service".to_owned()]
            ),
            (
                "modelgate-shadow.timer",
                vec!["modelgate-shadow.service".to_owned()]
            ),
            (
                "modelgate-backup.timer",
                vec!["modelgate-backup.service".to_owned()]
            ),
            (
                "filingvault-collect.timer",
                vec!["filingvault-collect.service".to_owned()]
            ),
            (
                "filingvault-backup.timer",
                vec!["filingvault-backup.service".to_owned()]
            ),
            (
                "filingvault-extract.timer",
                vec!["filingvault-extract.service".to_owned()]
            ),
            (
                "marketvault-collect.timer",
                vec!["marketvault-collect.service".to_owned()]
            ),
            (
                "marketvault-backup.timer",
                vec!["marketvault-backup.service".to_owned()]
            ),
        ]
    );
    Ok(())
}

/// The container's flags word for word; the refresh unit is held to the same words by
/// `the_collect_and_refresh_units_share_one_lock_and_one_container_shape`.
#[test]
fn the_collect_container_is_removed_read_only_unprivileged_and_never_pulled() -> TestResult {
    let (shape, _) = container_shape(&read("deploy/systemd/newsvault-collect.service")?);
    let expected = format!(
        "{STORE_LOCK} /usr/bin/docker run --rm --name <name> --pull never --user %U:%G \
         --read-only --tmpfs /tmp:rw,size=16m --cap-drop ALL --security-opt no-new-privileges \
         --mount type=bind,src=%h/.bellwether/vault,dst=/vault \
         --mount type=bind,src=%h/.bellwether/shared,dst=/shared {CONTACT_MOUNT} \
         --env BELLWETHER_FEED_CONTACT_FILE=/run/secrets/feed-contact"
    );
    assert_eq!(shape.join(" "), expected);
    Ok(())
}

/// The `ExecStopPost` that removes a timed-out run's container by `name`.
fn removal(name: &str) -> String {
    format!(
        "/bin/sh -c 'if [ \"$$SERVICE_RESULT\" = timeout ]; then /usr/bin/docker rm --force \
         {name}; fi'"
    )
}

/// The `ExecStopPost` that writes a unit's result as metrics; `-`, so it never changes the result.
fn result_line(label: &str) -> String {
    format!("-{SCRIPTS}/newsvault-unit-result {label}")
}

/// A timed-out run's container is removed by the name it runs under, a collect's and a roster
/// fetch's result is written first, and each starts only on an NTP-synchronised clock.
#[test]
fn a_timed_out_container_is_removed_by_its_own_name_and_a_collect_needs_a_synced_clock(
) -> TestResult {
    let mut removals = Vec::new();
    let mut expected = Vec::new();
    for (service, result) in [
        ("newsvault-collect.service", Some("collect")),
        ("newsvault-robots-refresh.service", None),
        ("newsvault-roster.service", Some("roster")),
    ] {
        let unit = read(&format!("deploy/systemd/{service}"))?;
        let name = container_shape(&unit).1.unwrap_or_default();
        removals.push((service, unit_values(&unit, "ExecStopPost")));
        expected.push((
            service,
            result
                .map(result_line)
                .into_iter()
                .chain([removal(&name)])
                .collect::<Vec<String>>(),
        ));
    }
    let collect = read("deploy/systemd/newsvault-collect.service")?;
    let roster = read("deploy/systemd/newsvault-roster.service")?;
    assert_eq!(
        (
            removals,
            unit_values(&collect, "ExecStartPre"),
            unit_values(&roster, "ExecStartPre")
        ),
        (
            expected,
            vec![NTP_CHECK.to_owned()],
            vec![NTP_CHECK.to_owned()]
        )
    );
    Ok(())
}

/// The words after `${NEWSVAULT_IMAGE}` in a unit's `ExecStart`.
fn container_args(unit: &str) -> Vec<String> {
    unit_values(unit, "ExecStart")
        .join(" ")
        .split(' ')
        .skip_while(|word| *word != "${NEWSVAULT_IMAGE}")
        .skip(1)
        .map(str::to_owned)
        .collect()
}

/// Each Kubernetes job's `newsvault` arguments, the binary's path dropped.
fn job_args(jobs: &str) -> Vec<Vec<String>> {
    job_templates(jobs)
        .iter()
        .map(|template| {
            let mut words = Vec::new();
            let mut open = false;
            for line in template.lines().map(str::trim) {
                open = open || line.starts_with("/usr/local/bin/newsvault ");
                if open {
                    words.extend(
                        line.trim_end_matches('\\')
                            .split_whitespace()
                            .map(str::to_owned),
                    );
                    if !line.ends_with('\\') {
                        break;
                    }
                }
            }
            words.into_iter().skip(1).collect()
        })
        .collect()
}

/// The systemd collect and both Kubernetes jobs ask one `collect`, from one env file.
#[test]
fn the_collect_unit_asks_what_each_kubernetes_job_asks() -> TestResult {
    let args = container_args(&read("deploy/systemd/newsvault-collect.service")?);
    assert_eq!(
        (
            args.first().cloned(),
            job_args(&read("deploy/k8s/newsvault-collect.yaml")?)
        ),
        (Some("collect".to_owned()), vec![args.clone(); 2])
    );
    Ok(())
}

/// Each CronJob by value: no overlap, no retry, no restart, exit 8 mapped to 0 under `tini -g`,
/// exits 2, 4 and 7 named on the container that runs, a read-only root and secret, no capability.
#[test]
fn each_kubernetes_job_maps_exit_8_to_0_and_holds_its_limits() -> TestResult {
    let jobs = read("deploy/k8s/newsvault-collect.yaml")?;
    let mut missing = Vec::new();
    for document in jobs
        .split("\n---\n")
        .filter(|document| document.contains("kind: CronJob"))
    {
        let lines = trimmed(document);
        let container = lines
            .iter()
            .skip_while(|line| *line != "containers:")
            .nth(1)
            .and_then(|line| line.strip_prefix("- name: "))
            .unwrap_or_default();
        let named = format!("containerName: {container}");
        let runs: [&[&str]; 11] = [
            &["concurrencyPolicy: Forbid"],
            &["startingDeadlineSeconds: 60"],
            &["backoffLimit: 0"],
            &["restartPolicy: Never"],
            &[TINI_COMMAND],
            &[
                "status=$?",
                "if [ \"$status\" -eq 8 ]; then exit 0; fi",
                "exit \"$status\"",
            ],
            &[
                "podFailurePolicy:",
                "rules:",
                "- action: FailJob",
                "onExitCodes:",
                &named,
                "operator: In",
                "values: [2, 4, 7]",
            ],
            &["readOnlyRootFilesystem: true"],
            &["capabilities:", "drop: [ALL]"],
            &[
                "- name: feed-contact",
                "mountPath: /run/secrets/bellwether",
                "readOnly: true",
            ],
            &["- name: shared", "mountPath: /shared"],
        ];
        missing.push(
            runs.iter()
                .filter(|run| !holds(&lines, run))
                .map(|run| run.join(" / "))
                .collect::<Vec<String>>(),
        );
    }
    assert_eq!(missing, vec![Vec::<String>::new(); 2]);
    Ok(())
}

/// One run of the watchdog script, its docker replaced by `DOCKER_STUB` exiting `status`.
struct Watched {
    exit: Option<i32>,
    files: Vec<String>,
    prom: String,
    tmp: Vec<String>,
    at: Option<String>,
}

fn watch(status: i32) -> Result<Watched, Box<dyn Error>> {
    let work = tempfile::TempDir::new()?;
    let textfile = work.path().join("textfile");
    std::fs::create_dir(&textfile)?;
    std::fs::write(textfile.join(PROM), OLD_METRICS)?;
    let stub = work.path().join("docker");
    let (seen, args, script) = (
        work.path().join("seen"),
        work.path().join("args"),
        work.path().join("watchdog"),
    );
    std::fs::write(&stub, DOCKER_STUB)?;
    let text = read("deploy/systemd/newsvault-watchdog")?;
    if text.matches(WATCHDOG_DOCKER).count() != 1 {
        return Err(format!("the watchdog runs `{WATCHDOG_DOCKER}` once").into());
    }
    let stubbed = format!("/bin/sh '{}' run", stub.display());
    std::fs::write(&script, text.replace(WATCHDOG_DOCKER, &stubbed))?;
    let output = Command::new("/bin/sh")
        .arg(&script)
        .env("NEWSVAULT_IMAGE", "newsvault:test")
        .env("NEWSVAULT_TEXTFILE_DIR", &textfile)
        .env("STUB_EXIT", status.to_string())
        .env("STUB_SEEN", &seen)
        .env("STUB_ARGS", &args)
        .env("TZ", FAR_ZONE)
        .stdin(Stdio::null())
        .output()?;
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&textfile)? {
        files.push(entry?.file_name().to_string_lossy().into_owned());
    }
    files.sort();
    let tmp = std::fs::read_to_string(&seen)?
        .lines()
        .filter(|name| ![".", "..", PROM].contains(name))
        .map(str::to_owned)
        .collect();
    let at = std::fs::read_to_string(&args)?
        .lines()
        .skip_while(|word| *word != "--at")
        .nth(1)
        .map(str::to_owned);
    Ok(Watched {
        exit: output.status.code(),
        files,
        prom: std::fs::read_to_string(textfile.join(PROM))?,
        tmp,
        at,
    })
}

/// The ledger's 0, 1 and 8 replace `newsvault.prom` with what it printed through one hidden
/// non-`.prom` file beside it, which the collector never reads; any other exit leaves the last
/// file and no temporary one.
#[test]
fn the_watchdog_renames_a_hidden_file_for_0_1_and_8_and_keeps_the_last_file_otherwise() -> TestResult
{
    let mut got = Vec::new();
    let mut expected = Vec::new();
    for status in [0, 1, 8, 2] {
        let watched = watch(status)?;
        let hidden: Vec<bool> = watched
            .tmp
            .iter()
            .map(|name| name.starts_with('.') && !name.ends_with(".prom"))
            .collect();
        got.push((status, watched.exit, watched.files, watched.prom, hidden));
        let (exit, prom) = if status == 2 {
            (Some(2), OLD_METRICS.to_owned())
        } else {
            (Some(0), format!("newsvault_stub{{exit=\"{status}\"}} 1\n"))
        };
        expected.push((status, exit, vec![PROM.to_owned()], prom, vec![true]));
    }
    assert_eq!(got, expected);
    Ok(())
}

/// `--at` is the UTC now on a host 14 h ahead of UTC.
#[test]
fn the_watchdog_reads_at_the_utc_now_whatever_the_hosts_zone() -> TestResult {
    let watched = watch(0)?;
    let off = match watched.at.as_deref().map(DateTime::parse_from_rfc3339) {
        Some(Ok(at)) => Some((Utc::now() - at.with_timezone(&Utc)).num_seconds().abs()),
        _ => None,
    };
    assert!(
        off.is_some_and(|off| off < AT_TOLERANCE_S),
        "{:?}",
        watched.at
    );
    Ok(())
}

/// One daily `OnCalendar=*-*-* HH:MM:00 UTC` per line, as seconds after 00:00 UTC.
fn daily_times(timer: &str) -> Vec<Option<i64>> {
    unit_values(timer, "OnCalendar")
        .iter()
        .map(|line| {
            let time = line.strip_prefix("*-*-* ")?.strip_suffix(":00 UTC")?;
            let (hour, minute) = time.split_once(':')?;
            Some(hour.parse::<i64>().ok()? * 3_600 + minute.parse::<i64>().ok()? * 60)
        })
        .collect()
}

/// Each slot's `(free from, next slot)`: a collect is done at its start plus `TimeoutStartSec`
/// plus systemd's stop timeout; the last slot's next is the first one a day later.
fn gaps(collect_bound: i64) -> Vec<(i64, i64)> {
    let starts: Vec<i64> = SLOTS
        .iter()
        .map(|slot| i64::from(slot.hour) * 3_600 + i64::from(slot.minute) * 60)
        .collect();
    let first = starts.first().copied().unwrap_or_default();
    starts
        .iter()
        .enumerate()
        .map(|(index, start)| {
            let next = starts.get(index + 1).copied().unwrap_or(first + DAY_S);
            (start + collect_bound, next)
        })
        .collect()
}

/// The backup and a collect never meet: the backup starts after one slot's hard bound and its own
/// bound ends before the next slot, in a gap as long as the longest (2,520 s: 90 min less 2,790 s
/// less 90 s), once a day, never run late.
#[test]
fn the_backup_runs_once_a_day_inside_the_longest_gap_the_collect_runs_leave() -> TestResult {
    let timer = read("deploy/systemd/newsvault-backup.timer")?;
    let service = read("deploy/systemd/newsvault-backup.service")?;
    let gaps = gaps(derived_timeout()? + DEFAULT_TIMEOUT_STOP_S);
    let longest = gaps.iter().map(|(from, next)| next - from).max();
    let bound: Vec<i64> = integers(&unit_values(&service, "TimeoutStartSec"));
    let mut fitting = Vec::new();
    for (at, bound) in daily_times(&timer).iter().flatten().zip(&bound) {
        for (from, next) in &gaps {
            let fits =
                |start: i64| *from <= start && start + bound + DEFAULT_TIMEOUT_STOP_S <= *next;
            if fits(*at) || fits(at + DAY_S) {
                fitting.push(next - from);
            }
        }
    }
    assert_eq!(
        (
            fitting,
            longest,
            unit_values(&timer, "AccuracySec"),
            unit_values(&timer, "RandomizedDelaySec").len(),
            unit_values(&timer, "Persistent").len(),
            daily_times(&timer).len(),
        ),
        (
            longest.into_iter().collect::<Vec<i64>>(),
            Some(2_520),
            vec!["1s".to_owned()],
            0,
            0,
            1
        )
    );
    Ok(())
}

/// Two daily intervals plus one run's bound: the stamp is the run's start and appears only after
/// its copy is written and scanned, so at two intervals alone one missed day fired while the next
/// run wrote its copy.
#[test]
fn the_backup_staleness_threshold_is_two_daily_intervals_plus_one_runs_bound() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let timer = read("deploy/systemd/newsvault-backup.timer")?;
    let service = read("deploy/systemd/newsvault-backup.service")?;
    let bound = integers(&unit_values(&service, "TimeoutStartSec"));
    assert_eq!(
        (
            threshold(&rules, "NewsvaultBackupStale"),
            daily_times(&timer).iter().flatten().count(),
            bound.len(),
        ),
        (
            bound
                .first()
                .map(|bound| 2 * DAY_S + bound + DEFAULT_TIMEOUT_STOP_S),
            1,
            1
        )
    );
    Ok(())
}

/// The collect's own store lock, `--nonblock`: a backup that meets a run exits 7 and never holds
/// a slot back; its result is written first, and a timed-out snapshot's container is removed.
#[test]
fn the_backup_unit_takes_the_store_lock_without_waiting_and_records_its_result() -> TestResult {
    let unit = read("deploy/systemd/newsvault-backup.service")?;
    assert_eq!(
        (
            unit_values(&unit, "ExecStart"),
            unit_values(&unit, "ExecStopPost"),
            unit_values(&unit, "Restart").len(),
            unit_values(&unit, "SuccessExitStatus").len(),
        ),
        (
            vec![format!("{STORE_LOCK} {SCRIPTS}/newsvault-backup")],
            vec![
                result_line("backup"),
                format!("-{}", removal("newsvault-backup"))
            ],
            0,
            0
        )
    );
    Ok(())
}

/// `ci.yml`'s check that the compiler it runs is the pinned one.
const RUSTC_IS_THE_PIN: &str = r#"rustc --version | grep -F "rustc $(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml) ""#;

/// `rust-toolchain.toml` is the one home of the toolchain: the Dockerfile and `ci.yml` install it
/// from that file and name no version, override or toolchain variable of their own; the only
/// `rustup` command either runs is the bare `rustup toolchain install`.
#[test]
fn one_rust_toolchain_is_named_only_in_rust_toolchain_toml() -> TestResult {
    let pin = read("rust-toolchain.toml")?;
    let channel = pin
        .lines()
        .find_map(|line| line.strip_prefix("channel = \"")?.strip_suffix('"'))
        .unwrap_or_default()
        .to_owned();
    let numeric = channel
        .split('.')
        .filter(|part| part.parse::<u32>().is_ok())
        .count();
    let dockerfile = trimmed(&read("Dockerfile")?);
    let ci = read(".github/workflows/ci.yml")?;
    let check = job(&ci, "check");
    let mut named_elsewhere = Vec::new();
    for (file, text) in [
        ("Dockerfile", dockerfile.join("\n")),
        ("ci.yml", trimmed(&ci).join("\n")),
    ] {
        for word in [
            channel.as_str(),
            "RUST_TOOLCHAIN",
            "RUSTUP_TOOLCHAIN",
            "toolchain:",
            "cargo +",
        ] {
            if text.contains(word) {
                named_elsewhere.push(format!("{file}: {word}"));
            }
        }
        for line in text.lines().filter(|line| line.contains("rustup ")) {
            if !(line.ends_with("rustup toolchain install") && line.matches("rustup ").count() == 1)
            {
                named_elsewhere.push(format!("{file}: {line}"));
            }
        }
    }
    let installs = |lines: &[String]| {
        lines
            .iter()
            .any(|line| line.ends_with("rustup toolchain install"))
    };
    assert_eq!(
        (
            numeric,
            pin.contains("components = [\"clippy\", \"rustfmt\"]"),
            named_elsewhere,
            dockerfile
                .iter()
                .any(|line| line.contains("--default-toolchain none")),
            dockerfile.contains(&"COPY rust-toolchain.toml .".to_owned()),
            installs(&dockerfile),
            holds(&check, &["rustup toolchain install", RUSTC_IS_THE_PIN]),
        ),
        (3, true, Vec::<String>::new(), true, true, true, true)
    );
    Ok(())
}

const OLD_BACKUP_METRICS: &str = "newsvault_backup_last_success_bytes 1\n";
const BACKUP_PROM: &str = "newsvault-backup.prom";
const SNAPSHOT_BYTES: &str = "the snapshot";
const NC_SETTINGS: [&str; 4] = [
    "NEXTCLOUD_CONTAINER",
    "NEXTCLOUD_DATA",
    "NEXTCLOUD_USER",
    "NEXTCLOUD_FOLDER",
];
/// The template's values as the container sees them, with the test's Nextcloud user.
const NC_DATA: &str = "/mnt/ncdata";
const NC_USER: &str = "ncuser";
const NC_DIR: &str = "/mnt/ncdata/ncuser/files/Backups/bellwether";
const NC_SCAN: &str = "php occ files:scan --path=ncuser/files/Backups/bellwether";
const NC_KNOWN: &str = "php occ info:file /ncuser/files/Backups/bellwether";
const EXEC: &str = "exec -u www-data nextcloud-aio-nextcloud";
const EXEC_STDIN: &str = "exec -i -u www-data nextcloud-aio-nextcloud";
const WRITE: &str = "sh -c cat >\"$1\" && wc -c <\"$1\" sh";
/// What stands for the script's two reads of the folder in `Backed::execs`.
const READ: &str = "sh <read>";
/// Log archives already in the folder, oldest first.
const COPIES: [&str; 8] = [
    "bellwether-vault-log-20000101T225500Z.tar.gz",
    "bellwether-vault-log-20000102T225500Z.tar.gz",
    "bellwether-vault-log-20000103T225500Z.tar.gz",
    "bellwether-vault-log-20000104T225500Z.tar.gz",
    "bellwether-vault-log-20000105T225500Z.tar.gz",
    "bellwether-vault-log-20000106T225500Z.tar.gz",
    "bellwether-vault-log-20000107T225500Z.tar.gz",
    "bellwether-vault-log-20000108T225500Z.tar.gz",
];
/// An earlier night's pack, which no run deletes; its manifest is this plus `.manifest`.
const OLD_PACK: &str = "bellwether-vault-blobs-20000101T225500Z.tar";
/// Files no run deletes: three near misses of a staging name, a whole-store archive of the shape
/// before packs, and a pack with its manifest.
const OTHERS: [&str; 8] = [
    "bellwether-vault-log-20000101T225500Z.tar.gz.bak",
    "notes.txt",
    ".notes.part",
    "x.bellwether-vault-log-20000101T225500Z.tar.gz.part",
    ".bellwether-vault-log-20000101T225500Z.tar.gz.part.keep",
    "bellwether-vault-20000101T225500Z.tar.gz",
    OLD_PACK,
    "bellwether-vault-blobs-20000101T225500Z.tar.manifest",
];
/// Staging files a killed run left, which the next run's retention removes.
const STALE_PARTS: [&str; 3] = [
    ".bellwether-vault-log-20000101T225500Z.tar.gz.part",
    ".bellwether-vault-blobs-20000101T225500Z.tar.part",
    ".bellwether-vault-blobs-20000101T225500Z.tar.manifest.part",
];
/// What every seeded file holds.
const SEEDED_TEXT: &str = "an old copy";
/// How long `terminate_during_write` waits for the write to start: 200 × 50 ms.
const TERM_POLLS: u32 = 200;
const TERM_POLL_MS: u64 = 50;
/// The shell the unit runs the script with: Ubuntu's `/bin/sh`.
const UNIT_SHELL: &str = "/bin/dash";
/// A copy whose name sorts after any copy a run writes today.
const FUTURE_COPY: &str = "bellwether-vault-log-20990101T225500Z.tar.gz";
/// Stands in for docker. `run`: records its words on one line; a `snapshot` writes one into the
/// directory mounted on `/out`; a `blobs pack` keeps the `have` and `manifests` it was handed and,
/// by `STUB_PACK`, writes a pack and its manifest and exits 0 or 8, writes none and exits 0
/// (`none`), or exits that status. `exec`: records its argv on one line, fails the step
/// `STUB_FAIL` names (the two reads are `have` and `manifests`; `untar` answers the second with
/// bytes that are no tar), and runs the command on the host with `/mnt/ncdata` mapped to
/// `$STUB_DIR/ncdata`.
const BACKUP_DOCKER_STUB: &str = r#"#!/bin/sh
if [ "$1" = run ]; then
    echo "$*" >>"$STUB_DIR/docker-runs"
    for arg; do
        case $arg in
            type=bind,src=*,dst=/out) out=${arg#type=bind,src=}; out=${out%,dst=/out} ;;
            /out/bellwether-*) pack=${arg#/out/} ;;
            /out/*.sqlite3) log=${arg#/out/} ;;
        esac
    done
    case " $* " in
        *" snapshot "*)
            [ "${STUB_DOCKER_EXIT:-0}" = 0 ] || exit "$STUB_DOCKER_EXIT"
            printf 'the snapshot' >"$out/$log"
            echo '{"schema": "newsvault.snapshot/1"}' ;;
        *)
            cp -R "$out/have" "$out/manifests" "$STUB_DIR/"
            case $STUB_PACK in
                none) ;;
                0 | 8) printf 'a pack' >"$out/$pack"; printf 'a manifest' >"$out/$pack.manifest"
                    exit "$STUB_PACK" ;;
                *) exit "$STUB_PACK" ;;
            esac ;;
    esac
    exit 0
fi
echo "$*" >>"$STUB_DIR/execs"
shift
piped=no
while :; do
    case $1 in -i) piped=yes; shift ;; -u) shift 2 ;; *) break ;; esac
done
shift
case $1 in
    sh) if [ "$piped" = yes ]; then step=write
        else case $3 in *manifest*) step=manifests ;; *) step=have ;; esac; fi ;;
    mv) step=rename ;;
    ls) step=list ;;
    php) if [ "$3" = info:file ]; then step=known
         elif [ -e "$STUB_DIR/scanned" ]; then step=rescan; else step=scan; : >"$STUB_DIR/scanned"; fi ;;
    *) step=$1 ;;
esac
[ "$step" = "${STUB_FAIL:-}" ] && exit 1
if [ "$step:${STUB_FAIL:-}" = manifests:untar ]; then echo 'no tar'; exit 0; fi
n=$#
for arg; do
    case $arg in /mnt/ncdata/*) arg="$STUB_DIR/ncdata/${arg#/mnt/ncdata/}" ;; esac
    set -- "$@" "$arg"
done
shift "$n"
case $step in
    write)
        if [ "${STUB_SHORT_WRITE:-}" = yes ]; then head -c 5 >"$5"; wc -c <"$5"; exit; fi
        if [ "${STUB_SLOW_WRITE:-}" = yes ]; then exec sleep 30; fi
        shift; exec /bin/sh "$@" ;;
    have | manifests) shift; exec /bin/sh "$@" ;;
    list) [ "${STUB_LISTING_LACKS_NEW:-}" = yes ] && exec cat "$STUB_DIR/listed"; shift; exec /bin/ls "$@" ;;
    mkdir | rm | rename) cmd=$1; shift; exec "/bin/$cmd" "$@" ;;
    scan | rescan) exit 0 ;;
    known) [ -f "$STUB_DIR/ncdata$4" ] && exit 0; echo "file $4 not found"; exit 1 ;;
esac
exit 127
"#;
/// `tar`, but a log archive (`-czf`) left half written with exit 2 when `STUB_FAIL` is `archive`.
const TAR_STUB: &str = r#"#!/bin/sh
if [ "$1:${STUB_FAIL:-}" = -czf:archive ]; then printf 'half' >"$2"; exit 2; fi
exec /usr/bin/tar "$@"
"#;
/// A work directory a killed run of this store left, and one of the other store's.
const STALE_WORK: &str = "backup-vault.killed";
const OTHER_WORK: &str = "backup-modelgate.running";
/// Records its argv, then moves.
const MV_STUB: &str =
    "#!/bin/sh\nprintf '%s\\n' \"$@\" >>\"$STUB_DIR/mv-args\"\nexec /bin/mv \"$@\"\n";

fn executable(path: &Path, text: &str) -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// How one backup run is set up to go wrong, if at all.
#[derive(Default, Clone, Copy)]
struct Trouble {
    /// The container step that exits 1: mkdir, have, manifests, write, rename, scan, known
    /// (`occ info:file`), list, rm or rescan; or `untar`, `archive` (the stubs' own), or `sealed`:
    /// `OLD_PACK` readable by nobody.
    fail: Option<&'static str>,
    short_write: bool,
    /// The write sleeps and the run's process group gets SIGTERM once the write has started.
    terminated: bool,
    listing_lacks_new: bool,
    /// The folder also holds `FUTURE_COPY`.
    future_copy: bool,
    docker_exit: Option<i32>,
    /// What `blobs pack` does: `STUB_PACK`, `None` writing a pack and exiting 0.
    pack: Option<&'static str>,
    /// A Nextcloud setting replacing the template's, `None` unsetting it.
    setting: Option<(&'static str, Option<&'static str>)>,
    /// `Some(n)`: the folder holds the n oldest `COPIES` only; `None`: all, `OTHERS` and
    /// `STALE_PARTS`.
    copies: Option<usize>,
    folder_absent: bool,
    /// The script's argument: `None` the news store, else a vault of `BACKED`.
    store: Option<&'static str>,
}

/// The store directory, its log's name and the metric file of a run for `trouble`.
fn backed_store(trouble: Trouble) -> (&'static str, &'static str, &'static str) {
    match trouble.store {
        Some("marketvault") => ("marketvault", "market.sqlite3", "marketvault-backup.prom"),
        Some(store) => (store, "filings.sqlite3", "filingvault-backup.prom"),
        None => ("vault", "commit.sqlite3", BACKUP_PROM),
    }
}

/// One run of `deploy/systemd/newsvault-backup` against a stub docker and mv.
struct Backed {
    exit: Option<i32>,
    output: String,
    /// The new log archive's name and the new pack's, each read from its write's staging path.
    name: String,
    pack: String,
    /// Each container call, the two reads of the folder as `READ`.
    execs: Vec<String>,
    docker_runs: Vec<String>,
    /// The `have` file and the `manifests` directory `blobs pack` was handed, the second as each
    /// file's name and text.
    handed: [String; 2],
    mv_args: Vec<String>,
    /// The folder's names after the run.
    folder: Vec<String>,
    archive: Vec<u8>,
    metric: String,
    old_link: String,
    textfile: Vec<String>,
    staging: Vec<String>,
}

fn sorted_names(dir: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

fn read_or_empty(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn lines_of(path: &Path) -> Vec<String> {
    read_or_empty(path).lines().map(str::to_owned).collect()
}

/// The template's `KEY=value` lines.
fn env_template() -> Result<Vec<(String, String)>, Box<dyn Error>> {
    Ok(read("deploy/systemd/newsvault.env")?
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect())
}

/// The names a folder is seeded with for `trouble`.
fn seeded(trouble: Trouble) -> Vec<&'static str> {
    let mut names: Vec<&'static str> = match trouble.copies {
        Some(count) => COPIES.iter().take(count).copied().collect(),
        None => COPIES
            .iter()
            .chain(&OTHERS)
            .chain(&STALE_PARTS)
            .copied()
            .collect(),
    };
    if trouble.future_copy {
        names.push(FUTURE_COPY);
    }
    names
}

/// Runs `command` in its own process group and, once `execs` records the write, sends the group
/// SIGTERM, as systemd's stop does to the unit's cgroup.
fn terminate_during_write(
    command: &mut Command,
    execs: &Path,
) -> Result<std::process::Output, Box<dyn Error>> {
    use std::os::unix::process::CommandExt;
    let child = command
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    for _ in 0..TERM_POLLS {
        if lines_of(execs)
            .iter()
            .any(|call| call.starts_with(EXEC_STDIN))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(TERM_POLL_MS));
    }
    // dash's `kill -TERM -- -<pid>` exits 2 "Illegal number" and signals nothing (CI, 2026-11-18).
    let killed = Command::new(UNIT_SHELL)
        .args([
            "-c",
            "kill -s TERM -- \"-$1\"",
            "sh",
            &child.id().to_string(),
        ])
        .status()?;
    let output = child.wait_with_output()?;
    if !killed.success() {
        return Err(format!("kill of the run's process group exited {killed}").into());
    }
    Ok(output)
}

fn backup(trouble: Trouble) -> Result<Backed, Box<dyn Error>> {
    let work = tempfile::TempDir::new()?;
    let (home, stub, textfile) = (
        work.path().join("home"),
        work.path().join("stub"),
        work.path().join("textfile"),
    );
    let (store, log, prom) = backed_store(trouble);
    let vault = home.join(".bellwether").join(store);
    let folder = stub.join("ncdata/ncuser/files/Backups/bellwether");
    for dir in [
        vault.join("blobs/sha256/ab"),
        vault.join("runs"),
        stub.join("bin"),
        stub.join("ncdata/ncuser/files"),
        textfile.clone(),
    ] {
        std::fs::create_dir_all(dir)?;
    }
    for (file, text) in [
        (log.to_owned(), "the live log"),
        (format!("{log}-journal"), "a journal"),
        (format!("{log}-wal"), "a write-ahead log"),
        ("LOCK".to_owned(), ""),
        ("blobs/sha256/ab/abcd".to_owned(), "a blob"),
        ("runs/20261118T225500Z.json".to_owned(), "a run file"),
        (".kept".to_owned(), "a hidden file"),
    ] {
        std::fs::write(vault.join(file), text)?;
    }
    if !trouble.folder_absent {
        std::fs::create_dir_all(&folder)?;
        for name in seeded(trouble) {
            std::fs::write(folder.join(name), SEEDED_TEXT)?;
        }
    }
    if trouble.fail == Some("sealed") {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            folder.join(OLD_PACK),
            std::fs::Permissions::from_mode(0o000),
        )?;
    }
    for left in [STALE_WORK, OTHER_WORK] {
        std::fs::create_dir_all(home.join(".cache/bellwether").join(left).join("store"))?;
    }
    std::fs::write(stub.join("listed"), seeded(trouble).join("\n") + "\n")?;
    std::fs::write(textfile.join(prom), OLD_BACKUP_METRICS)?;
    std::fs::hard_link(textfile.join(prom), work.path().join("old-link"))?;
    executable(&stub.join("bin/docker"), BACKUP_DOCKER_STUB)?;
    executable(&stub.join("bin/mv"), MV_STUB)?;
    executable(&stub.join("bin/tar"), TAR_STUB)?;
    // `bx` matches the glob in an unsafe test value, so a check that expands globs admits it.
    let cwd = work.path().join("cwd");
    std::fs::create_dir_all(cwd.join("bx"))?;
    let flag = |set: bool| if set { "yes" } else { "no" };
    let mut command = Command::new(UNIT_SHELL);
    command
        .arg(repo().join("deploy/systemd/newsvault-backup"))
        .args(trouble.store)
        .current_dir(&cwd)
        .env_clear()
        .env("HOME", &home)
        // macOS keeps `sha256sum` in /sbin.
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin:/sbin", stub.join("bin").display()),
        )
        .env("NEWSVAULT_IMAGE", "newsvault:test")
        .env("NEWSVAULT_TEXTFILE_DIR", &textfile)
        .env("STUB_DIR", &stub)
        .env("STUB_FAIL", trouble.fail.unwrap_or("none"))
        .env("STUB_SHORT_WRITE", flag(trouble.short_write))
        .env("STUB_SLOW_WRITE", flag(trouble.terminated))
        .env("STUB_LISTING_LACKS_NEW", flag(trouble.listing_lacks_new))
        .env(
            "STUB_DOCKER_EXIT",
            trouble.docker_exit.unwrap_or(0).to_string(),
        )
        .env("STUB_PACK", trouble.pack.unwrap_or("0"))
        .stdin(Stdio::null());
    for (key, value) in env_template()? {
        if NC_SETTINGS.contains(&key.as_str()) {
            command.env(key, value);
        }
    }
    command.env("NEXTCLOUD_USER", NC_USER);
    match trouble.setting {
        Some((key, Some(value))) => command.env(key, value),
        Some((key, None)) => command.env_remove(key),
        None => &mut command,
    };
    let output = if trouble.terminated {
        terminate_during_write(&mut command, &stub.join("execs"))?
    } else {
        command.output()?
    };
    let execs: Vec<String> = lines_of(&stub.join("execs"))
        .into_iter()
        .map(|call| match call.starts_with(&format!("{EXEC} sh -c ")) {
            true => format!("{EXEC} {READ}"),
            false => call,
        })
        .collect();
    let written = |suffix: &str| {
        execs
            .iter()
            .filter(|call| call.starts_with(EXEC_STDIN))
            .filter_map(|call| call.rsplit('/').next())
            .filter_map(|staged| staged.strip_prefix('.'))
            .filter_map(|staged| staged.strip_suffix(".part"))
            .find(|staged| staged.ends_with(suffix))
            .unwrap_or_default()
            .to_owned()
    };
    let (name, pack) = (written(".tar.gz"), written(".tar"));
    let manifests = stub.join("manifests");
    let handed = [
        read_or_empty(&stub.join("have")),
        sorted_names(&manifests)
            .unwrap_or_default()
            .iter()
            .map(|name| format!("{name}: {}", read_or_empty(&manifests.join(name))))
            .collect(),
    ];
    Ok(Backed {
        exit: output.status.code(),
        output: format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        archive: std::fs::read(folder.join(&name)).unwrap_or_default(),
        name,
        pack,
        execs,
        docker_runs: lines_of(&stub.join("docker-runs")),
        handed,
        mv_args: lines_of(&stub.join("mv-args")),
        folder: sorted_names(&folder).unwrap_or_default(),
        metric: read_or_empty(&textfile.join(prom)),
        old_link: read_or_empty(&work.path().join("old-link")),
        textfile: sorted_names(&textfile)?,
        staging: sorted_names(&home.join(".cache/bellwether")).unwrap_or_default(),
    })
}

/// The archive's file members and the bytes of its `commit.sqlite3`, read with `tar`.
fn members(archive: &[u8]) -> Result<(Vec<String>, String), Box<dyn Error>> {
    let work = tempfile::TempDir::new()?;
    let (file, into) = (work.path().join("a.tar.gz"), work.path().join("into"));
    std::fs::create_dir(&into)?;
    std::fs::write(&file, archive)?;
    let listed = Command::new("tar").arg("-tzf").arg(&file).output()?;
    let unpacked = Command::new("tar")
        .arg("-xzf")
        .arg(&file)
        .arg("-C")
        .arg(&into)
        .status()?;
    let mut names: Vec<String> = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(|name| name.trim_start_matches("./").to_owned())
        .filter(|name| !name.ends_with('/'))
        .collect();
    names.sort();
    let log = if unpacked.success() {
        read_or_empty(&into.join("commit.sqlite3"))
    } else {
        String::new()
    };
    Ok((names, log))
}

fn sorted(names: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    names.sort();
    names
}

/// The folder's packs, each with its length and sha256, and its manifests, each under its own
/// name, are read and handed to `blobs pack`; the pack, its manifest
/// and one archive of the snapshot as `commit.sqlite3` with every other store file but the live
/// log, its journal, `LOCK` and the blob tree are each written to a hidden name, then renamed in
/// that order, scanned and looked up; then the oldest archives beyond 7 and a killed run's staging
/// files are deleted and the folder scanned again. No pack, manifest or whole-store archive goes.
#[test]
fn the_backup_writes_through_the_container_renames_scans_then_keeps_the_seven_newest() -> TestResult
{
    let backed = backup(Trouble::default())?;
    let (names, log) = members(&backed.archive)?;
    let (dir, name, pack) = (NC_DIR, &backed.name, &backed.pack);
    let manifest = format!("{pack}.manifest");
    let new = [pack.as_str(), manifest.as_str(), name.as_str()];
    let mut kept = new.to_vec();
    kept.extend(&COPIES[2..]);
    kept.extend(&OTHERS);
    let mut calls = vec![
        format!("{EXEC} mkdir -p -- {dir}"),
        format!("{EXEC} {READ}"),
        format!("{EXEC} {READ}"),
    ];
    calls.extend(new.map(|file| format!("{EXEC_STDIN} {WRITE} {dir}/.{file}.part")));
    calls.extend(new.map(|file| format!("{EXEC} mv -- {dir}/.{file}.part {dir}/{file}")));
    calls.push(format!("{EXEC} {NC_SCAN}"));
    calls.extend(new.map(|file| format!("{EXEC} {NC_KNOWN}/{file}")));
    calls.extend([
        format!("{EXEC} ls -1A -- {dir}"),
        format!(
            "{EXEC} rm -f -- {dir}/{} {dir}/{} {}",
            COPIES[0],
            COPIES[1],
            STALE_PARTS.map(|part| format!("{dir}/{part}")).join(" ")
        ),
        format!("{EXEC} {NC_SCAN}"),
    ]);
    assert_eq!(
        (
            backed.exit,
            backed.execs,
            backed.handed,
            names,
            log,
            backed.folder
        ),
        (
            Some(0),
            calls,
            [
                format!(
                    "{OLD_PACK} {} {}\n",
                    SEEDED_TEXT.len(),
                    const_hex::encode(Sha256::digest(SEEDED_TEXT))
                ),
                format!("{OLD_PACK}.manifest: {SEEDED_TEXT}")
            ],
            vec![
                ".kept".to_owned(),
                "commit.sqlite3".to_owned(),
                "runs/20261118T225500Z.json".to_owned(),
            ],
            SNAPSHOT_BYTES.to_owned(),
            sorted(&kept),
        ),
        "{}",
        backed.output
    );
    Ok(())
}

/// A night with no new blob writes the archive alone. A `blobs pack` exit 8 (a pack lost or
/// unrecorded) still writes everything and the metric, and the run exits 8 after a retention
/// that deleted the two oldest log archives and the staging leftovers as on any night; any other
/// exit of it ends the run with that status, nothing written and nothing deleted.
#[test]
fn the_pack_decides_what_is_written_and_its_exit_8_is_the_runs_after_the_copy_is_in() -> TestResult
{
    let mut got = Vec::new();
    for pack in ["none", "8", "4"] {
        let backed = backup(Trouble {
            pack: Some(pack),
            ..Trouble::default()
        })?;
        let writes = backed
            .execs
            .iter()
            .filter(|call| call.starts_with(EXEC_STDIN))
            .count();
        let left = |seeded: &[&str]| {
            let held = |name: &&&str| backed.folder.iter().any(|kept| kept == **name);
            seeded.iter().filter(held).count()
        };
        got.push((
            pack,
            backed.exit,
            writes,
            backed.folder.contains(&backed.name) && !backed.name.is_empty(),
            backed.metric != OLD_BACKUP_METRICS,
            backed.output.contains("no pack or manifest was deleted"),
            (left(&COPIES), left(&STALE_PARTS), left(&OTHERS)),
        ));
    }
    assert_eq!(
        got,
        vec![
            ("none", Some(0), 1, true, true, false, (6, 0, 8)),
            ("8", Some(8), 3, true, true, true, (6, 0, 8)),
            ("4", Some(4), 0, false, false, false, (8, 3, 8)),
        ]
    );
    Ok(())
}

/// From an absent folder to 8 copies before the run, the folder ends with the 7 newest, the new
/// copy among them; a run that deletes nothing scans once.
#[test]
fn the_folder_keeps_exactly_the_seven_newest_copies_whatever_it_held() -> TestResult {
    let mut got = Vec::new();
    for (copies, absent) in [(0, true), (5, false), (6, false), (7, false), (8, false)] {
        let backed = backup(Trouble {
            copies: Some(copies),
            folder_absent: absent,
            ..Trouble::default()
        })?;
        let scans = backed
            .execs
            .iter()
            .filter(|call| call.ends_with(NC_SCAN))
            .count();
        let archives = backed
            .folder
            .iter()
            .filter(|name| name.starts_with("bellwether-vault-log-"))
            .count();
        got.push((copies, backed.exit, archives, scans));
    }
    let newest = backup(Trouble {
        copies: Some(8),
        ..Trouble::default()
    })?;
    let manifest = format!("{}.manifest", newest.pack);
    let mut kept = vec![newest.name.as_str(), newest.pack.as_str(), &manifest];
    kept.extend(&COPIES[2..]);
    assert_eq!(
        (got, newest.folder),
        (
            vec![
                (0, Some(0), 1, 1),
                (5, Some(0), 6, 1),
                (6, Some(0), 7, 1),
                (7, Some(0), 7, 2),
                (8, Some(0), 7, 2),
            ],
            sorted(&kept)
        )
    );
    Ok(())
}

/// Every container call runs as `www-data`, only the write attaches stdin, and nothing runs
/// privileged, as root or through `sudo`.
#[test]
fn every_container_call_runs_as_www_data_and_only_the_write_reads_stdin() -> TestResult {
    let backed = backup(Trouble::default())?;
    let script = read("deploy/systemd/newsvault-backup")?;
    let prefixed = |prefix: &str| {
        let prefix = format!("{prefix} ");
        backed
            .execs
            .iter()
            .filter(|call| call.starts_with(&prefix))
            .count()
    };
    let forbidden = ["--privileged", "-u root", "--user root", "sudo", "-u 0"]
        .iter()
        .filter(|word| {
            script.contains(*word) || backed.execs.iter().any(|call| call.contains(*word))
        })
        .count();
    assert_eq!(
        (
            backed.exit,
            prefixed(EXEC) + prefixed(EXEC_STDIN) == backed.execs.len(),
            prefixed(EXEC_STDIN),
            prefixed(&format!("{EXEC_STDIN} {WRITE}")),
            forbidden
        ),
        (Some(0), true, 3, 3, 0)
    );
    Ok(())
}

/// A write whose byte count differs from the archive's size is never renamed: exit 7, its
/// staging file removed, no copy deleted, the last metric kept.
#[test]
fn a_short_write_is_never_renamed_and_its_staging_file_is_removed() -> TestResult {
    let backed = backup(Trouble {
        short_write: true,
        ..Trouble::default()
    })?;
    let renames = backed
        .execs
        .iter()
        .filter(|call| call.contains(" mv "))
        .count();
    assert_eq!(
        (
            backed.exit,
            renames,
            backed.folder,
            backed.metric,
            backed.output.contains("not renamed"),
        ),
        (
            Some(7),
            0,
            sorted(&seeded(Trouble::default())),
            OLD_BACKUP_METRICS.to_owned(),
            true
        ),
        "{}",
        backed.output
    );
    Ok(())
}

/// A failed mkdir, either read of the folder (the call, one pack nobody can read, manifests that
/// do not unpack), write, rename or scan, or a scan after which `occ info:file` does not find a
/// file, exits 7 naming its step; a `tar` that fails on the log archive exits 2. Each deletes no
/// copy, leaves no staging file of its own and keeps the last metric.
#[test]
fn a_failed_mkdir_write_rename_or_scan_exits_7_by_name_and_deletes_nothing() -> TestResult {
    let mut got = Vec::new();
    const READING: &str = "reading the packs";
    let steps = [
        ("mkdir", 7, "creating"),
        ("have", 7, READING),
        ("sealed", 7, READING),
        ("manifests", 7, READING),
        ("untar", 7, READING),
        ("archive", 2, ""),
        ("write", 7, "writing"),
        ("rename", 7, "renaming"),
        ("scan", 7, "files:scan"),
        ("known", 7, "does not know"),
    ];
    for (step, _, said) in steps {
        let backed = backup(Trouble {
            fail: Some(step),
            ..Trouble::default()
        })?;
        let copies_left = COPIES
            .iter()
            .filter(|copy| backed.folder.contains(&(**copy).to_owned()))
            .count();
        let staged = |name: &&String| name.starts_with('.') && name.ends_with(".part");
        got.push((
            step,
            backed.exit,
            copies_left,
            backed.folder.iter().filter(staged).count() > STALE_PARTS.len() + 1,
            backed.metric == OLD_BACKUP_METRICS,
            backed.output.contains(said),
        ));
    }
    let expected: Vec<_> = steps
        .iter()
        .map(|(step, exit, _)| (*step, Some(*exit), 8, false, true, true))
        .collect();
    assert_eq!(got, expected);
    Ok(())
}

/// The copy is in and scanned, so its metric is written; then a failed listing, a listing without
/// the copy, a failed deletion or a failed second scan exits 8 naming its step. The first two
/// delete nothing.
#[test]
fn a_failed_retention_exits_8_after_the_metric_and_a_bad_listing_deletes_nothing() -> TestResult {
    let mut got = Vec::new();
    for (trouble, said) in [
        (
            Trouble {
                fail: Some("list"),
                ..Trouble::default()
            },
            "failed; nothing deleted",
        ),
        (
            Trouble {
                listing_lacks_new: true,
                ..Trouble::default()
            },
            "does not end with",
        ),
        (
            Trouble {
                fail: Some("rm"),
                ..Trouble::default()
            },
            "deleting",
        ),
        (
            Trouble {
                fail: Some("rescan"),
                ..Trouble::default()
            },
            "after the deletion",
        ),
    ] {
        let backed = backup(trouble)?;
        let copies_left = COPIES
            .iter()
            .filter(|copy| backed.folder.contains(&(**copy).to_owned()))
            .count();
        got.push((
            backed.exit,
            copies_left,
            backed.folder.contains(&backed.name),
            backed.metric == OLD_BACKUP_METRICS,
            backed.output.contains(said),
        ));
    }
    assert_eq!(
        got,
        vec![
            (Some(8), 8, true, false, true),
            (Some(8), 8, true, false, true),
            (Some(8), 8, true, false, true),
            (Some(8), 6, true, false, true),
        ]
    );
    Ok(())
}

/// A copy whose name sorts after the new one (a clock that ran ahead, a file put there by hand)
/// would make the new copy the oldest: the run exits 8 naming it and deletes nothing.
#[test]
fn a_copy_sorting_after_the_new_one_stops_the_retention_and_deletes_nothing() -> TestResult {
    let backed = backup(Trouble {
        future_copy: true,
        ..Trouble::default()
    })?;
    let mut held: Vec<&str> = seeded(Trouble {
        future_copy: true,
        ..Trouble::default()
    });
    let manifest = format!("{}.manifest", backed.pack);
    held.extend([backed.name.as_str(), backed.pack.as_str(), &manifest]);
    assert_eq!(
        (
            backed.exit,
            backed.folder,
            backed.metric == OLD_BACKUP_METRICS,
            backed
                .output
                .contains(&format!("its newest copy is '{FUTURE_COPY}'")),
        ),
        (Some(8), sorted(&held), false, true),
        "{}",
        backed.output
    );
    Ok(())
}

/// SIGTERM during the write, as systemd's `TimeoutStartSec` sends it, still runs the `EXIT` trap
/// under dash: exit 130, the work directory gone, the staging file deleted in the container.
#[test]
fn a_terminated_run_exits_130_and_removes_its_work_directory_and_staging_file() -> TestResult {
    let backed = backup(Trouble {
        terminated: true,
        ..Trouble::default()
    })?;
    let removed = format!("{EXEC} rm -f -- {NC_DIR}/.{}.part", backed.pack);
    assert_eq!(
        (
            backed.exit,
            backed.staging,
            backed.pack.is_empty(),
            backed.execs.last() == Some(&removed),
        ),
        (Some(130), vec![OTHER_WORK.to_owned()], false, true),
        "{:?}",
        backed.execs
    );
    Ok(())
}

/// Each Nextcloud setting is refused by name before any docker call when unset, empty, relative
/// where a path must be absolute (or the reverse), holding `..`, an empty part, a trailing `/`, or
/// a character outside letters, digits, `.`, `_` and `-`; a safe value of another shape runs.
#[test]
fn an_unsafe_nextcloud_setting_is_refused_by_name_before_any_docker_call() -> TestResult {
    let unsafe_values: [(&str, Option<&str>); 19] = [
        ("NEXTCLOUD_CONTAINER", None),
        ("NEXTCLOUD_CONTAINER", Some("")),
        ("NEXTCLOUD_CONTAINER", Some("--privileged")),
        ("NEXTCLOUD_CONTAINER", Some("nextcloud/aio")),
        ("NEXTCLOUD_DATA", Some("mnt/ncdata")),
        ("NEXTCLOUD_DATA", Some("/mnt/../etc")),
        ("NEXTCLOUD_DATA", Some("/")),
        ("NEXTCLOUD_DATA", Some("/mnt/ncdata/")),
        ("NEXTCLOUD_USER", Some("..")),
        ("NEXTCLOUD_USER", Some("ncuser/files")),
        ("NEXTCLOUD_USER", Some("<nextcloud-user-id>")),
        ("NEXTCLOUD_FOLDER", Some("/Backups")),
        ("NEXTCLOUD_FOLDER", Some("Backups/../../etc")),
        ("NEXTCLOUD_FOLDER", Some("Backups//bellwether")),
        ("NEXTCLOUD_FOLDER", Some("Back ups")),
        ("NEXTCLOUD_FOLDER", Some("Backups/$(id)")),
        ("NEXTCLOUD_FOLDER", Some("Backups/b*")),
        ("NEXTCLOUD_FOLDER", Some("Backups/a\nb")),
        ("NEXTCLOUD_FOLDER", Some("Backups/.hidden")),
    ];
    let mut refused = Vec::new();
    for (key, value) in unsafe_values {
        let backed = backup(Trouble {
            setting: Some((key, value)),
            ..Trouble::default()
        })?;
        refused.push((
            key,
            value,
            backed.exit,
            backed.docker_runs.len() + backed.execs.len(),
            backed.output.contains(key),
        ));
    }
    let safe = backup(Trouble {
        setting: Some(("NEXTCLOUD_FOLDER", Some("Backups/bell_wether-2.x"))),
        ..Trouble::default()
    })?;
    let expected: Vec<_> = unsafe_values
        .iter()
        .map(|(key, value)| (*key, *value, Some(2), 0, true))
        .collect();
    assert_eq!(
        (
            refused,
            safe.exit,
            safe.execs
                .first()
                .cloned()
                .unwrap_or_default()
                .ends_with(&format!("{NC_DATA}/ncuser/files/Backups/bell_wether-2.x"))
        ),
        (expected, Some(0), true)
    );
    Ok(())
}

/// The metric is the archive's size, the bytes of every pack in the folder and the snapshot's
/// time, written after the scan to a hidden
/// non-`.prom` file beside `newsvault-backup.prom` and renamed onto it: the old inode keeps the
/// old text.
#[test]
fn the_backup_writes_its_metric_through_a_hidden_file_renamed_after_the_scan() -> TestResult {
    let backed = backup(Trouble::default())?;
    let at: Option<i64> = backed
        .metric
        .lines()
        .find_map(|line| line.strip_prefix("newsvault_backup_last_success_timestamp_seconds "))
        .and_then(|value| value.parse().ok());
    let hidden = moved_beside(&backed.mv_args, BACKUP_PROM);
    assert_eq!(
        (
            backed.metric.contains(&format!(
                "newsvault_backup_last_success_bytes {}\n",
                backed.archive.len()
            )),
            backed.metric.contains(&format!(
                "newsvault_backup_packs_bytes {}\n",
                SEEDED_TEXT.len() + "a pack".len()
            )),
            backed.archive.is_empty(),
            at.is_some_and(|at| (Utc::now().timestamp() - at).abs() < AT_TOLERANCE_S),
            backed.old_link,
            hidden,
            backed.textfile,
        ),
        (
            true,
            true,
            false,
            true,
            OLD_BACKUP_METRICS.to_owned(),
            true,
            vec![BACKUP_PROM.to_owned()]
        ),
        "{}",
        backed.metric
    );
    Ok(())
}

/// Whether `mv`'s one move put a dot-file beside `target`, named for it plus a suffix the
/// collector skips, onto `target`.
fn moved_beside(args: &[String], target: &str) -> bool {
    let paths: Vec<&Path> = args
        .iter()
        .filter(|word| !word.starts_with('-'))
        .map(Path::new)
        .collect();
    let name = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let [from, to] = paths.as_slice() else {
        return false;
    };
    from.parent() == to.parent()
        && name(to).as_deref() == Some(target)
        && name(from).is_some_and(|from| {
            from.starts_with(&format!(".{target}.")) && !from.ends_with(".prom")
        })
}

/// A refused snapshot ends the run with the snapshot's exit and no container call.
#[test]
fn a_refused_snapshot_stops_before_any_container_call() -> TestResult {
    let refused = backup(Trouble {
        docker_exit: Some(7),
        ..Trouble::default()
    })?;
    assert_eq!(
        (refused.exit, refused.execs, refused.metric),
        (Some(7), Vec::<String>::new(), OLD_BACKUP_METRICS.to_owned())
    );
    Ok(())
}

/// The work directory under `~/.cache/bellwether` holds a whole snapshot, pack and archive; every
/// run, a failed one included, removes its own and the one a killed run of this store left, and
/// leaves the other store's.
#[test]
fn every_run_removes_its_staging_copy_whether_it_succeeds_or_fails() -> TestResult {
    let mut left = Vec::new();
    for trouble in [
        Trouble::default(),
        Trouble {
            fail: Some("write"),
            ..Trouble::default()
        },
        Trouble {
            short_write: true,
            ..Trouble::default()
        },
        Trouble {
            fail: Some("scan"),
            ..Trouble::default()
        },
        Trouble {
            listing_lacks_new: true,
            ..Trouble::default()
        },
        Trouble {
            docker_exit: Some(7),
            ..Trouble::default()
        },
    ] {
        let backed = backup(trouble)?;
        left.push((backed.exit, backed.staging));
    }
    let exits: Vec<Option<i32>> = left.iter().map(|(exit, _)| *exit).collect();
    assert_eq!(
        (
            exits,
            left.iter().all(|(_, staging)| *staging == [OTHER_WORK])
        ),
        (
            vec![Some(0), Some(7), Some(7), Some(7), Some(8), Some(7)],
            true
        )
    );
    Ok(())
}

/// The snapshot's container and the pack's, one name: removed, never pulled, read-only, no
/// network, no capability, the store mounted read-only and only the work directory writable.
#[test]
fn the_backup_container_reads_the_store_read_only_with_no_network() -> TestResult {
    let backed = backup(Trouble::default())?;
    let mut got = Vec::new();
    for run in &backed.docker_runs {
        let (flags, command) = run.split_at(run.find(" newsvault:test ").unwrap_or_default());
        let mounts: Vec<&str> = flags
            .split(' ')
            .filter_map(|word| word.strip_prefix("type=bind,src="))
            .map(|mount| mount.split_once(",dst=").map_or(mount, |(_, dst)| dst))
            .collect();
        let flags = flags
            .split(' ')
            .filter(|word| !word.starts_with("type=bind,src=") && !word.contains(':'))
            .collect::<Vec<&str>>()
            .join(" ");
        got.push((flags, mounts, command.trim().to_owned()));
    }
    let shape = |command: String| {
        (
            "run --rm --name newsvault-backup --pull never --user --read-only --network none \
             --cap-drop ALL --security-opt no-new-privileges --mount --mount"
                .to_owned(),
            vec!["/vault,readonly", "/out"],
            command,
        )
    };
    assert_eq!(
        got,
        vec![
            shape(
                "newsvault:test snapshot --out /out/commit.sqlite3 --non-interactive --format json"
                    .to_owned()
            ),
            shape(format!(
                "newsvault:test blobs pack --log /out/commit.sqlite3 --have /out/have --manifests \
                 /out/manifests --out /out/{} --non-interactive --format json",
                backed.pack
            )),
        ]
    );
    Ok(())
}

/// One `newsvault-unit-result collect` run with systemd's three variables, as `(value lines, the
/// old inode's text, whether mv moved a hidden file beside the target)`.
fn unit_result(
    service: &str,
    code: &str,
    status: &str,
) -> Result<(String, String, bool), Box<dyn Error>> {
    let work = tempfile::TempDir::new()?;
    let (stub, textfile) = (work.path().join("stub"), work.path().join("textfile"));
    std::fs::create_dir_all(stub.join("bin"))?;
    std::fs::create_dir(&textfile)?;
    let target = textfile.join("newsvault-collect-result.prom");
    std::fs::write(&target, OLD_METRICS)?;
    std::fs::hard_link(&target, work.path().join("old-link"))?;
    executable(&stub.join("bin/mv"), MV_STUB)?;
    let output = Command::new("/bin/sh")
        .arg(repo().join("deploy/systemd/newsvault-unit-result"))
        .arg("collect")
        .env_clear()
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", stub.join("bin").display()),
        )
        .env("NEWSVAULT_TEXTFILE_DIR", &textfile)
        .env("SERVICE_RESULT", service)
        .env("EXIT_CODE", code)
        .env("EXIT_STATUS", status)
        .env("STUB_DIR", &stub)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    let hidden = moved_beside(
        &lines_of(&stub.join("mv-args")),
        "newsvault-collect-result.prom",
    );
    let values = read_or_empty(&target)
        .lines()
        .filter(|line| !line.starts_with('#') && !line.contains("_timestamp_seconds"))
        .collect::<Vec<&str>>()
        .join(" ");
    Ok((values, read_or_empty(&work.path().join("old-link")), hidden))
}

/// systemd's `SERVICE_RESULT` as success, its `EXIT_STATUS` as the status for an exited process and
/// -1 for a signalled one, through a hidden file renamed onto the target.
#[test]
fn the_unit_result_names_success_and_the_exit_status_through_a_renamed_hidden_file() -> TestResult {
    let mut got = Vec::new();
    for (service, code, status) in [
        ("success", "exited", "0"),
        ("success", "exited", "8"),
        ("exit-code", "exited", "2"),
        ("timeout", "killed", "TERM"),
    ] {
        got.push(unit_result(service, code, status)?);
    }
    let expected = |success: u8, status: &str| {
        (
            format!(
                "newsvault_unit_result_success{{unit=\"collect\"}} {success} \
                 newsvault_unit_exit_status{{unit=\"collect\"}} {status}"
            ),
            OLD_METRICS.to_owned(),
            true,
        )
    };
    assert_eq!(
        got,
        vec![
            expected(1, "0"),
            expected(1, "8"),
            expected(0, "2"),
            expected(0, "-1"),
        ]
    );
    Ok(())
}

/// The scripts that write node-exporter textfiles, each with the arguments its unit passes.
const TEXTFILE_SCRIPTS: [(&str, &[&str]); 7] = [
    ("deploy/systemd/newsvault-backup", &["modelgate"]),
    ("deploy/systemd/modelgate-shadow", &[]),
    ("deploy/systemd/newsvault-watchdog", &[]),
    ("deploy/systemd/newsvault-unit-result", &["collect"]),
    ("deploy/systemd/newsvault-backup", &[]),
    ("deploy/systemd/filingvault-coverage", &[]),
    ("deploy/systemd/marketvault-coverage", &[]),
];

/// The template's textfile directory is a placeholder, since installs differ: each script refuses
/// it by name with exit 2 before docker runs or a file is written. Mutations 2026-11-19, each
/// script's check removed and the template a path again: each red.
#[test]
fn the_templates_textfile_placeholder_is_refused_by_every_script_before_it_runs() -> TestResult {
    let template = env_template()?;
    let placeholder = template
        .iter()
        .find(|(key, _)| key == "NEWSVAULT_TEXTFILE_DIR")
        .map(|(_, value)| value.clone())
        .ok_or("the template sets no NEWSVAULT_TEXTFILE_DIR")?;
    let mut seen = Vec::new();
    for (script, args) in TEXTFILE_SCRIPTS {
        let work = tempfile::TempDir::new()?;
        let (stub, cwd, home) = (
            work.path().join("bin"),
            work.path().join("cwd"),
            work.path().join("home"),
        );
        for dir in [&stub, &cwd, &home.join(".bellwether/vault")] {
            std::fs::create_dir_all(dir)?;
        }
        let called = work.path().join("docker-called");
        executable(
            &stub.join("docker"),
            &format!("#!/bin/sh\ntouch '{}'\n", called.display()),
        )?;
        let text = read(script)?.replace(
            WATCHDOG_DOCKER,
            &format!("{} run", stub.join("docker").display()),
        );
        let copy = work.path().join("script");
        std::fs::write(&copy, text)?;
        let mut command = Command::new(UNIT_SHELL);
        command
            .arg(&copy)
            .args(args)
            .current_dir(&cwd)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", stub.display()))
            .env("NEWSVAULT_IMAGE", "newsvault:test")
            .env("SERVICE_RESULT", "success")
            .stdin(Stdio::null());
        for (key, value) in &template {
            command.env(key, value);
        }
        command.env("NEXTCLOUD_USER", NC_USER);
        let output = command.output()?;
        seen.push((
            script,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr).contains("NEWSVAULT_TEXTFILE_DIR"),
            called.exists(),
            sorted_names(&cwd)?,
        ));
    }
    let expected: Vec<_> = TEXTFILE_SCRIPTS
        .iter()
        .map(|(script, _)| (*script, Some(2), true, false, Vec::<String>::new()))
        .collect();
    assert_eq!((placeholder.starts_with('/'), seen), (false, expected));
    Ok(())
}

/// The roster fetch's bound: SEC's patience for each of its requests plus the margin, derived,
/// never fitted. Exit 8 fails it: a partial roster day is lost and `NewsvaultRosterFailed` says so.
/// Its whole argument list is read: a `--dry-run` there exits 0 daily and keeps no copy.
#[test]
fn the_roster_bound_is_each_requests_patience_plus_two_minutes_and_exit_8_fails() -> TestResult {
    let unit = read("deploy/systemd/newsvault-roster.service")?;
    let patience = TimeDelta::from_std(newsvault::cmd_roster::transport().timeouts.global)?;
    let args = container_args(&unit);
    assert_eq!(
        (
            integers(&unit_values(&unit, "TimeoutStartSec")),
            unit_values(&unit, "SuccessExitStatus").len(),
            unit_values(&unit, "Restart").len(),
            usize::try_from(ROSTER_REQUESTS)? == newsvault::cmd_roster::FILES.len() + 1,
            args,
        ),
        (
            vec![(patience * ROSTER_REQUESTS + TIMEOUT_MARGIN).num_seconds()],
            0,
            0,
            true,
            [
                "roster",
                "fetch",
                "--pace-root",
                "/shared",
                "--non-interactive",
                "--format",
                "json",
            ]
            .map(str::to_owned)
            .to_vec(),
        )
    );
    Ok(())
}

/// The roster runs once a day inside a gap the collect slots leave, as the backup does, never in
/// the backup's own window, never run late.
#[test]
fn the_roster_runs_once_a_day_inside_a_gap_the_collect_runs_and_the_backup_leave() -> TestResult {
    let timer = read("deploy/systemd/newsvault-roster.timer")?;
    let bound = integers(&unit_values(
        &read("deploy/systemd/newsvault-roster.service")?,
        "TimeoutStartSec",
    ));
    let backup_at = daily_times(&read("deploy/systemd/newsvault-backup.timer")?);
    let backup_bound = integers(&unit_values(
        &read("deploy/systemd/newsvault-backup.service")?,
        "TimeoutStartSec",
    ));
    let gaps = gaps(derived_timeout()? + DEFAULT_TIMEOUT_STOP_S);
    let mut fitting = Vec::new();
    for (at, bound) in daily_times(&timer).iter().flatten().zip(&bound) {
        let end = at + bound + DEFAULT_TIMEOUT_STOP_S;
        let in_gap = gaps.iter().any(|(from, next)| *from <= *at && end <= *next);
        let meets_backup = backup_at
            .iter()
            .flatten()
            .zip(&backup_bound)
            .any(|(start, run)| *at < start + run + DEFAULT_TIMEOUT_STOP_S && *start < end);
        fitting.push((in_gap, meets_backup));
    }
    assert_eq!(
        (
            fitting,
            unit_values(&timer, "AccuracySec"),
            unit_values(&timer, "RandomizedDelaySec").len(),
            unit_values(&timer, "Persistent").len(),
        ),
        (vec![(true, false)], vec!["1s".to_owned()], 0, 0)
    );
    Ok(())
}

/// One daily interval plus one run's bound: the stamp is written when a run ends, so the longest
/// quiet stretch between two runs that both ran is a day plus one run's bound.
#[test]
fn the_roster_missed_threshold_is_one_daily_interval_plus_one_runs_bound() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let bound = integers(&unit_values(
        &read("deploy/systemd/newsvault-roster.service")?,
        "TimeoutStartSec",
    ));
    assert_eq!(
        (
            threshold(&rules, "NewsvaultRosterMissed"),
            daily_times(&read("deploy/systemd/newsvault-roster.timer")?).len(),
        ),
        (
            bound
                .first()
                .map(|bound| DAY_S + bound + DEFAULT_TIMEOUT_STOP_S),
            1
        )
    );
    Ok(())
}

/// A shell constant `name=<integer>` at the start of a script's line.
fn script_constant(script: &str, name: &str) -> Option<i64> {
    let prefix = format!("{name}=");
    script
        .lines()
        .find_map(|line| line.strip_prefix(&prefix)?.parse().ok())
}

/// The shadow timer's firings in a day, as seconds after 00:00 UTC: one `*-*-* *:MM,MM:00 UTC`.
fn shadow_firings(timer: &str) -> Vec<i64> {
    let minutes: Vec<i64> = match unit_values(timer, "OnCalendar").as_slice() {
        [line] => line
            .strip_prefix("*-*-* *:")
            .and_then(|rest| rest.strip_suffix(":00 UTC"))
            .map(|list| list.split(',').filter_map(|m| m.parse().ok()).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    (0..24)
        .flat_map(|hour| minutes.iter().map(move |minute| hour * 3_600 + minute * 60))
        .collect()
}

/// The cut holds the store lock the collect, backup and roster units take without waiting, so it
/// is released (the cut's bound plus its kill grace, 210 s) before the nearest of their starts
/// (01:20's roster, 240 s after 01:16). No firing falls inside a 30-minute slot's collect window
/// (slot + 15 min); 8 a day fall inside a 90-minute slot's (slot + 45 min) and exit 7 if that
/// collect is still running.
#[test]
fn the_shadow_fires_every_30_minutes_and_frees_the_store_lock_before_any_other_start() -> TestResult
{
    let timer = read("deploy/systemd/modelgate-shadow.timer")?;
    let script = read("deploy/systemd/modelgate-shadow")?;
    let firings = shadow_firings(&timer);
    let held = script_constant(&script, "cut_bound")
        .zip(script_constant(&script, "cut_kill"))
        .map(|(bound, kill)| bound + kill);
    let slots: Vec<(i64, i64)> = SLOTS
        .iter()
        .map(|slot| {
            let start = i64::from(slot.hour) * 3_600 + i64::from(slot.minute) * 60;
            (start, slot.period_minutes * 60 / 2)
        })
        .collect();
    let mut starts: Vec<i64> = slots.iter().map(|(start, _)| *start).collect();
    for timer in ["newsvault-backup.timer", "newsvault-roster.timer"] {
        starts.extend(
            daily_times(&read(&format!("deploy/systemd/{timer}"))?)
                .iter()
                .flatten(),
        );
    }
    let nearest = firings
        .iter()
        .flat_map(|fired| {
            starts
                .iter()
                .map(move |start| (start - fired).rem_euclid(DAY_S))
        })
        .min();
    let (mut in_peak_window, mut in_off_peak_window) = (0, 0);
    for fired in &firings {
        let running = slots.iter().find(|(start, half)| {
            let since = (fired - start).rem_euclid(DAY_S);
            since < *half
        });
        match running {
            Some((_, half)) if *half == SHADOW_INTERVAL_S / 2 => in_peak_window += 1,
            Some(_) => in_off_peak_window += 1,
            None => {}
        }
    }
    let spaced = firings
        .windows(2)
        .all(|pair| matches!(pair, [early, late] if late - early == SHADOW_INTERVAL_S));
    assert_eq!(
        (
            firings.len(),
            spaced,
            in_peak_window,
            in_off_peak_window,
            nearest,
            held,
            nearest > held,
            unit_values(&timer, "AccuracySec"),
            unit_values(&timer, "RandomizedDelaySec").len(),
            unit_values(&timer, "Persistent").len(),
            unit_values(&timer, "WantedBy"),
        ),
        (
            48,
            true,
            0,
            8,
            Some(240),
            Some(210),
            true,
            vec!["1s".to_owned()],
            0,
            0,
            vec!["timers.target".to_owned()]
        )
    );
    Ok(())
}

/// Exit 7 leaves the unit successful, so only `ModelgateShadowFailed`'s exits fail it; a hung
/// run is stopped, its stop timeout included, before the next firing, which an active unit would
/// swallow; a timed-out run's two containers are removed by name.
#[test]
fn the_shadow_unit_succeeds_on_exit_7_records_its_result_and_ends_before_its_next_firing(
) -> TestResult {
    let unit = read("deploy/systemd/modelgate-shadow.service")?;
    let ends_in_time: Vec<bool> = integers(&unit_values(&unit, "TimeoutStartSec"))
        .iter()
        .map(|start| start + DEFAULT_TIMEOUT_STOP_S < SHADOW_INTERVAL_S)
        .collect();
    assert_eq!(
        (
            unit_values(&unit, "ExecStart"),
            unit_values(&unit, "ExecStartPre"),
            unit_values(&unit, "ExecStopPost"),
            unit_values(&unit, "SuccessExitStatus"),
            unit_values(&unit, "Restart").len(),
            unit_values(&unit, "TimeoutStopSec").len(),
            ends_in_time,
        ),
        (
            vec![format!("{SCRIPTS}/modelgate-shadow")],
            vec![NTP_CHECK.to_owned()],
            vec![
                result_line("shadow"),
                format!("-{}", removal("modelgate-shadow-cut")),
                format!("-{}", removal("modelgate-shadow")),
            ],
            vec!["7".to_owned()],
            0,
            0,
            vec![true]
        )
    );
    Ok(())
}

/// Each modelgate alert keeps a case that expects it quiet and one that expects it firing, and the
/// gate copy's stale alert one that fires with its stamp never written.
#[test]
fn each_modelgate_alert_has_a_quiet_and_a_firing_promtool_case() -> TestResult {
    let expected = [
        "ShadowFailed",
        "ShadowStale",
        "ShadowCostCapReached",
        "ShadowSpendNearTotalCap",
        "ShadowTotalCapRunwayShort",
        "BackupStale",
        "BackupFailed",
    ];
    assert_eq!(held_both_ways("Modelgate")?, expected);
    let never_written = rule_cases()?
        .split("\n  - interval:")
        .filter(|group| !group.contains(GATE_BACKUP_FAMILIES[0]))
        .any(|group| {
            holds(
                &trimmed(group),
                &["alertname: ModelgateBackupStale", "exp_alerts:"],
            )
        });
    assert!(never_written);
    Ok(())
}

/// Two intervals plus one run's bound: the stamp is written when a run ends at exit 0, so one
/// retried exit 7 between two full-length runs stays quiet.
#[test]
fn the_shadow_staleness_threshold_is_two_intervals_plus_one_runs_bound() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let unit = read("deploy/systemd/modelgate-shadow.service")?;
    let bound = integers(&unit_values(&unit, "TimeoutStartSec"));
    assert_eq!(
        (threshold(&rules, "ModelgateShadowStale"), bound.len()),
        (
            bound
                .first()
                .map(|bound| 2 * SHADOW_INTERVAL_S + bound + DEFAULT_TIMEOUT_STOP_S),
            1
        )
    );
    Ok(())
}

/// Section 8 row MG19. The copy holds the shadow lock only between its start and its wait plus
/// the snapshot's bound and kill grace, and no shadow firing falls inside that; the wait outlasts
/// the hard bound of the run fired before it, so only a run by hand makes it give up. The unit's
/// own bound is past that hold. Its staleness threshold is the vault backup's: two daily
/// intervals plus one run's bound.
#[test]
fn the_gate_backup_holds_the_shadow_lock_between_two_firings_and_outwaits_a_timer_run() -> TestResult
{
    let timer = read("deploy/systemd/modelgate-backup.timer")?;
    let unit = read("deploy/systemd/modelgate-backup.service")?;
    let script = read("deploy/systemd/newsvault-backup")?;
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let shadow = read("deploy/systemd/modelgate-shadow.service")?;
    let firings = shadow_firings(&read("deploy/systemd/modelgate-shadow.timer")?);
    let constant = |name| script_constant(&script, name).unwrap_or(i64::MAX);
    let wait = constant("lock_wait");
    let held_until = wait + constant("snapshot_bound") + constant("snapshot_kill");
    let run_bound = integers(&unit_values(&shadow, "TimeoutStartSec"))
        .first()
        .map_or(i64::MAX, |bound| bound + DEFAULT_TIMEOUT_STOP_S);
    let starts = daily_times(&timer);
    let fits: Vec<(Option<i64>, bool)> = starts
        .iter()
        .flatten()
        .map(|start| {
            let since = |fired: &i64| (start - fired).rem_euclid(DAY_S);
            let until = |fired: &i64| (fired - start).rem_euclid(DAY_S);
            (
                firings.iter().map(until).min(),
                firings.iter().all(|fired| run_bound - since(fired) <= wait)
                    && firings.iter().all(|fired| until(fired) > held_until),
            )
        })
        .collect();
    let bound = integers(&unit_values(&unit, "TimeoutStartSec"));
    assert_eq!(
        (
            fits,
            held_until,
            unit_values(&unit, "ExecStart"),
            unit_values(&unit, "ExecStopPost"),
            unit_values(&unit, "SuccessExitStatus").len() + unit_values(&unit, "Restart").len(),
            unit_values(&timer, "AccuracySec"),
            unit_values(&timer, "RandomizedDelaySec").len()
                + unit_values(&timer, "Persistent").len(),
            threshold(&rules, "ModelgateBackupStale"),
            bound.first().is_some_and(|bound| *bound > held_until),
            unit_values(&timer, "WantedBy"),
        ),
        (
            vec![(Some(960), true)],
            930,
            vec![format!("{SCRIPTS}/newsvault-backup modelgate")],
            vec![
                result_line("gatebackup"),
                format!("-{}", removal("modelgate-backup")),
                format!("-{}", removal("modelgate-backup-verify")),
            ],
            0,
            vec!["1s".to_owned()],
            0,
            bound
                .first()
                .map(|bound| 2 * DAY_S + bound + DEFAULT_TIMEOUT_STOP_S),
            true,
            vec!["timers.target".to_owned()],
        )
    );
    Ok(())
}

/// One image, two binaries: the Dockerfile builds and copies `modelgate` and its question file,
/// and each image job dry-runs it as the wrapper starts it; that run happens only in CI.
#[test]
fn the_image_carries_modelgate_and_its_question_file_and_each_image_job_dry_runs_it() -> TestResult
{
    let dockerfile = trimmed(&read("Dockerfile")?);
    let image = read(".github/workflows/image.yml")?;
    let held = |line: &str| dockerfile.contains(&line.to_owned());
    let smoked: Vec<bool> = ["build", "publish"]
        .iter()
        .map(|name| {
            job(&image, name).iter().any(|line| {
                line.contains(MODELGATE_SMOKE.0)
                    && line.contains("-- /usr/local/bin/modelgate shadow run")
                    && line.contains(
                        "--questions /usr/share/bellwether/questions/ripple-shadow-3.json",
                    )
                    && line.ends_with(MODELGATE_SMOKE.1)
            })
        })
        .collect();
    let template = env_template()?;
    let questions: Vec<&str> = template
        .iter()
        .filter(|(key, _)| key == "MODELGATE_QUESTIONS")
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(
        (
            held(IMAGE_BUILDS),
            held(IMAGE_BINARIES),
            held(
                "COPY services/modelgate/questions/ripple-shadow-3.json \
                 /usr/share/bellwether/questions/"
            ),
            smoked,
            questions,
        ),
        (
            true,
            true,
            true,
            vec![true, true],
            vec!["/usr/share/bellwether/questions/ripple-shadow-3.json"]
        )
    );
    Ok(())
}

const FILINGS_COLLECT: &str = "deploy/systemd/filingvault-collect.service";
const FILINGS_BACKUP: &str = "deploy/systemd/filingvault-backup.service";
/// The filings units' host lock (architecture.md section 12.2), never `STORE_LOCK`.
const FILINGS_LOCK: &str =
    "/usr/bin/flock --nonblock --conflict-exit-code 7 %t/bellwether-filingvault.lock";
const FILINGS_SHARED: &str = "/usr/share/bellwether/filingvault";

/// One integer value of `key` in a unit, or `None` unless there is exactly one.
fn only(unit: &str, key: &str) -> Option<i64> {
    match integers(&unit_values(unit, key)).as_slice() {
        [value] => Some(*value),
        _ => None,
    }
}

/// The value after `option` among a unit's container words.
fn option_value(words: &[String], option: &str) -> Option<i64> {
    words
        .iter()
        .skip_while(|word| *word != option)
        .nth(1)
        .and_then(|value| value.parse().ok())
}

/// What a store's unit runs: the words before the image, the container's name and the words after
/// the image; the lines before and after the run, the exits it succeeds on, its `Restart=` lines.
#[derive(Debug, PartialEq)]
struct UnitRun {
    shape: String,
    name: Option<String>,
    args: String,
    before: Vec<String>,
    after: Vec<String>,
    succeeds: Vec<String>,
    restarts: usize,
}

fn unit_run(path: &str) -> Result<UnitRun, Box<dyn Error>> {
    let unit = read(path)?;
    let (shape, name) = container_shape(&unit);
    Ok(UnitRun {
        shape: shape.join(" "),
        name,
        args: container_args(&unit).join(" "),
        before: unit_values(&unit, "ExecStartPre"),
        after: unit_values(&unit, "ExecStopPost"),
        succeeds: unit_values(&unit, "SuccessExitStatus"),
        restarts: unit_values(&unit, "Restart").len(),
    })
}

/// The filings collect: the filings lock and its own container name, the store and the pace root
/// mounted as the news collect mounts them, filingvault behind `--entrypoint`, a synced clock,
/// exit 8 a success, no restart, and the result written first. Mutations 2026-12-01, each red
/// here: the NTP check dropped; the unit given `STORE_LOCK`.
#[test]
fn the_filings_collect_runs_filingvault_under_its_own_lock_on_a_synced_clock() -> TestResult {
    let shape = format!(
        "{FILINGS_LOCK} /usr/bin/docker run --rm --name <name> --pull never --user %U:%G \
         --read-only --tmpfs /tmp:rw,size=16m --cap-drop ALL --security-opt no-new-privileges \
         --cgroupns private --mount type=bind,src=%h/.bellwether/filingvault,dst=/filingvault \
         --mount type=bind,src=%h/.bellwether/shared,dst=/shared {CONTACT_MOUNT} \
         --env BELLWETHER_FEED_CONTACT_FILE=/run/secrets/feed-contact \
         --entrypoint /usr/bin/tini"
    );
    let args = format!(
        "-- /usr/local/bin/filingvault filings collect --store /filingvault --pace-root /shared \
         --rules {FILINGS_SHARED}/filingvault.rules.json \
         --lag-policy {FILINGS_SHARED}/observation-lag.json \
         --deadline-after 7080 --non-interactive --format json"
    );
    assert_eq!(
        unit_run(FILINGS_COLLECT)?,
        UnitRun {
            shape,
            name: Some("filingvault-collect".to_owned()),
            args,
            before: vec![NTP_CHECK.to_owned()],
            after: vec![
                result_line("filings"),
                format!("-{}", removal("filingvault-collect")),
                format!("-{SCRIPTS}/filingvault-coverage"),
            ],
            succeeds: vec!["8".to_owned()],
            restarts: 0,
        }
    );
    Ok(())
}

const MARKET_COLLECT: &str = "deploy/systemd/marketvault-collect.service";
/// The market units' host lock (architecture.md section 13.6).
const MARKET_LOCK: &str =
    "/usr/bin/flock --nonblock --conflict-exit-code 7 %t/bellwether-marketvault.lock";
const MARKET_SHARED: &str = "/usr/share/bellwether/marketvault";
/// The vendor's key as a file, read-only, and the variable that names it: never its value.
const MARKET_KEY: &str = "--mount type=bind,src=%h/.config/bellwether/massive-key,\
     dst=/run/secrets/massive-key,readonly --env MASSIVE_API_KEY_FILE=/run/secrets/massive-key";
/// `%%a` reaches the shell as `%a`: systemd reads a single `%` as its own specifier.
const MARKET_STORE_CHECK: &str = "/bin/sh -c 'test \"$$(stat -L -c %%a \
     %h/.bellwether/marketvault)\" = 700 || \
     { echo \"the market store is not a directory of mode 0700\" >&2; exit 1; }'";

/// The market collect, word for word: its own lock and container name, the store, the pace root
/// and the key file mounted, a synced clock and a closed store directory first, exit 8 a success,
/// no restart, the result written first. The mutations: architecture.md section 13.8.
#[test]
fn the_market_collect_runs_marketvault_under_its_own_lock_with_the_key_file_mounted() -> TestResult
{
    let shape = format!(
        "{MARKET_LOCK} /usr/bin/docker run --rm --name <name> --pull never --user %U:%G \
         --read-only --tmpfs /tmp:rw,size=16m --cap-drop ALL --security-opt no-new-privileges \
         --mount type=bind,src=%h/.bellwether/marketvault,dst=/marketvault \
         --mount type=bind,src=%h/.bellwether/shared,dst=/shared {MARKET_KEY} \
         --entrypoint /usr/bin/tini"
    );
    let args = format!(
        "-- /usr/local/bin/marketvault sessions collect --store /marketvault --pace-root /shared \
         --calendar {MARKET_SHARED}/sessions.json \
         --deadline-after 7080 --non-interactive --format json"
    );
    assert_eq!(
        unit_run(MARKET_COLLECT)?,
        UnitRun {
            shape,
            name: Some("marketvault-collect".to_owned()),
            args,
            before: vec![NTP_CHECK.to_owned(), MARKET_STORE_CHECK.to_owned()],
            after: vec![
                result_line("market"),
                format!("-{}", removal("marketvault-collect")),
                format!("-{SCRIPTS}/marketvault-coverage"),
            ],
            succeeds: vec!["8".to_owned()],
            restarts: 0,
        }
    );
    Ok(())
}

/// Each vault's daily collect and its firing, in seconds after 00:00 UTC: 06:10 (FV-Q8) and 10:10
/// (architecture.md section 13.6).
const VAULT_COLLECTS: [(&str, i64); 2] = [
    ("filingvault-collect", 6 * 3_600 + 10 * 60),
    ("marketvault-collect", 10 * 3_600 + 10 * 60),
];

/// Each vault's collect fires once a day, on the second and never late, is bounded at 7,200 s and
/// 300 s to stop, inside which its coverage script's bound and kill grace end, and reserves no
/// request in the last `TIMEOUT_MARGIN` before its start bound.
#[test]
fn each_vault_collect_fires_once_a_day_and_stops_asking_two_minutes_before_its_bound() -> TestResult
{
    for (name, fires) in VAULT_COLLECTS {
        let unit = read(&format!("deploy/systemd/{name}.service"))?;
        let unit = section(&unit, "Service");
        let timer = read(&format!("deploy/systemd/{name}.timer"))?;
        let start = only(&unit, "TimeoutStartSec");
        let deadline = option_value(&container_args(&unit), "--deadline-after");
        let coverage = read(&format!(
            "deploy/systemd/{}",
            name.replace("collect", "coverage")
        ))?;
        assert_eq!(
            (
                daily_times(&timer),
                unit_values(&timer, "Persistent").len(),
                unit_values(&timer, "AccuracySec"),
                start,
                only(&unit, "TimeoutStopSec"),
                start
                    .zip(deadline)
                    .map(|(start, deadline)| start - deadline),
                script_constant(&coverage, "bound"),
                script_constant(&coverage, "kill_after"),
            ),
            (
                vec![Some(fires)],
                0,
                vec!["1s".to_owned()],
                Some(7_200),
                Some(300),
                Some(TIMEOUT_MARGIN.num_seconds()),
                Some(240),
                Some(20),
            ),
            "{name}"
        );
    }
    Ok(())
}

/// Each vault's units against its alerts. The missed and the stale-gauges thresholds are one day
/// plus the collect's start and stop bounds; the backup fires once a day, on the second and never
/// late, after the collect's hard bound, and its stale threshold is two days plus its run's bound
/// and systemd's stop timeout. `MarketvaultCollectFailed` reads 4 days plus the run's bounds
/// (`marketvault::plan`'s tests hold the 4) and waits longer than the gauges may come late.
#[test]
fn the_vaults_schedule_bounds_and_thresholds_derive_from_the_units() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let bound = |unit: &str| {
        only(unit, "TimeoutStartSec").unwrap_or_default()
            + only(unit, "TimeoutStopSec").unwrap_or(DEFAULT_TIMEOUT_STOP_S)
    };
    for (vault, prefix, gauges_stale) in [
        ("filingvault", "Filingvault", "CoverageStale"),
        ("marketvault", "Marketvault", "LedgerStale"),
    ] {
        let unit = |name: &str| read(&format!("deploy/systemd/{vault}-{name}"));
        let (collect, backup) = (unit("collect.service")?, unit("backup.service")?);
        let backup_timer = unit("backup.timer")?;
        let collected = daily_times(&unit("collect.timer")?)
            .first()
            .copied()
            .flatten()
            .map(|fires| fires + bound(&collect));
        let backups = daily_times(&backup_timer);
        let limit = |alert: &str| threshold(&rules, &format!("{prefix}{alert}"));
        assert_eq!(
            (
                backups.len(),
                unit_values(&backup_timer, "Persistent").len(),
                unit_values(&backup_timer, "AccuracySec"),
                collected < backups.first().copied().flatten() && collected.is_some(),
                only(&backup, "TimeoutStartSec"),
                limit("CollectMissed"),
                limit(gauges_stale),
                limit("BackupStale"),
            ),
            (
                1,
                0,
                vec!["1s".to_owned()],
                true,
                Some(1_800),
                Some(DAY_S + bound(&collect)),
                Some(DAY_S + bound(&collect)),
                Some(2 * DAY_S + bound(&backup)),
            ),
            "{vault}"
        );
    }
    let market = read(MARKET_COLLECT)?;
    let failed = rules
        .split("- alert: MarketvaultCollectFailed\n")
        .nth(1)
        .and_then(|rule| rule.split("labels:").next())
        .unwrap_or_default();
    let waits = failed
        .split("for: ")
        .nth(1)
        .and_then(|rest| rest.split_once("m\n"))
        .and_then(|(minutes, _)| minutes.parse::<i64>().ok())
        .map(|minutes| minutes * 60);
    let window = 4 * DAY_S + bound(&market);
    assert_eq!(
        (
            ranges(&rules, "MarketvaultCollectFailed"),
            failed.matches(&format!("offset {window}s ")).count(),
            waits.is_some_and(|waits| waits > only(&market, "TimeoutStopSec").unwrap_or(waits)),
        ),
        (vec![Some(window); 3], 1, true)
    );
    Ok(())
}

/// Each vault's backup takes its own store's lock without waiting, as the news backup takes the
/// news store's, so a second run or a collect run is exit 7, and names its own container on a
/// timeout. Mutation 2026-12-01, the lock dropped from the filings `ExecStart`: red here.
#[test]
fn each_vault_backup_takes_its_stores_lock_without_waiting_and_records_its_result() -> TestResult {
    for (vault, lock, label) in [
        ("filingvault", FILINGS_LOCK, "filingsbackup"),
        ("marketvault", MARKET_LOCK, "marketbackup"),
    ] {
        let unit = read(&format!("deploy/systemd/{vault}-backup.service"))?;
        assert_eq!(
            (
                unit_values(&unit, "ExecStart"),
                unit_values(&unit, "ExecStopPost"),
                unit_values(&unit, "Restart").len(),
                unit_values(&unit, "SuccessExitStatus").len(),
            ),
            (
                vec![format!("{lock} {SCRIPTS}/newsvault-backup {vault}")],
                vec![
                    result_line(label),
                    format!("-{}", removal(&format!("{vault}-backup")))
                ],
                0,
                0
            )
        );
    }
    Ok(())
}

const FILINGS_EXTRACT: &str = "deploy/systemd/filingvault-extract.service";
const FILINGS_EXTRACT_TIMER: &str = "deploy/systemd/filingvault-extract.timer";

/// The filings extract: the filings lock, its own container name, the store alone mounted, no
/// network, no pace root and no contact, filingvault behind `--entrypoint`, exit 8 (the deadline)
/// a success, no restart, and the result written first. Mutations 2026-12-01, each red here:
/// `--network none` dropped; the result line's label `filingsextract` written `filings`.
#[test]
fn the_filings_extract_cuts_under_the_filings_lock_with_no_network_and_no_pace_root() -> TestResult
{
    let shape = format!(
        "{FILINGS_LOCK} /usr/bin/docker run --rm --name <name> --pull never --user %U:%G \
         --read-only --tmpfs /tmp:rw,size=16m --cap-drop ALL --security-opt no-new-privileges \
         --cgroupns private --network none \
         --mount type=bind,src=%h/.bellwether/filingvault,dst=/filingvault \
         --entrypoint /usr/bin/tini"
    );
    assert_eq!(
        unit_run(FILINGS_EXTRACT)?,
        UnitRun {
            shape,
            name: Some("filingvault-extract".to_owned()),
            args: "-- /usr/local/bin/filingvault sections extract --store /filingvault \
                   --deadline-after 780 --non-interactive --format json"
                .to_owned(),
            before: Vec::new(),
            after: vec![
                result_line("filingsextract"),
                format!("-{}", removal("filingvault-extract")),
            ],
            succeeds: vec!["8".to_owned()],
            restarts: 0,
        }
    );
    Ok(())
}

/// A daily unit's busy spans, `(start, end)` in seconds after 00:00 UTC: each firing to its start
/// bound plus its stop bound (`TimeoutStopSec`, else systemd's default).
fn busy(timer: &str, service: &str) -> Result<Vec<(i64, i64)>, Box<dyn Error>> {
    let (timer, service) = (read(timer)?, read(service)?);
    let bound = only(&service, "TimeoutStartSec").unwrap_or_default()
        + only(&service, "TimeoutStopSec").unwrap_or(DEFAULT_TIMEOUT_STOP_S);
    Ok(daily_times(&timer)
        .into_iter()
        .flatten()
        .map(|start| (start, start + bound))
        .collect())
}

/// A unit's name and one busy span of it, as [`busy`] reads them.
type NamedSpan = (&'static str, (i64, i64));

/// The busy spans the extract must not meet (owner decision 2026-12-01): the filings collect and
/// backup, every news collect slot, the news and modelgate backups and the roster fetch (the
/// other caller of SEC's shared bucket), each read from its own units.
fn extract_neighbours() -> Result<Vec<NamedSpan>, Box<dyn Error>> {
    let mut others: Vec<NamedSpan> = Vec::new();
    for (name, timer, service) in [
        (
            "filingvault-collect",
            "deploy/systemd/filingvault-collect.timer",
            FILINGS_COLLECT,
        ),
        (
            "filingvault-backup",
            "deploy/systemd/filingvault-backup.timer",
            FILINGS_BACKUP,
        ),
        (
            "newsvault-collect",
            "deploy/systemd/newsvault-collect.timer",
            "deploy/systemd/newsvault-collect.service",
        ),
        (
            "newsvault-backup",
            "deploy/systemd/newsvault-backup.timer",
            "deploy/systemd/newsvault-backup.service",
        ),
        (
            "modelgate-backup",
            "deploy/systemd/modelgate-backup.timer",
            "deploy/systemd/modelgate-backup.service",
        ),
        (
            "newsvault-roster",
            "deploy/systemd/newsvault-roster.timer",
            "deploy/systemd/newsvault-roster.service",
        ),
    ] {
        others.extend(busy(timer, service)?.into_iter().map(|span| (name, span)));
    }
    Ok(others)
}

/// Owner decision 2026-12-01: the extract meets no span of [`extract_neighbours`], a day before
/// and after included; it fires once a day, never late, and its deadline is `TIMEOUT_MARGIN`
/// inside its bound. Mutation 2026-12-01, the timer moved to 08:20 UTC, inside the 08:00 news
/// slot's span: red here.
#[test]
fn the_filings_extract_meets_no_other_writer_or_sec_caller() -> TestResult {
    let extract = busy(FILINGS_EXTRACT_TIMER, FILINGS_EXTRACT)?;
    let unit = read(FILINGS_EXTRACT)?;
    let timer = read(FILINGS_EXTRACT_TIMER)?;
    let others = extract_neighbours()?;
    let met: Vec<&str> = others
        .iter()
        .filter(|(_, (start, end))| {
            extract.iter().any(|(from, to)| {
                [-DAY_S, 0, DAY_S]
                    .iter()
                    .any(|shift| *from < end + shift && start + shift < *to)
            })
        })
        .map(|(name, _)| *name)
        .collect();
    let start = only(&unit, "TimeoutStartSec").unwrap_or_default();
    let deadline = option_value(&container_args(&unit), "--deadline-after").unwrap_or_default();
    assert_eq!(
        (
            extract.len(),
            others.len(),
            met,
            start - deadline,
            unit_values(&timer, "Persistent").len(),
            unit_values(&timer, "AccuracySec"),
        ),
        (
            1,
            36,
            Vec::<&str>::new(),
            TIMEOUT_MARGIN.num_seconds(),
            0,
            vec!["1s".to_owned()],
        )
    );
    Ok(())
}

/// Each `[<n>s]` range of one alert's `expr`, in seconds.
fn ranges(rules: &str, alert: &str) -> Vec<Option<i64>> {
    let expr = rules
        .split(&format!("- alert: {alert}\n"))
        .nth(1)
        .and_then(|rule| rule.split("labels:").next())
        .unwrap_or_default();
    expr.split('[')
        .skip(1)
        .map(|rest| {
            rest.split_once("s]")
                .and_then(|(seconds, _)| seconds.parse().ok())
        })
        .collect()
}

/// The extract's stamp is written when a run ends, so the longest stretch between two run ends is
/// a day plus `TimeoutStartSec` plus systemd's stop timeout: the missed threshold, and all three
/// ranges of the backlog rule, which then holds from the second exit 8 until the next run ends.
#[test]
fn the_extract_missed_threshold_and_backlog_ranges_are_one_day_plus_one_runs_bound() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let unit = read(FILINGS_EXTRACT)?;
    let bound = only(&unit, "TimeoutStartSec").map(|start| DAY_S + start + DEFAULT_TIMEOUT_STOP_S);
    assert_eq!(
        (
            threshold(&rules, "FilingvaultExtractMissed"),
            ranges(&rules, "FilingvaultExtractBacklog"),
            unit_values(&unit, "TimeoutStopSec").len(),
            daily_times(&read(FILINGS_EXTRACT_TIMER)?).len(),
        ),
        (bound, vec![bound, bound, bound], 0, 1)
    );
    Ok(())
}

/// The extract's window opens when its timer fires and closes at that firing plus
/// `TimeoutStartSec` plus systemd's stop timeout; `FilingvaultExtractWindowMissed` reads both from
/// the unit against `time()`, and `FilingvaultSectionsWaiting` against the ledger read's instant.
/// Mutations 2026-12-02, each red here: the bound written 32,700; the waiting bound written 31,800.
#[test]
fn the_extract_window_and_the_waiting_opening_derive_from_the_timer_and_the_unit() -> TestResult {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let unit = read(FILINGS_EXTRACT)?;
    let fires = daily_times(&read(FILINGS_EXTRACT_TIMER)?);
    let length = only(&unit, "TimeoutStartSec").unwrap_or_default()
        + only(&unit, "TimeoutStopSec").unwrap_or(DEFAULT_TIMEOUT_STOP_S);
    let opening = fires.first().copied().flatten().unwrap_or_default();
    let bound = opening + length;
    let expr = |alert: &str| {
        rules
            .split(&format!("- alert: {alert}\n"))
            .nth(1)
            .and_then(|rule| rule.split("labels:").next())
            .map(|expr| expr.split_whitespace().collect::<Vec<_>>().join(" "))
            .unwrap_or_default()
    };
    let window = format!("< (time() - (time() - {bound}) % {DAY_S} - {length})");
    let read_at = "max(filingvault_ledger_at_timestamp_seconds)";
    let waiting = format!("< ({read_at} - ({read_at} - {bound}) % {DAY_S} - {length})");
    assert_eq!(
        (
            fires.len(),
            (opening, bound, length),
            expr("FilingvaultExtractWindowMissed").contains(&window),
            expr("FilingvaultSectionsWaiting").contains(&waiting),
        ),
        (1, (31_800, 32_790, 990), true, true)
    );
    Ok(())
}

/// The UTC start windows, both ends included, that step 3 of the step 15 runbook names for a start
/// of the extract by hand (architecture.md section 12.2): each start whose span meets no span of
/// [`extract_neighbours`] nor the extract's own 08:50 run, a day before and after included.
const EXTRACT_HAND_STARTS: [(&str, &str); 5] = [
    ("01:24:30", "01:43:30"),
    ("02:48:00", "03:13:30"),
    ("04:18:00", "04:43:30"),
    ("05:48:00", "05:53:30"),
    ("10:18:00", "10:43:30"),
];

fn hms(seconds: i64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds % 3_600 / 60,
        seconds % 60
    )
}

/// A unit or timer change that moves a window turns this red, so the runbook changes with it.
/// Mutation 2026-12-02, the roster timer at 01:30 UTC: red here.
#[test]
fn the_extracts_hand_start_windows_are_the_runbooks() -> TestResult {
    let unit = read(FILINGS_EXTRACT)?;
    let length = only(&unit, "TimeoutStartSec").unwrap_or_default()
        + only(&unit, "TimeoutStopSec").unwrap_or(DEFAULT_TIMEOUT_STOP_S);
    let mut spans: Vec<(i64, i64)> = extract_neighbours()?
        .into_iter()
        .map(|(_, span)| span)
        .collect();
    spans.extend(busy(FILINGS_EXTRACT_TIMER, FILINGS_EXTRACT)?);
    let free = |start: i64| {
        spans.iter().all(|(from, to)| {
            [-DAY_S, 0, DAY_S]
                .iter()
                .all(|shift| !(start < to + shift && from + shift < start + length))
        })
    };
    let mut windows: Vec<(String, String)> = Vec::new();
    let mut open: Option<i64> = None;
    for start in 0..=DAY_S {
        match (open, start < DAY_S && free(start)) {
            (None, true) => open = Some(start),
            (Some(from), false) => {
                windows.push((hms(from), hms(start - 1)));
                open = None;
            }
            _ => {}
        }
    }
    let expected: Vec<(String, String)> = EXTRACT_HAND_STARTS
        .iter()
        .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
        .collect();
    assert_eq!((length, windows), (990, expected));
    Ok(())
}

/// Each vault with a coverage script, `deploy/systemd/<vault>-coverage`, and the words its
/// `ledger check` ends with.
const COVERED: [(&str, &str); 2] = [
    (
        "filingvault",
        "--store /filingvault --rules /usr/share/bellwether/filingvault/filingvault.rules.json \
         --holidays /usr/share/bellwether/filingvault/holidays.json --limit 0 --format prometheus",
    ),
    (
        "marketvault",
        "--store /marketvault --calendar /usr/share/bellwether/marketvault/sessions.json \
         --format prometheus",
    ),
];

/// The exit, the textfile directory's names, `<vault>.prom`, the stubs' calls and stderr.
type Covered = (Option<i32>, Vec<String>, String, String, String);

/// One run of a vault's coverage script, docker and `timeout` replaced by stubs.
fn coverage(vault: &str, status: i32) -> Result<Covered, Box<dyn Error>> {
    let prom = format!("{vault}.prom");
    let work = tempfile::TempDir::new()?;
    let (textfile, bin) = (work.path().join("textfile"), work.path().join("bin"));
    std::fs::create_dir(&textfile)?;
    std::fs::create_dir(&bin)?;
    std::fs::write(textfile.join(&prom), OLD_METRICS)?;
    let (stub, calls, script) = (
        work.path().join("docker"),
        work.path().join("calls"),
        work.path().join("coverage"),
    );
    std::fs::write(
        &stub,
        "echo \"$*\" >>\"$STUB_CALLS\"\n[ \"$1\" = rm ] && exit 0\n\
         echo said >&2\n\
         printf 'vault_stub{exit=\"%s\"} 1\\n' \"$STUB_EXIT\"\nexit \"$STUB_EXIT\"\n",
    )?;
    executable(
        &bin.join("timeout"),
        "#!/bin/sh\necho \"$1 $2 $3\" >>\"$STUB_CALLS\"\nshift 3\nexec \"$@\"\n",
    )?;
    let text = read(&format!("deploy/systemd/{vault}-coverage"))?;
    std::fs::write(
        &script,
        text.replace("/usr/bin/docker", &format!("/bin/sh '{}'", stub.display())),
    )?;
    let output = Command::new(UNIT_SHELL)
        .arg(&script)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("HOME", work.path())
        .env("NEWSVAULT_IMAGE", "newsvault:test")
        .env("NEWSVAULT_TEXTFILE_DIR", &textfile)
        .env("STUB_EXIT", status.to_string())
        .env("STUB_CALLS", &calls)
        .env("TZ", FAR_ZONE)
        .stdin(Stdio::null())
        .output()?;
    Ok((
        output.status.code(),
        sorted_names(&textfile)?,
        read_or_empty(&textfile.join(&prom)),
        read_or_empty(&calls),
        String::from_utf8(output.stderr)?,
    ))
}

/// The ledger's 0 and 1 replace `<vault>.prom` with what it printed; an error keeps the last file
/// and writes no 0 in its place (section 8 row R6), and a run past its bound, ended by TERM (124) or
/// by `--kill-after` (137), is exit 7 with its container removed. The read is `ledger check` over the
/// store read-only with no network, by the binary of the env file's image under the script's two
/// bounds; what the container says on stderr reaches the journal and not the file.
/// Mutation 2026-12-01, the file renamed for every exit: red here.
#[test]
fn the_coverage_script_renames_for_0_and_1_and_keeps_the_last_file_otherwise() -> TestResult {
    for (vault, asked) in COVERED {
        let mut got = Vec::new();
        for status in [0, 1, 2, 124, 137] {
            let (exit, names, prom, calls, _) = coverage(vault, status)?;
            let removed = calls.contains(&format!("rm --force {vault}-coverage"));
            got.push((status, exit, names, prom, removed));
        }
        let (_, _, _, calls, said) = coverage(vault, 0)?;
        let (shape, words) = calls.split_once(" ledger check --at ").unwrap_or_default();
        let fresh = |status: i32| format!("vault_stub{{exit=\"{status}\"}} 1\n");
        let kept = vec![format!("{vault}.prom")];
        let old = OLD_METRICS.to_owned();
        assert_eq!(
            (
                got,
                words.trim_end().split_once(' ').map(|(_, asked)| asked),
                said.as_str(),
                [
                    &format!(
                        "--kill-after 20 240\nrun --rm --name {vault}-coverage --pull never --user "
                    )[..],
                    " --read-only --network none --cap-drop ALL \
                     --security-opt no-new-privileges --mount ",
                    &format!("/.bellwether/{vault},dst=/{vault},readonly "),
                    &format!(
                        " --entrypoint /usr/bin/tini newsvault:test -- /usr/local/bin/{vault}"
                    ),
                ]
                .map(|part| shape.contains(part)),
            ),
            (
                vec![
                    (0, Some(0), kept.clone(), fresh(0), false),
                    (1, Some(0), kept.clone(), fresh(1), false),
                    (2, Some(2), kept.clone(), old.clone(), false),
                    (124, Some(7), kept.clone(), old.clone(), true),
                    (137, Some(7), kept, old, true),
                ],
                Some(asked),
                "said\n",
                [true; 4],
            ),
            "{vault}"
        );
    }
    Ok(())
}

/// An alert's name without its prefix, its quiet and its firing expectations.
type AlertCases = (String, usize, usize);

/// The text of every file `deploy.yml` hands to `promtool test rules`, by the same name pattern.
fn rule_cases() -> Result<String, Box<dyn Error>> {
    let mut texts = Vec::new();
    for entry in std::fs::read_dir(repo().join("deploy/prometheus"))? {
        let path = entry?.path();
        if path.to_string_lossy().ends_with(".rules.test.yml") {
            texts.push(std::fs::read_to_string(path)?);
        }
    }
    Ok(texts.join("\n"))
}

/// Each alert of the rules file whose name starts with `prefix`, and how often
/// `promtool`'s cases expect it quiet and firing: `promtool` counts no case, so a removed one is
/// seen here alone.
fn promtool_cases(prefix: &str) -> Result<Vec<AlertCases>, Box<dyn Error>> {
    let rules = read("deploy/prometheus/newsvault.rules.yml")?;
    let cases = trimmed(&rule_cases()?);
    let mut seen = Vec::new();
    for alert in rules
        .lines()
        .filter_map(|line| line.trim().strip_prefix(&format!("- alert: {prefix}")))
    {
        let named = format!("alertname: {prefix}{alert}");
        let expectations = |quiet: bool| {
            cases
                .windows(2)
                .filter(|pair| {
                    matches!(pair, [name, expected]
                        if *name == named
                            && expected.starts_with("exp_alerts:")
                            && (expected == "exp_alerts: []") == quiet)
                })
                .count()
        };
        seen.push((alert.to_owned(), expectations(true), expectations(false)));
    }
    Ok(seen)
}

/// The alerts of `prefix` with a case that expects them quiet and one that expects them firing.
fn held_both_ways(prefix: &str) -> Result<Vec<String>, Box<dyn Error>> {
    Ok(promtool_cases(prefix)?
        .into_iter()
        .filter(|(_, quiet, firing)| *quiet > 0 && *firing > 0)
        .map(|(alert, _, _)| alert)
        .collect())
}

#[test]
fn each_filingvault_alert_has_a_quiet_and_a_firing_promtool_case() -> TestResult {
    let expected = [
        "CollectFailed",
        "CollectMissed",
        "CoverageOpen",
        "FilingFailedAgain",
        "ListingDayUnread",
        "CoverageStale",
        "BackupStale",
        "BackupFailed",
        "ExtractFailed",
        "ExtractMissed",
        "ExtractBacklog",
        "ExtractWindowMissed",
        "SectionsWaiting",
    ];
    assert_eq!(held_both_ways("Filingvault")?, expected);
    Ok(())
}

/// Every expectation of the market alerts is counted, so a removed one is red: the arms of
/// `MarketvaultCollectFailed` are held by its cases alone, which only `promtool` runs.
#[test]
fn each_marketvault_alert_has_a_quiet_and_a_firing_promtool_case() -> TestResult {
    let expected = [
        ("CollectFailed", 30, 27),
        ("CollectMissed", 1, 2),
        ("SessionRefusedAgain", 2, 2),
        ("LedgerStale", 1, 2),
        ("BackupStale", 1, 2),
        ("BackupFailed", 1, 1),
    ]
    .map(|(alert, quiet, firing)| (alert.to_owned(), quiet, firing));
    assert_eq!(promtool_cases("Marketvault")?, expected);
    Ok(())
}

/// Each vault's copy: its binary's snapshot and pack behind `--entrypoint`, under the backup
/// container's own name with the store mounted read-only, an archive of the snapshot as the
/// store's log and every other store entry but the live log, its journal and WAL, `LOCK` and the
/// blob tree, and its own metric file and families. Mutations 2026-12-01, each red here for the
/// filings store: the skip list naming `commit.sqlite3`; the container named `newsvault-backup`;
/// the packs' gauge named `newsvault_backup_packs_bytes`.
#[test]
fn a_vault_store_is_copied_under_its_own_names() -> TestResult {
    for (vault, families) in [
        ("filingvault", FILINGS_BACKUP_FAMILIES),
        ("marketvault", MARKET_BACKUP_FAMILIES),
    ] {
        let trouble = Trouble {
            store: Some(vault),
            copies: Some(0),
            ..Trouble::default()
        };
        let (_, log, _) = backed_store(trouble);
        let backed = backup(trouble)?;
        let (names, news_log) = members(&backed.archive)?;
        let image = format!("newsvault:test -- /usr/local/bin/{vault}");
        let runs = &backed.docker_runs;
        let ran = |words: &str| runs.iter().any(|run| run.contains(words));
        let written: Vec<&str> = backed
            .metric
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        assert_eq!(
            (
                backed.exit,
                names,
                news_log.is_empty(),
                runs.len(),
                runs.iter()
                    .all(|run| run.contains(&format!("--name {vault}-backup "))
                        && run.contains(&format!("/.bellwether/{vault},dst=/{vault},readonly "))
                        && run.contains(&format!("--entrypoint /usr/bin/tini {image}"))),
                ran(&format!(
                    "{image} snapshot --store /{vault} --out /out/{log} "
                )),
                ran(&format!(
                    "{image} blobs pack --store /{vault} --log /out/{log} "
                )),
                backed.name.starts_with(&format!("bellwether-{vault}-log-")),
                backed
                    .pack
                    .starts_with(&format!("bellwether-{vault}-blobs-")),
                written,
            ),
            (
                Some(0),
                sorted(&[".kept", log, "runs/20261118T225500Z.json"]),
                true,
                2,
                true,
                true,
                true,
                true,
                true,
                families.to_vec(),
            ),
            "{vault}"
        );
    }
    Ok(())
}

/// The Dockerfile's instructions, one a line, continuations joined.
fn dockerfile() -> Result<Vec<String>, Box<dyn Error>> {
    Ok(read("Dockerfile")?
        .replace("\\\n", " ")
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<&str>>().join(" "))
        .collect())
}

/// For the build and the publish job in turn, whether one line of it holds every word of each step
/// and ends with the last, so no `|| true` follows; no step is conditional or may fail.
fn smoked<const STEPS: usize>(
    steps: [&[&str]; STEPS],
) -> Result<[[bool; STEPS]; 2], Box<dyn Error>> {
    let image = read(".github/workflows/image.yml")?;
    let conditions = trimmed(&image)
        .iter()
        .filter(|line| {
            let key = line.trim_start_matches("- ");
            key.starts_with("if:") || key.starts_with("continue-on-error:")
        })
        .count();
    assert_eq!(conditions, 2, "each job's own `if:`, and none on a step");
    Ok(["build", "publish"].map(|name| {
        let lines = job(&image, name);
        steps.map(|words| {
            lines.iter().any(|line| {
                words.iter().all(|word| line.contains(word))
                    && words.last().is_some_and(|last| line.ends_with(last))
            })
        })
    }))
}

/// The image builds and ships filingvault and its three files under their own directory, and
/// each image job runs it on them: a collect dry run over the rules and the lag policy, and a
/// ledger check that reads the holiday list before it finds no store. Mutation 2026-12-01, the
/// holiday list left out of the `COPY`: red here.
#[test]
fn the_image_carries_filingvault_and_its_files_and_each_image_job_runs_it_on_them() -> TestResult {
    let dockerfile = dockerfile()?;
    let held = |line: &str| dockerfile.contains(&line.to_owned());
    let smoked = smoked([
        &[
            "-- /usr/local/bin/filingvault filings collect",
            &format!("--rules {FILINGS_SHARED}/filingvault.rules.json"),
            &format!("--lag-policy {FILINGS_SHARED}/observation-lag.json"),
            "--dry-run --format json | jq -e '.dry_run and .lag.seconds == 86741'",
        ],
        &[
            "-- /usr/local/bin/filingvault ledger check",
            &format!("--holidays {FILINGS_SHARED}/holidays.json"),
            "jq -e '.code == \"input_absent\" and .message == \"/none/filings.sqlite3 does not exist\"'",
        ],
    ])?;
    assert_eq!(
        (
            held(IMAGE_BUILDS),
            held(IMAGE_BINARIES),
            held(
                "COPY services/filingvault/rules/filingvault.rules.json \
                 services/filingvault/rules/holidays.json \
                 services/filingvault/policy/observation-lag.json \
                 /usr/share/bellwether/filingvault/"
            ),
            smoked,
        ),
        (true, true, true, [[true; 2]; 2])
    );
    Ok(())
}

/// The image ships marketvault and its session calendar, and each image job runs it on them with
/// no network: a dry run over no store as the runner's own user, whose throwaway key file is mode
/// 0600, and a ledger check that reads the calendar before it finds no store.
#[test]
fn the_image_carries_marketvault_and_its_calendar_and_each_image_job_runs_it_on_it() -> TestResult {
    let dockerfile = dockerfile()?;
    let held = |line: &str| dockerfile.contains(&line.to_owned());
    let calendar = format!("--calendar {MARKET_SHARED}/sessions.json");
    let smoked = smoked([
        &[
            "run: umask 077 && echo no-key >\"$RUNNER_TEMP/massive-key\" && docker run --rm \
             --read-only --network none --user \"$(id -u):$(id -g)\"",
            "--mount \"type=bind,src=$RUNNER_TEMP/massive-key,dst=/run/secrets/massive-key,readonly\" \
             --env MASSIVE_API_KEY_FILE=/run/secrets/massive-key",
            "-- /usr/local/bin/marketvault sessions collect --store /none",
            &calendar,
            "--dry-run --format json | jq -e '.dry_run and .sessions.planned > 0'",
        ],
        &[
            "run: docker run --rm --read-only --network none",
            "-- /usr/local/bin/marketvault ledger check",
            &calendar,
            "jq -e '.code == \"input_absent\" and .message == \"/none/market.sqlite3 does not exist\"'",
        ],
    ])?;
    assert_eq!(
        (
            held(IMAGE_BUILDS),
            held(IMAGE_BINARIES),
            held(&format!(
                "COPY services/marketvault/rules/sessions.json {MARKET_SHARED}/"
            )),
            smoked,
        ),
        (true, true, true, [[true; 2]; 2])
    );
    Ok(())
}

/// The read's `--at` is the UTC now of the script's run, whatever the host's zone: a whole-second `--at` read the store as of
/// before the run's last close (2026-12-11, a close at 06:10:41.195539Z left out of a read at 41Z).
#[test]
fn the_coverage_read_is_not_before_the_script_started() -> TestResult {
    for (vault, _) in COVERED {
        let before = Utc::now();
        let (_, _, _, calls, _) = coverage(vault, 0)?;
        let at = calls
            .split_whitespace()
            .skip_while(|word| *word != "--at")
            .nth(1)
            .map(DateTime::parse_from_rfc3339);
        assert!(
            matches!(at, Some(Ok(at)) if at >= before && at <= Utc::now()),
            "{vault}: --at {at:?} is not between {before} and now"
        );
    }
    Ok(())
}
