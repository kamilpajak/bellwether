//! The command line: one parser, one renderer per output, and `schema` generated from the
//! parser's own metadata and [`ErrorCode::ALL`], so the manifest cannot drift from the options.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use news_provider::{contact, Clock, SystemClock};
use serde_json::{json, Value};

use crate::collect::{self, COLLECT_SCHEMA};
use crate::error::{ErrorCode, FilingsError};
use crate::label::{self, Registration, STATES_SCHEMA, TRIAL_SCHEMA};
use crate::ledger::{self, LEDGER_SCHEMA};
use crate::pace_option::Pace;
use crate::pack::{self, PACK_SCHEMA};
use crate::sections::{self, SECTIONS_SCHEMA};
use crate::show::{self, FILINGS_SCHEMA};
use crate::snapshot::{self, SNAPSHOT_SCHEMA};
use crate::trust::{Trust, TRUST_SCHEMA};
use crate::verify::{self, VERIFY_SCHEMA};
use crate::{cpu, holidays, lag, rules};

pub const SCHEMA_SCHEMA: &str = "filingvault.schema/1";
/// The contact every SEC request carries: the feed's, which the roster reads too (section 12.2).
/// Unguarded: nothing ties these names to `newsvault`'s copies (section 12.6).
pub const CONTACT_VARIABLE: &str = "BELLWETHER_FEED_CONTACT";
pub const CONTACT_FILE_VARIABLE: &str = "BELLWETHER_FEED_CONTACT_FILE";
/// `ledger check --limit` and `filings show --limit` by default (CLAUDE.md, small default limits).
pub const DEFAULT_LIMIT: usize = 50;
/// Section 5.1's iff rule: stdout carries the result for these exits only.
pub const STDOUT_EXITS: [u8; 3] = [0, 1, 8];

#[derive(Parser, Debug)]
#[command(
    name = "filingvault",
    about = "The filings context: which annual reports SEC lists per index day, as of an instant."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Ask SEC, or read what the store holds.
    Filings {
        #[command(subcommand)]
        action: FilingsAction,
    },
    /// Read the coverage ledger.
    Ledger {
        #[command(subcommand)]
        action: LedgerAction,
    },
    /// Cut each held primary document's business section, or count the cuts' structural checks.
    Sections {
        #[command(subcommand)]
        action: SectionsAction,
    },
    /// One consistent copy of filings.sqlite3, taken under the store's lease, for the backup.
    Snapshot(SnapshotArgs),
    /// Read or copy the blob tree.
    Blobs {
        #[command(subcommand)]
        action: BlobsAction,
    },
    /// The command tree, its outputs, exits and error codes.
    Schema {
        #[arg(long, value_enum, default_value_t = Format::Json)]
        format: Format,
    },
}

#[derive(Subcommand, Debug)]
pub enum FilingsAction {
    /// One ledgered run: robots.txt, the quarter listings, the daily form indexes and each filing's manifest.
    Collect(CollectArgs),
    /// Who filed what, as of --at: one record per filer, read from the store alone.
    Show(ShowArgs),
}

#[derive(Subcommand, Debug)]
pub enum LedgerAction {
    /// Which listed index days were asked and which filings are open, as of --at.
    Check(CheckArgs),
}

#[derive(Subcommand, Debug)]
pub enum SectionsAction {
    /// Write a sections row for each held primary document with none under the binary's extract_version.
    Extract(ExtractArgs),
    /// The trust file with this version's rows replaced by the working pool's structural counts.
    Check(SectionsCheckArgs),
    /// Step 15b: each sampled document as numbered lines, with a map from each line to its first raw byte.
    LabelStates(LabelStatesArgs),
    /// Step 15b: two labellers' answers mapped to raw bytes, the registered metrics and rules R1 to R4.
    ScoreLabels(ScoreLabelsArgs),
}

#[derive(Args, Debug)]
pub struct LabelStatesArgs {
    /// The store directory, read only.
    #[arg(long)]
    pub store: PathBuf,
    /// The accessions, one per line; refused unless their sorted list is the frozen sample.
    #[arg(long)]
    pub sample: PathBuf,
    /// A directory that does not exist yet; it receives sample.json, the states and the maps.
    #[arg(long)]
    pub out: PathBuf,
    #[arg(long, value_enum, default_value_t = Format::Json)]
    pub format: Format,
}

#[derive(Args, Debug)]
pub struct ScoreLabelsArgs {
    /// The output of `modelgate label export --format json`.
    #[arg(long)]
    pub answers: PathBuf,
    /// The directory `sections label-states` wrote.
    #[arg(long)]
    pub maps: PathBuf,
    #[arg(long, value_enum, default_value_t = Format::Json)]
    pub format: Format,
}

#[derive(Args, Debug)]
pub struct ExtractArgs {
    /// The store directory: LOCK, filings.sqlite3 and blobs/.
    #[arg(long)]
    pub store: PathBuf,
    /// At most this many documents are cut; `left` counts the rest.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: Option<u32>,
    /// No document is cut after this many seconds from the command's start: the unit's form.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub deadline_after: Option<u32>,
    /// Count what would be cut; open the store read-only and write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Accepted for scripts: the command never prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

#[derive(Args, Debug)]
pub struct SectionsCheckArgs {
    /// The store directory, read only.
    #[arg(long)]
    pub store: PathBuf,
    /// The trust file the rows are merged into: filing-contract/cut-trust.json.
    #[arg(long)]
    pub trust: PathBuf,
    /// The registration the checks are read under: probes/section_cut/PREREGISTRATION.md.
    #[arg(long)]
    pub preregistration: PathBuf,
    #[arg(long, value_enum, default_value_t = Format::Json)]
    pub format: Format,
}

#[derive(Subcommand, Debug)]
pub enum BlobsAction {
    /// Every blob read back to its digest, and the log's rows compared with the tree.
    Verify(VerifyArgs),
    /// The blobs a log names that no pack of the backup folder holds, as one tar and its manifest.
    Pack(PackArgs),
}

#[derive(Args, Debug)]
pub struct PackArgs {
    /// The store directory the blobs are read from.
    #[arg(long)]
    pub store: PathBuf,
    /// The log whose blobs rows are packed: the backup's snapshot of filings.sqlite3.
    #[arg(long)]
    pub log: PathBuf,
    /// `<pack> <bytes> <sha256>` per line: every pack the backup folder holds.
    #[arg(long)]
    pub have: PathBuf,
    /// A directory holding the folder's manifests under their own names.
    #[arg(long)]
    pub manifests: PathBuf,
    /// The tar to write, never replaced; its manifest is written beside it.
    #[arg(long, required_unless_present = "dry_run", conflicts_with = "dry_run")]
    pub out: Option<PathBuf>,
    /// Plan and write nothing: exit 1 while a member is left to pack.
    #[arg(long)]
    pub dry_run: bool,
    /// Accepted for scripts: the command never prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

#[derive(Args, Debug)]
pub struct SnapshotArgs {
    /// The store directory.
    #[arg(long)]
    pub store: PathBuf,
    /// The file the copy is written to; never replaced, its directory must exist.
    #[arg(long)]
    pub out: PathBuf,
    /// Check the inputs and the lease, read the source's version and size, write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Accepted for scripts: the command never prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

#[derive(Args, Debug)]
pub struct VerifyArgs {
    /// The store directory: filings.sqlite3 and blobs/.
    #[arg(long)]
    pub store: PathBuf,
    /// The failures listed; `failed` counts them all.
    #[arg(long, default_value_t = DEFAULT_LIMIT)]
    pub limit: usize,
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

#[derive(Args, Debug)]
pub struct CollectArgs {
    /// The store directory: LOCK, filings.sqlite3 and blobs/.
    #[arg(long)]
    pub store: PathBuf,
    #[command(flatten)]
    pub pace: Pace,
    /// The rules file: the form list and the fill window.
    #[arg(long)]
    pub rules: PathBuf,
    /// The observation-lag policy: its edgar_filings vendor_archive entry dates every filing.
    #[arg(long)]
    pub lag_policy: PathBuf,
    /// No request is reserved after this RFC 3339 instant; without it, no deadline.
    #[arg(long, value_parser = instant, conflicts_with = "deadline_after")]
    pub deadline: Option<DateTime<Utc>>,
    /// No request is reserved after this many seconds from the command's start: the unit's form.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub deadline_after: Option<u32>,
    /// Plan from the store and ask nothing; creates nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Accepted for scripts: the command never prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[arg(long, value_enum, default_value_t = Format::Human)]
    pub format: Format,
}

#[derive(Args, Debug)]
pub struct CheckArgs {
    /// The RFC 3339 instant the ledger answers as of; not after now.
    #[arg(long, value_parser = instant)]
    pub at: DateTime<Utc>,
    /// The store directory.
    #[arg(long)]
    pub store: PathBuf,
    /// The rules file whose form list "asked" is read under.
    #[arg(long)]
    pub rules: PathBuf,
    /// The holiday list: weekdays SEC writes no index on, never counted unlisted.
    #[arg(long)]
    pub holidays: PathBuf,
    /// The open filings listed, oldest first; the count covers them all.
    #[arg(long, default_value_t = DEFAULT_LIMIT)]
    pub limit: usize,
    #[arg(long, value_enum, default_value_t = CheckFormat::Human)]
    pub format: CheckFormat,
}

#[derive(Args, Debug)]
pub struct ShowArgs {
    /// The RFC 3339 instant the register answers as of; not after now.
    #[arg(long, value_parser = instant)]
    pub at: DateTime<Utc>,
    /// The store directory.
    #[arg(long)]
    pub store: PathBuf,
    /// The rules file: the form list the window is complete under; --form must be in it.
    #[arg(long)]
    pub rules: PathBuf,
    /// The observation-lag policy: it dates a listing no manifest dated.
    #[arg(long)]
    pub lag_policy: PathBuf,
    /// Read only rows written by attempts at or below this seq; without it, seq_high_water.
    #[arg(long)]
    pub through_seq: Option<i64>,
    /// A filer, 1 to 10 digits; repeatable. Without it, every filer with a visible listing.
    #[arg(long)]
    pub cik: Vec<String>,
    /// A form of the rules' list; repeatable. Without it, the whole list.
    #[arg(long)]
    pub form: Vec<String>,
    /// The records printed, by CIK; filers.count counts them all.
    #[arg(long, default_value_t = DEFAULT_LIMIT)]
    pub limit: usize,
    /// A comma list of record fields kept beside cik and state; without it, every field.
    #[arg(long, value_delimiter = ',')]
    pub fields: Option<Vec<String>>,
    /// The one extract_version whose sections rows are read; without it, the binary's own.
    #[arg(long)]
    pub extract_version: Option<String>,
    /// Print each cut's text, rendered from its blob and checked against its digest.
    #[arg(long)]
    pub section_text: bool,
    /// --section-text is refused without it: no cut is measured (FV-Q9).
    #[arg(long, requires = "section_text")]
    pub accept_unmeasured_cut: bool,
    #[arg(long, value_enum, default_value_t = ShowFormat::Human)]
    pub format: ShowFormat,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Human,
    Json,
}

/// `ledger check` alone has a node-exporter rendering: the gauges of `ledger::GAUGES`.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckFormat {
    Human,
    Json,
    Prometheus,
}

/// How a result is written: each command's `--format` maps into it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rendering {
    Human,
    Json,
    Ndjson,
    Prometheus,
}

impl From<Format> for Rendering {
    fn from(format: Format) -> Self {
        match format {
            Format::Human => Self::Human,
            Format::Json => Self::Json,
        }
    }
}

impl From<ShowFormat> for Rendering {
    fn from(format: ShowFormat) -> Self {
        match format {
            ShowFormat::Human => Self::Human,
            ShowFormat::Json => Self::Json,
            ShowFormat::Ndjson => Self::Ndjson,
        }
    }
}

impl From<CheckFormat> for Rendering {
    fn from(format: CheckFormat) -> Self {
        match format {
            CheckFormat::Human => Self::Human,
            CheckFormat::Json => Self::Json,
            CheckFormat::Prometheus => Self::Prometheus,
        }
    }
}

/// `filings show` alone streams: one line per record, then a summary.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowFormat {
    Human,
    Json,
    Ndjson,
}

fn instant(text: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|why| format!("not an RFC 3339 instant: {why}"))
}

/// Each command's exits, the one table `schema` prints.
const EXITS: &[(&str, &[(u8, &str)])] = &[
    (
        "filings collect",
        &[
            (0, "every request of the plan answered usable or empty"),
            (2, "invalid_argument, input_unparseable, input_schema_mismatch (another user_version, or a --lag-policy other than the store's previous run's, --dry-run included), credential_contact_missing, pace_root_split, io_failed; before any request, a lag policy naming no edgar_filings vendor_archive lag included; after one, a filing the lag cannot date"),
            (4, "input_absent: the rules file, the lag policy, the pace root or the contact file"),
            (7, "lease_held, robots_stopped, traffic_stopped, gate_refused: retryable, stdout empty, the run's report in details"),
            (8, "partial_collect: a request failed, the deadline stopped the run, or the filing budget left a day or a filing unasked"),
        ],
    ),
    (
        "filings show",
        &[
            (0, "at least one filer is annual_report"),
            (1, "the answer is no: every filer asked is none_in_window, or none is asked and the window is set"),
            (2, "invalid_argument (--at after now, --through-seq not from 1 to the high water, a --cik, --form, --fields or --extract-version value refused, --section-text without --accept-unmeasured-cut), input_unparseable (a section whose rendered text is not its recorded digest included), input_schema_mismatch (another user_version, or a --lag-policy other than a lag the runs under the bound wrote with), io_failed"),
            (4, "input_absent: no store, rules file or lag policy"),
            (7, "lease_held: a writer held the database past SQLite's busy wait; retryable"),
            (8, "otherwise: a filer listed_not_held or window_incomplete and none annual_report, or none asked and the window null"),
        ],
    ),
    (
        "ledger check",
        &[
            (0, "no forward index day is unasked, unlisted, rewritten since it was read, or open"),
            (1, "the answer is no: a forward day is unasked, or rewritten since it was read and not read again, or open with a filing not closed, or no listing held by --at could name it yet, or no collect run had started by --at (exit 4 under --format prometheus), or --at holds no usable listing"),
            (2, "invalid_argument, input_unparseable, input_schema_mismatch, holidays_uncovered, io_failed"),
            (4, "input_absent: no store, rules file or holiday list; under --format prometheus, no collect run by --at, so the fill has no start"),
            (7, "lease_held: a writer held the database past SQLite's busy wait; retryable"),
        ],
    ),
    (
        "sections extract",
        &[
            (0, "every planned document is cut or refused by name, or a dry run counted them; left counts what --limit held back"),
            (2, "input_unparseable (a stored blob that does not read back included), input_schema_mismatch (a store at another user_version; a dry run reads a version 2 store as one), io_failed"),
            (4, "input_absent: a dry run finds no filings.sqlite3, or a blob a row names is absent"),
            (7, "lease_held: another writer holds the store; retryable"),
            (8, "the --deadline-after deadline stopped the run: stopped_by is deadline and left counts the documents not cut; the next run cuts them"),
        ],
    ),
    (
        "sections check",
        &[
            (0, "the trust file, this version's rows replaced by the working pool's counts"),
            (1, "the answer is no: the pool holds no sections row under this version; the file is printed unchanged"),
            (2, "input_unparseable (the trust file), input_schema_mismatch, io_failed"),
            (4, "input_absent: the store, the trust file or the registration"),
            (7, "lease_held: a writer held the database past SQLite's busy wait; retryable"),
        ],
    ),
    (
        "sections label-states",
        &[
            (0, "sample.json, one state and one map per sampled document, in --out"),
            (2, "invalid_argument (the sample is not the frozen one, this binary's extract_version is not the registered one, or --out exists), input_unparseable (the sample file, or an accession with no 10-K or 20-F sections row under the binary's extract_version), input_schema_mismatch, io_failed"),
            (4, "input_absent: the store, the sample file or a blob"),
            (7, "lease_held: a writer held the database past SQLite's busy wait; retryable"),
        ],
    ),
    (
        "sections score-labels",
        &[
            (0, "the metrics, R1 to R4 and the verdict, whatever it is"),
            (2, "input_unparseable (the export, the maps, the two disagree, a sample, extract_version, label_version or model not section 12.4's, or a pair twice), io_failed"),
            (4, "input_absent: the export, sample.json or a map"),
        ],
    ),
    (
        "snapshot",
        &[
            (0, "the copy is written, or a dry run found every input"),
            (2, "invalid_argument (--out exists), input_unparseable (the copy fails quick_check), io_failed"),
            (4, "input_absent: no filings.sqlite3, or no directory for --out"),
            (7, "lease_held: a writer holds the lease, or a connection outside it kept the log locked past the busy wait; retryable"),
        ],
    ),
    (
        "blobs verify",
        &[
            (0, "every blob read back to its digest, the tree was walked whole, and every row of blobs names a blob of its length; staging leftovers and digests held as both files are counted and do not change the exit"),
            (1, "the answer is no: a blob failed, a directory could not be listed, or a row names a blob absent or of another length"),
            (2, "input_schema_mismatch, io_failed"),
            (4, "input_absent: no filings.sqlite3"),
            (7, "lease_held: a writer held the database past SQLite's busy wait; retryable"),
        ],
    ),
    (
        "blobs pack",
        &[
            (0, "every blob the log names is in a pack that counts, and the folder is whole"),
            (1, "the answer is no: a dry run with blobs left to pack"),
            (2, "invalid_argument (--out exists), input_unparseable (a pack listing line), input_schema_mismatch (the log's user_version), io_failed"),
            (4, "input_absent: the log, the pack listing or the manifest directory"),
            (8, "the pack is written, and a pack is lost or unrecorded, or a blob the log names is absent or does not read back: tried again next night"),
        ],
    ),
    ("schema", &[(0, "the schema")]),
];

const OUTPUTS: &[(&str, &str)] = &[
    ("filings collect", COLLECT_SCHEMA),
    ("filings show", FILINGS_SCHEMA),
    ("ledger check", LEDGER_SCHEMA),
    ("sections extract", SECTIONS_SCHEMA),
    ("sections check", TRUST_SCHEMA),
    ("sections label-states", STATES_SCHEMA),
    ("sections score-labels", TRIAL_SCHEMA),
    ("snapshot", SNAPSHOT_SCHEMA),
    ("blobs verify", VERIFY_SCHEMA),
    ("blobs pack", PACK_SCHEMA),
    ("schema", SCHEMA_SCHEMA),
];

/// The manifest, generated from the parser: every leaf command with its options.
#[must_use]
pub fn schema() -> Value {
    let mut commands = Vec::new();
    let root = Cli::command();
    for group in root.get_subcommands() {
        let leaves: Vec<(String, &clap::Command)> = if group.has_subcommands() {
            group
                .get_subcommands()
                .map(|leaf| (format!("{} {}", group.get_name(), leaf.get_name()), leaf))
                .collect()
        } else {
            vec![(group.get_name().to_owned(), group)]
        };
        for (path, leaf) in leaves {
            let options: Vec<Value> = leaf
                .get_arguments()
                .filter_map(|arg| {
                    let long = arg.get_long()?;
                    Some(json!({
                        "name": long,
                        "required": arg.is_required_set(),
                        "takes_value": arg.get_action().takes_values(),
                        "default": arg.get_default_values().first().map(|value| value.to_string_lossy()),
                        "values": arg.get_possible_values().iter().map(|value| value.get_name().to_owned()).collect::<Vec<String>>(),
                        "doc": arg.get_help().map(ToString::to_string),
                    }))
                })
                .collect();
            let exits = EXITS
                .iter()
                .find(|(named, _)| *named == path)
                .map(|(_, exits)| {
                    exits
                        .iter()
                        .map(|(code, means)| (code.to_string(), json!(means)))
                        .collect::<serde_json::Map<String, Value>>()
                });
            let output = OUTPUTS
                .iter()
                .find(|(named, _)| *named == path)
                .map(|(_, schema)| schema);
            commands.push(json!({
                "path": path.split(' ').collect::<Vec<&str>>(),
                "doc": leaf.get_about().map(ToString::to_string),
                "options": options,
                "output": output,
                "exits": exits,
            }));
        }
    }
    json!({
        "schema": SCHEMA_SCHEMA,
        "commands": commands,
        "env": [
            {"name": CONTACT_VARIABLE, "doc": "the contact SEC's User-Agent carries"},
            {"name": CONTACT_FILE_VARIABLE, "doc": "a file holding it; set one of the two"},
        ],
        "error_codes": ErrorCode::ALL.map(|code| json!({
            "code": code.name(),
            "exit": code.exit(),
            "retryable": code.retryable(),
        })),
        "stdout_carries_the_result_for_exits": STDOUT_EXITS,
    })
}

/// The contact, refused unless it holds an address SEC accepts.
pub fn contact(env: impl Fn(&str) -> Option<OsString>) -> Result<String, FilingsError> {
    let contact = contact::read(CONTACT_VARIABLE, CONTACT_FILE_VARIABLE, env)?;
    if sec_edgar::contact_is_addressed(&contact) {
        Ok(contact)
    } else {
        Err(FilingsError::ContactUnaddressed)
    }
}

/// Every input is read before the store or the network: the contact, the rules, the lag, the
/// pace root.
fn collect(args: &CollectArgs) -> Result<(Value, u8), FilingsError> {
    let contact = contact(|name| std::env::var_os(name))?;
    let rules = rules::read(&args.rules)?;
    let lag = lag::read(&args.lag_policy)?;
    let pace_root = args.pace.resolve(&args.store)?;
    let after = |seconds: u32| SystemClock.now() + chrono::TimeDelta::seconds(seconds.into());
    let ask = collect::Ask {
        store: args.store.clone(),
        rules,
        lag,
        deadline: args.deadline.or_else(|| args.deadline_after.map(after)),
        dry_run: args.dry_run,
    };
    let wire = collect::wire_for(&contact, &pace_root);
    let report = collect::run(&ask, &wire, &SystemClock)?;
    Ok((with_cpu(report.value), report.exit))
}

/// The result with `cpu`, the run's own cgroup counters, read last (section 12.2, "CPU time").
fn with_cpu(mut value: Value) -> Value {
    if let Some(fields) = value.as_object_mut() {
        fields.insert(
            "cpu".to_owned(),
            cpu::read(std::path::Path::new(cpu::CPU_STAT)),
        );
    }
    value
}

fn check(args: &CheckArgs) -> Result<(Value, u8), FilingsError> {
    let asked = ledger::Asked {
        at: args.at,
        store: args.store.clone(),
        rules: rules::read(&args.rules)?,
        holidays: holidays::read(&args.holidays)?,
        limit: args.limit,
    };
    let mut checked = ledger::check(&asked, SystemClock.now())?;
    if args.format == CheckFormat::Prometheus {
        checked = ledger::gauged(checked)?;
    }
    Ok((checked.report, checked.exit))
}

fn snapshot(args: &SnapshotArgs) -> Result<(Value, u8), FilingsError> {
    let ask = snapshot::Ask {
        store: args.store.clone(),
        out: args.out.clone(),
        dry_run: args.dry_run,
    };
    Ok((snapshot::run(&ask)?, 0))
}

/// Reads the inputs, then the store; builds no `Wire` and reads no contact.
fn show(args: &ShowArgs) -> Result<(Value, u8), FilingsError> {
    let (lag, lag_version) = lag::read_versioned(&args.lag_policy)?;
    let asked = show::Asked {
        at: args.at,
        store: args.store.clone(),
        rules: rules::read(&args.rules)?,
        lag,
        lag_version,
        through_seq: args.through_seq,
        ciks: args.cik.clone(),
        forms: args.form.clone(),
        limit: args.limit,
        fields: args.fields.clone(),
        extract_version: args.extract_version.clone(),
        section_text: args.section_text,
        accept_unmeasured_cut: args.accept_unmeasured_cut,
        trust: Trust::committed()?,
    };
    let shown = show::show(&asked, SystemClock.now())?;
    Ok((shown.report, shown.exit))
}

fn extract(args: &ExtractArgs) -> Result<(Value, u8), FilingsError> {
    let after = |seconds: u32| SystemClock.now() + chrono::TimeDelta::seconds(seconds.into());
    let ask = sections::Extract {
        store: args.store.clone(),
        limit: args.limit.map(|limit| limit as usize),
        deadline: args.deadline_after.map(after),
        dry_run: args.dry_run,
    };
    let (value, exit) = sections::extract(&ask, &SystemClock)?;
    Ok((with_cpu(value), exit))
}

/// The trust file and the registration are read whole before the store.
fn sections_check(args: &SectionsCheckArgs) -> Result<(Value, u8), FilingsError> {
    let read = |path: &PathBuf| match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => {
            Err(FilingsError::Absent(path.clone()))
        }
        Err(why) => Err(FilingsError::Io(why)),
    };
    let trust_text =
        String::from_utf8(read(&args.trust)?).map_err(|why| FilingsError::Unparseable {
            what: args.trust.display().to_string(),
            why: why.to_string(),
        })?;
    let ask = sections::Check {
        store: args.store.clone(),
        trust: Trust::parse(&trust_text)?,
        preregistration: canon::FileDigest::of(&read(&args.preregistration)?)
            .hex()
            .to_owned(),
    };
    sections::check_pool(&ask, &SystemClock)
}

/// Runs one command and writes its streams: the result on stdout for 0, 1 and 8, else one
/// error object on stderr and nothing on stdout. Returns the exit.
pub fn run(cli: Cli, argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let (answered, format) = match &cli.command {
        Command::Filings {
            action: FilingsAction::Collect(args),
        } => (collect(args), Rendering::from(args.format)),
        Command::Filings {
            action: FilingsAction::Show(args),
        } => (show(args), args.format.into()),
        Command::Ledger {
            action: LedgerAction::Check(args),
        } => (check(args), args.format.into()),
        Command::Sections {
            action: SectionsAction::Extract(args),
        } => (extract(args), args.format.into()),
        Command::Sections {
            action: SectionsAction::Check(args),
        } => (sections_check(args), args.format.into()),
        Command::Sections {
            action: SectionsAction::LabelStates(args),
        } => (
            label::label_states(&label::States {
                store: args.store.clone(),
                sample: args.sample.clone(),
                out: args.out.clone(),
                registration: Registration::section_12_4(),
            })
            .map(|value| (value, 0)),
            args.format.into(),
        ),
        Command::Sections {
            action: SectionsAction::ScoreLabels(args),
        } => (
            label::score_labels(&label::Score {
                answers: args.answers.clone(),
                maps: args.maps.clone(),
                registration: Registration::section_12_4(),
            })
            .map(|value| (value, 0)),
            args.format.into(),
        ),
        Command::Snapshot(args) => (snapshot(args), args.format.into()),
        Command::Blobs {
            action: BlobsAction::Verify(args),
        } => (verify::run(&args.store, args.limit), args.format.into()),
        Command::Blobs {
            action: BlobsAction::Pack(args),
        } => (
            pack::run(&pack::Ask {
                store: args.store.clone(),
                log: args.log.clone(),
                have: args.have.clone(),
                manifests: args.manifests.clone(),
                out: args.out.clone(),
            }),
            args.format.into(),
        ),
        Command::Schema { format } => (Ok((schema(), 0)), (*format).into()),
    };
    let written = match &answered {
        Ok((value, _)) => match format {
            Rendering::Json => writeln!(out, "{value}"),
            Rendering::Ndjson => render_ndjson(value, out),
            Rendering::Prometheus => ledger::prometheus(value, out),
            Rendering::Human if value["schema"] == FILINGS_SCHEMA => render_records(value, out),
            Rendering::Human => render_human(value, out),
        },
        Err(why) => {
            let object = why.object(argv);
            match format {
                Rendering::Json | Rendering::Ndjson | Rendering::Prometheus => {
                    writeln!(err, "{object}")
                }
                Rendering::Human => writeln!(
                    err,
                    "error: {} (retryable {}): {}",
                    why.code().name(),
                    why.code().retryable(),
                    why
                ),
            }
        }
    };
    let exit = match answered {
        Ok((_, exit)) => exit,
        Err(why) => why.code().exit(),
    };
    if written.is_err() {
        return ErrorCode::IoFailed.exit();
    }
    exit
}

/// A refusal of the parser: help and the version are results on stdout, exit 0; anything else
/// is `invalid_argument`, an object on stderr when argv asks for `--format json`, else clap's text.
pub fn refused(why: &clap::Error, argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    use clap::error::ErrorKind;
    let machine = |format: &str| matches!(format, "json" | "ndjson" | "prometheus");
    let json = argv
        .windows(2)
        .any(|pair| pair[0] == "--format" && machine(&pair[1]))
        || argv
            .iter()
            .any(|arg| arg.strip_prefix("--format=").is_some_and(machine));
    let written = match why.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
            return match write!(out, "{}", why.render()) {
                Ok(()) => 0,
                Err(_) => ErrorCode::IoFailed.exit(),
            };
        }
        _ if json => writeln!(err, "{}", FilingsError::Usage(first_line(why)).object(argv)),
        _ => write!(err, "{}", why.render()),
    };
    match written {
        Ok(()) => ErrorCode::InvalidArgument.exit(),
        Err(_) => ErrorCode::IoFailed.exit(),
    }
}

/// clap's message without its `error: ` prefix and the usage lines after it.
fn first_line(why: &clap::Error) -> String {
    let text = why.to_string();
    let line = text.lines().next().unwrap_or_default();
    line.strip_prefix("error: ").unwrap_or(line).to_owned()
}

/// `filings show`'s records, one compact line each with `type` and `sequence`, then the
/// envelope without them as the `summary` line.
fn render_ndjson(value: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    let mut summary = value.clone();
    let records = summary["filers"]
        .as_object_mut()
        .and_then(|filers| filers.remove("records"))
        .and_then(|records| records.as_array().cloned())
        .unwrap_or_default();
    let mut sequence = 0_usize;
    for record in records {
        let mut line = json!({"type": "filer", "sequence": sequence});
        if let (Some(line), Value::Object(fields)) = (line.as_object_mut(), record) {
            line.extend(fields);
        }
        writeln!(out, "{line}")?;
        sequence += 1;
    }
    let mut line = json!({"type": "summary", "sequence": sequence});
    if let (Some(line), Value::Object(fields)) = (line.as_object_mut(), summary) {
        line.extend(fields);
    }
    writeln!(out, "{line}")
}

/// `filings show` for a person, the JSON's facts: per record its CIK and state, then each other
/// field it holds as compact JSON (`-` for null); then the envelope as `render_human` writes it.
fn render_records(value: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    let text = |field: &Value| field.as_str().map_or_else(|| "-".to_owned(), str::to_owned);
    for record in value["filers"]["records"].as_array().into_iter().flatten() {
        writeln!(out, "{} {}", text(&record["cik"]), text(&record["state"]))?;
        let fields = record.as_object().into_iter().flatten();
        for (name, field) in fields.filter(|(name, _)| !show::KEPT.contains(&name.as_str())) {
            match field {
                Value::Null => writeln!(out, "  {name:<24} -")?,
                other => writeln!(out, "  {name:<24} {other}")?,
            }
        }
    }
    let mut envelope = value.clone();
    if let Some(filers) = envelope["filers"].as_object_mut() {
        filers.remove("records");
    }
    render_human(&envelope, out)
}

/// The human rendering of a result: its scalar fields one per line, then each list's length.
fn render_human(value: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    let Some(fields) = value.as_object() else {
        return writeln!(out, "{value}");
    };
    for (name, field) in fields {
        match field {
            Value::Array(items) => writeln!(out, "{name:<20} {} entries", items.len())?,
            Value::Object(_) => writeln!(out, "{name:<20} {field}")?,
            other => writeln!(out, "{name:<20} {other}")?,
        }
    }
    Ok(())
}
