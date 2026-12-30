//! The command line: one parser, one renderer, and `schema` and each leaf's `--help` generated
//! from the parser's own metadata, [`ErrorCode`]'s table and the leaves below, so neither can
//! drift from the options or from an exit. The group help's exit line is a literal.

use std::any::TypeId;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum, ValueHint};
use serde_json::{json, Value};
use vendor_wire::{credential, SystemClock};

use crate::calendar;
use crate::collect::{self, COLLECT_SCHEMA};
use crate::error::{ErrorCode, MarketError, ERROR_SCHEMA};
use crate::ledger::{self, ANSWER_IS_NO, LEDGER_SCHEMA, PROM_SCHEMA};
use crate::pace_option::Pace;
use crate::pack::{self, PACK_SCHEMA};
use crate::snapshot::{self, SNAPSHOT_SCHEMA};
use crate::verify::{self, VERIFY_SCHEMA};

pub const SCHEMA_SCHEMA: &str = "marketvault.schema/1";
/// The file holding the vendor's key. No variable holds the key itself (section 13.6).
pub const KEY_FILE_VARIABLE: &str = "MASSIVE_API_KEY_FILE";
const KEY_FILE: (&str, &str) = (
    KEY_FILE_VARIABLE,
    "a file holding the vendor's key, readable by its owner alone",
);
/// The one option whose default is a leaf's: [`Leaf::format`].
const FORMAT_OPTION: &str = "format";
/// Section 5.1's iff rule: stdout carries the result for these exits only.
pub const STDOUT_EXITS: [u8; 3] = [0, 1, 8];

#[derive(Parser, Debug)]
#[command(
    name = "marketvault",
    about = "The market context: which sessions' daily bars the vendor served, as counts and days."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Ask the vendor for the sessions the store does not hold.
    Sessions {
        #[command(subcommand)]
        action: SessionsAction,
    },
    /// Which sessions the store holds, as of an instant.
    Ledger {
        #[command(subcommand)]
        action: LedgerAction,
    },
    /// One consistent copy of market.sqlite3, taken under the store's lease, for the backup.
    Snapshot(SnapshotArgs),
    /// Read or copy the blob tree.
    Blobs {
        #[command(subcommand)]
        action: BlobsAction,
    },
    /// The command tree, its outputs, exits and error codes.
    Schema(SchemaArgs),
}

#[derive(Subcommand, Debug)]
pub enum SessionsAction {
    /// One ledgered run: robots.txt, then each missing session: those never asked, oldest first,
    /// then the others, least recently asked first.
    Collect(CollectArgs),
}

#[derive(Args, Debug)]
pub struct CollectArgs {
    /// The store directory: LOCK, market.sqlite3 and blobs/.
    #[arg(long)]
    pub store: PathBuf,
    #[command(flatten)]
    pub pace: Pace,
    /// The session calendar, a marketvault.sessions/1 file.
    #[arg(long)]
    pub calendar: PathBuf,
    /// No request is reserved after this RFC 3339 instant; without it, no deadline; not with
    /// --deadline-after.
    #[arg(long, conflicts_with = "deadline_after")]
    pub deadline: Option<DateTime<Utc>>,
    /// No request is reserved after this many seconds, 1 or more, from the run's start: a unit's
    /// form; not with --deadline.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub deadline_after: Option<u32>,
    /// Plan from the calendar and the store, read only: nothing is made, swept or sent. The order
    /// is a run's, but a run first closes an attempt a dead writer left open and so asks that
    /// session last.
    #[arg(long)]
    pub dry_run: bool,
    /// How many sessions of `plan`, and how many attempts of `unusable`, those that held nothing,
    /// the report lists.
    #[arg(long, default_value_t = collect::DEFAULT_LIMIT)]
    pub limit: usize,
    /// Accepted for scripts: the command never prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Subcommand, Debug)]
pub enum LedgerAction {
    /// Of the sessions that may be asked at --at, which are held and which are missing, the
    /// missing in the order a run started at --at asks them.
    Check(CheckArgs),
}

#[derive(Args, Debug)]
pub struct CheckArgs {
    /// The instant the answer is as of, RFC 3339: only a row closed by it counts.
    #[arg(long)]
    pub at: DateTime<Utc>,
    /// The store directory, read only.
    #[arg(long)]
    pub store: PathBuf,
    /// The session calendar, a marketvault.sessions/1 file.
    #[arg(long)]
    pub calendar: PathBuf,
    #[command(flatten)]
    pub output: CheckOutput,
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
    #[command(flatten)]
    pub output: Output,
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
    /// The log whose blobs rows are packed: the backup's snapshot of market.sqlite3.
    #[arg(long)]
    pub log: PathBuf,
    /// `<pack> <bytes> <sha256>` per line: every pack the backup folder holds.
    #[arg(long)]
    pub have: PathBuf,
    /// A directory holding the folder's manifests under their own names.
    #[arg(long)]
    pub manifests: PathBuf,
    /// The tar to write, never replaced; its manifest is written beside it. Required without
    /// --dry-run; not with it.
    #[arg(long, required_unless_present = "dry_run", conflicts_with = "dry_run")]
    pub out: Option<PathBuf>,
    /// Plan and write nothing: exit 1 while a blob is left to pack.
    #[arg(long)]
    pub dry_run: bool,
    /// Accepted for scripts: the command never prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Args, Debug)]
pub struct VerifyArgs {
    /// The store directory: market.sqlite3 and blobs/, read only.
    #[arg(long)]
    pub store: PathBuf,
    /// The failures listed; `failed` and `listing_failed` count them all.
    #[arg(long, default_value_t = verify::DEFAULT_LIMIT)]
    pub limit: usize,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Args, Debug)]
pub struct SchemaArgs {
    /// A command path, such as `sessions collect`; without one, every command.
    pub command: Vec<String>,
    #[command(flatten)]
    pub output: Output,
}

#[derive(Args, Debug)]
pub struct Output {
    /// Without it: json for schema, human for every other command.
    #[arg(long, value_enum)]
    pub format: Option<Format>,
    /// Alias of --format json.
    #[arg(long, conflicts_with = "format")]
    pub json: bool,
}

impl Output {
    fn or(&self, default: Format) -> Format {
        if self.json {
            Format::Json
        } else {
            self.format.unwrap_or(default)
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Human,
    Json,
    /// No command's but `ledger check`'s, through [`CheckFormat`].
    #[value(skip)]
    Prometheus,
}

impl Format {
    const fn name(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Json => "json",
            Self::Prometheus => "prometheus",
        }
    }
}

/// `ledger check`'s own output options: [`Output`]'s, with the gauges as a third format.
#[derive(Args, Debug)]
pub struct CheckOutput {
    /// Without it: human. prometheus: the gauges the alerts read, for a node-exporter textfile.
    #[arg(long, value_enum)]
    pub format: Option<CheckFormat>,
    /// Alias of --format json.
    #[arg(long, conflicts_with = "format")]
    pub json: bool,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckFormat {
    Human,
    Json,
    Prometheus,
}

impl From<&CheckOutput> for Output {
    fn from(output: &CheckOutput) -> Self {
        Self {
            format: output.format.map(|format| match format {
                CheckFormat::Human => Format::Human,
                CheckFormat::Json => Format::Json,
                CheckFormat::Prometheus => Format::Prometheus,
            }),
            json: output.json,
        }
    }
}

/// What one leaf command's help and its `schema` entry state beside its options.
struct Leaf {
    path: &'static str,
    output: &'static str,
    /// The schema of what `--format prometheus` writes, for the command that takes it.
    gauges: Option<&'static str>,
    /// The format without `--format` and `--json`.
    format: Format,
    /// What a run does to the world.
    writes_store: bool,
    sends_requests: bool,
    /// Each variable the command reads, and what it holds.
    env: &'static [(&'static str, &'static str)],
    /// What exit 0 means.
    done: &'static str,
    /// What exit 1, "the answer is no", means; `None` for a command that never answers no.
    no: Option<&'static str>,
    /// What exit 8 means for a command whose report names no error code under it.
    incomplete: Option<&'static str>,
    /// Each code the command ends under and what it means here; its exit is the table's.
    codes: &'static [(ErrorCode, &'static str)],
    example: &'static str,
}

const COLLECT: Leaf = Leaf {
    path: "sessions collect",
    output: COLLECT_SCHEMA,
    gauges: None,
    format: Format::Human,
    writes_store: true,
    sends_requests: true,
    env: &[KEY_FILE],
    done: "no session that may be asked is missing: the run held each or closed it outside_history, or planned none and asked nothing; under --dry-run, the plan",
    no: None,
    incomplete: None,
    codes: &[
        (ErrorCode::InvalidArgument, ""),
        (ErrorCode::InputAbsent, "the calendar file, the key file or the pace root"),
        (ErrorCode::InputUnparseable, "the calendar; a key holding a character that is not printable ASCII"),
        (ErrorCode::InputSchemaMismatch, "another user_version"),
        (ErrorCode::CalendarUncovered, "the calendar ends before the run's day or starts after the backfill's start"),
        (ErrorCode::CredentialKeyMissing, ""),
        (ErrorCode::CredentialKeyExposed, ""),
        (ErrorCode::IoFailed, ""),
        (ErrorCode::PaceRootSplit, ""),
        (ErrorCode::RobotsRefused, "robots.txt disallows the path, does not parse, states a Crawl-delay over the pace, is over the body limit or is answered a status that is not 200, 404, 429 or 5xx; the run's report in details"),
        (ErrorCode::LeaseHeld, "another writer holds the lease, or another connection kept the log locked past SQLite's busy wait"),
        (ErrorCode::RobotsStopped, "robots.txt was answered 429 or 5xx, or not at all; the run's report in details"),
        (ErrorCode::GateRefused, "the run's report in details"),
        (ErrorCode::VendorUnreachable, "a session stays missing, the run held none and each answer that held none was a transient failure; the run's report in details"),
        (ErrorCode::PartialCollect, "a session stays missing, and the run held one or the deadline came before any answer failed"),
        (ErrorCode::VendorRefusedAll, "a session stays missing, the run held none and an answer was a permanent failure"),
    ],
    example: "marketvault sessions collect --store /var/lib/marketvault --pace-root /var/lib/shared --calendar sessions.json --format json",
};
const SCHEMA: Leaf = Leaf {
    path: "schema",
    output: SCHEMA_SCHEMA,
    gauges: None,
    format: Format::Json,
    writes_store: false,
    sends_requests: false,
    env: &[],
    done: "the schema",
    no: None,
    incomplete: None,
    codes: &[(
        ErrorCode::InvalidArgument,
        "no command has the path asked for",
    )],
    example: "marketvault schema sessions collect",
};
const CHECK: Leaf = Leaf {
    path: "ledger check",
    output: LEDGER_SCHEMA,
    gauges: Some(PROM_SCHEMA),
    format: Format::Human,
    writes_store: false,
    sends_requests: false,
    env: &[],
    done: "no session that may be asked at --at is missing",
    no: Some("a session that may be asked at --at is missing, and the report names each"),
    incomplete: None,
    codes: &[
        (ErrorCode::InvalidArgument, ""),
        (ErrorCode::InputAbsent, "the store or the calendar file"),
        (ErrorCode::InputUnparseable, "the calendar; a stored session that is no day"),
        (ErrorCode::InputSchemaMismatch, "another user_version"),
        (ErrorCode::CalendarUncovered, "the calendar ends before the day before --at or starts after the backfill's start"),
        (ErrorCode::IoFailed, ""),
        (ErrorCode::LeaseHeld, "another connection kept the log locked past SQLite's busy wait"),
    ],
    example: "marketvault ledger check --at 2026-12-28T10:30:00Z --store /var/lib/marketvault --calendar sessions.json --format json",
};
const SNAPSHOT: Leaf = Leaf {
    path: "snapshot",
    output: SNAPSHOT_SCHEMA,
    gauges: None,
    format: Format::Human,
    writes_store: false,
    sends_requests: false,
    env: &[],
    done: "the copy is written, or a dry run found every input",
    no: None,
    incomplete: None,
    codes: &[
        (ErrorCode::InvalidArgument, "--out exists"),
        (ErrorCode::InputAbsent, "no market.sqlite3, or no directory for --out"),
        (ErrorCode::InputUnparseable, "the copy fails quick_check"),
        (ErrorCode::IoFailed, ""),
        (ErrorCode::LeaseHeld, "a writer holds the lease, or a connection outside it kept the log locked past the busy wait"),
    ],
    example: "marketvault snapshot --store /var/lib/marketvault --out /var/backup/market.sqlite3 --format json",
};
const VERIFY: Leaf = Leaf {
    path: "blobs verify",
    output: VERIFY_SCHEMA,
    gauges: None,
    format: Format::Human,
    writes_store: false,
    sends_requests: false,
    env: &[],
    done: "every blob read back to its digest, the tree was walked whole, and every row of blobs names a blob of its length; staging leftovers and digests held as both files are counted and do not change the exit",
    no: Some("a blob failed, a file in the tree names no digest, a directory could not be listed, or a row names a blob absent or of another length"),
    incomplete: None,
    codes: &[
        (ErrorCode::InvalidArgument, ""),
        (ErrorCode::InputAbsent, "no market.sqlite3"),
        (ErrorCode::InputSchemaMismatch, "another user_version"),
        (ErrorCode::IoFailed, ""),
        (ErrorCode::LeaseHeld, "another connection kept the log locked past SQLite's busy wait"),
    ],
    example: "marketvault blobs verify --store /var/lib/marketvault --format json",
};
const PACK: Leaf = Leaf {
    path: "blobs pack",
    output: PACK_SCHEMA,
    gauges: None,
    format: Format::Human,
    writes_store: false,
    sends_requests: false,
    env: &[],
    done: "every blob the log names is in a pack that counts, and the folder is whole",
    no: Some("a dry run with blobs left to pack"),
    incomplete: Some("a pack is lost or unrecorded, or a blob the log names is absent or does not read back; every other blob left is packed, and the next night tries again"),
    codes: &[
        (ErrorCode::InvalidArgument, "--out or its manifest exists"),
        (ErrorCode::InputAbsent, "the log, the pack listing or the manifest directory"),
        (ErrorCode::InputUnparseable, "a pack listing line"),
        (ErrorCode::InputSchemaMismatch, "the log's user_version"),
        (ErrorCode::IoFailed, ""),
        (ErrorCode::LeaseHeld, "another connection kept --log locked past SQLite's busy wait"),
    ],
    example: "marketvault blobs pack --store /var/lib/marketvault --log /var/backup/market.sqlite3 --have /var/backup/packs.txt --manifests /var/backup/manifests --out /var/backup/blobs.tar --format json",
};
const LEAVES: [&Leaf; 6] = [&COLLECT, &CHECK, &SNAPSHOT, &VERIFY, &PACK, &SCHEMA];
/// The exit of a run that leaves the folder or the store not whole: `Packed::exit`'s.
const INCOMPLETE: u8 = 8;

/// A leaf's exit lines, from [`ErrorCode`]'s table: under each exit its codes, then what that
/// exit's class does to the streams. A leaf's own exit 8 comes last: its codes list none.
fn exits(leaf: &Leaf) -> Vec<(u8, String)> {
    let listed: BTreeSet<u8> = leaf.codes.iter().map(|(code, _)| code.exit()).collect();
    let mut exits = vec![(0, leaf.done.to_owned())];
    if let Some(no) = leaf.no {
        exits.push((ANSWER_IS_NO, format!("{no}: the result on stdout")));
    }
    for exit in listed {
        let under = || leaf.codes.iter().filter(|(code, _)| code.exit() == exit);
        let codes: Vec<String> = under()
            .map(|(code, means)| match *means {
                "" => code.name().to_owned(),
                means => format!("{} ({means})", code.name()),
            })
            .collect();
        let streams = if STDOUT_EXITS.contains(&exit) {
            "the result on stdout, exit.error_code naming which"
        } else if under().any(|(code, _)| code.retryable()) {
            "retryable, stdout empty"
        } else {
            "stdout empty"
        };
        exits.push((exit, format!("{}: {streams}", codes.join(", "))));
    }
    if let Some(incomplete) = leaf.incomplete {
        exits.push((INCOMPLETE, format!("{incomplete}: the result on stdout")));
    }
    exits
}

const HEAD: &str = "{about}\n\nUSAGE:\n  {usage}\n";
const GROUP_HELP: &str = "\nCOMMANDS:\n{subcommands}\n\nOPTIONS:\n{options}\n\nOUTPUT:\n  One JSON value on stdout under --format json; `marketvault schema` names each command's.\n\nEXIT CODES:\n  0 ok   1 the answer is no   2 usage, input, credential, io   4 not found   7 retryable   8 partial\n\nEXAMPLES:\n  marketvault schema --format json\n";

/// A leaf's help: the fixed headings, filled from its [`Leaf`], with its arguments when it
/// takes one and its variables when it reads one.
fn leaf_help(leaf: &Leaf, positional: bool) -> String {
    let lines: String = exits(leaf)
        .iter()
        .map(|(code, means)| format!("  {code}  {means}\n"))
        .collect();
    let on_stdout: Vec<String> = exits(leaf)
        .iter()
        .filter(|(code, _)| STDOUT_EXITS.contains(code))
        .map(|(code, _)| code.to_string())
        .collect();
    let arguments = if positional {
        "ARGUMENTS:\n{positionals}\n\n"
    } else {
        ""
    };
    let variables: String = leaf
        .env
        .iter()
        .map(|(name, holds)| format!("  {name}  {holds}\n"))
        .collect();
    let (gauges, or_gauges) = leaf.gauges.map_or_else(Default::default, |schema| {
        (
            format!(", or the gauges of {schema} under --format prometheus"),
            " or prometheus",
        )
    });
    let environment = if variables.is_empty() {
        variables
    } else {
        format!("ENVIRONMENT:\n{variables}\n")
    };
    format!(
        "{HEAD}\n{arguments}OPTIONS:\n{{options}}\n\n{environment}OUTPUT:\n  stdout: for exit {}, one {} object under --format json or its fields, one a line, under --format human{gauges}; nothing otherwise.\n  stderr: for every other exit, one {ERROR_SCHEMA} object under --format json{or_gauges} or `error: <code> (retryable <bool>): <text>` under --format human.\n  Without --format and --json: {}.\n  No stream holds a price, a volume or a return.\n\nEXIT CODES:\n{lines}\nEXAMPLES:\n  {}\n",
        on_stdout.join(" or "),
        leaf.output,
        leaf.format.name(),
        leaf.example
    )
}

/// The parser, every level's help under the fixed headings. The parser has no `help`
/// subcommand: `--help` and `-h` print help, and the manifest lists no `help` command.
#[must_use]
pub fn command() -> clap::Command {
    let titled =
        |path: String, command: clap::Command| match LEAVES.iter().find(|leaf| leaf.path == path) {
            Some(leaf) => {
                let positional = command.get_positionals().next().is_some();
                command.help_template(leaf_help(leaf, positional))
            }
            None => command.help_template(format!("{HEAD}{GROUP_HELP}")),
        };
    Cli::command()
        .disable_help_subcommand(true)
        .help_template(format!("{HEAD}{GROUP_HELP}"))
        .mut_subcommands(|group| {
            let name = group.get_name().to_owned();
            titled(name.clone(), group)
                .mut_subcommands(|leaf| titled(format!("{name} {}", leaf.get_name()), leaf))
        })
}

/// `argv` read by [`command`], so `--help` is the generated one.
pub fn parse(argv: &[String]) -> Result<Cli, clap::Error> {
    Cli::from_arg_matches(&command().try_get_matches_from(argv)?)
}

/// One option as the manifest states it: its type and its default, and no value of the parser.
fn option(arg: &clap::Arg, leaf: Option<&Leaf>) -> Value {
    let name = arg
        .get_long()
        .map_or_else(|| arg.get_id().to_string(), str::to_owned);
    let values: Vec<String> = arg
        .get_possible_values()
        .iter()
        .map(|value| value.get_name().to_owned())
        .collect();
    let flag = !arg.get_action().takes_values();
    let parsed = arg.get_value_parser().type_id();
    let counted = parsed == TypeId::of::<usize>() || parsed == TypeId::of::<u32>();
    let kind = match (flag, values.is_empty(), arg.get_value_hint()) {
        (true, _, _) => "flag",
        (false, false, _) => "enum",
        (false, true, ValueHint::AnyPath) => "path",
        (false, true, _) if counted => "integer",
        (false, true, _) => "string",
    };
    let stated = arg
        .get_default_values()
        .first()
        .map(|value| value.to_string_lossy());
    let default = if flag {
        json!(false)
    } else if name == FORMAT_OPTION {
        json!(leaf.map(|leaf| leaf.format.name()))
    } else if kind == "integer" {
        json!(stated.and_then(|value| value.parse::<u64>().ok()))
    } else {
        json!(stated)
    };
    json!({
        "name": name,
        "positional": arg.is_positional(),
        "required": arg.is_required_set(),
        "type": kind,
        "values": (kind == "enum").then_some(values),
        "default": default,
        "doc": arg.get_help().map(ToString::to_string),
    })
}

/// The manifest, generated from the parser: every leaf command whose path starts with `asked`,
/// with its options, and the variables those commands read. No such command is
/// `invalid_argument`.
pub fn schema(asked: &[String]) -> Result<Value, MarketError> {
    let mut commands = Vec::new();
    let mut read: BTreeSet<(&str, &str)> = BTreeSet::new();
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
        for (path, command) in leaves {
            let words: Vec<&str> = path.split(' ').collect();
            if !words.iter().zip(asked).all(|(word, asked)| word == asked)
                || asked.len() > words.len()
            {
                continue;
            }
            let leaf = LEAVES.iter().copied().find(|leaf| leaf.path == path);
            read.extend(leaf.iter().flat_map(|leaf| leaf.env));
            let options: Vec<Value> = command
                .get_arguments()
                .map(|arg| option(arg, leaf))
                .collect();
            commands.push(json!({
                "path": words,
                "doc": command.get_about().map(ToString::to_string),
                "options": options,
                "output": leaf.map(|leaf| leaf.output),
                "gauges": leaf.and_then(|leaf| leaf.gauges),
                "writes_store": leaf.map(|leaf| leaf.writes_store),
                "sends_requests": leaf.map(|leaf| leaf.sends_requests),
                "env": leaf.map(|leaf| leaf.env
                    .iter()
                    .map(|(name, _)| *name)
                    .collect::<Vec<&str>>()),
                "exits": leaf.map(|leaf| exits(leaf)
                    .into_iter()
                    .map(|(code, means)| (code.to_string(), json!(means)))
                    .collect::<serde_json::Map<String, Value>>()),
                "example": leaf.map(|leaf| leaf.example.split(' ').collect::<Vec<&str>>()),
            }));
        }
    }
    if commands.is_empty() {
        return Err(MarketError::Usage(format!(
            "no command has the path {}",
            asked.join(" ")
        )));
    }
    Ok(json!({
        "schema": SCHEMA_SCHEMA,
        "commands": commands,
        "env": read
            .iter()
            .map(|(name, holds)| json!({"name": name, "doc": holds}))
            .collect::<Vec<Value>>(),
        "error_codes": ErrorCode::ALL.map(|code| json!({
            "code": code.name(),
            "exit": code.exit(),
            "retryable": code.retryable(),
        })),
        "error": ERROR_SCHEMA,
        "stdout_carries_the_result_for_exits": STDOUT_EXITS,
    }))
}

/// Every input is read before the store or the network: the key, the calendar, the pace root.
/// The key goes to [`collect::wire_for`] and nowhere else; a dry run reads it and builds no wire.
fn collect(args: &CollectArgs) -> Result<(Value, u8), MarketError> {
    let key = credential::read(KEY_FILE_VARIABLE, |name| std::env::var_os(name))?;
    let calendar = calendar::read(&args.calendar)?;
    let pace_root = args.pace.resolve(&args.store)?;
    let deadline = args.deadline.map(collect::Deadline::At);
    let ask = collect::Ask {
        store: args.store.clone(),
        calendar,
        deadline: deadline.or(args.deadline_after.map(collect::Deadline::After)),
        limit: args.limit,
    };
    let report = if args.dry_run {
        collect::dry_run(&ask, &SystemClock)?
    } else {
        collect::run(&ask, &collect::wire_for(&key, &pace_root), &SystemClock)?
    };
    Ok((report.value, report.exit))
}

/// A reader: the calendar and the store, at the instant argv names. No clock is read.
fn check(args: &CheckArgs) -> Result<(Value, u8), MarketError> {
    let asked = ledger::Asked {
        at: args.at,
        store: args.store.clone(),
        calendar: calendar::read(&args.calendar)?,
    };
    let checked = ledger::check(&asked)?;
    Ok((checked.value, checked.exit))
}

/// The copy goes where `--out` says; an `--out` inside the store is not refused.
fn snapshot(args: &SnapshotArgs) -> Result<(Value, u8), MarketError> {
    let ask = snapshot::Ask {
        store: args.store.clone(),
        out: args.out.clone(),
        dry_run: args.dry_run,
    };
    Ok((snapshot::run(&ask)?, 0))
}

/// The pack goes where `--out` says; an `--out` inside the store is not refused.
fn pack(args: &PackArgs) -> Result<(Value, u8), MarketError> {
    pack::run(&pack::Ask {
        store: args.store.clone(),
        log: args.log.clone(),
        have: args.have.clone(),
        manifests: args.manifests.clone(),
        out: args.out.clone(),
    })
}

/// Runs one command and writes its streams through [`render`]. Returns the exit.
pub fn run(cli: &Cli, argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let (answered, format) = match &cli.command {
        Command::Sessions {
            action: SessionsAction::Collect(args),
        } => (collect(args), args.output.or(COLLECT.format)),
        Command::Ledger {
            action: LedgerAction::Check(args),
        } => (check(args), Output::from(&args.output).or(CHECK.format)),
        Command::Snapshot(args) => (snapshot(args), args.output.or(SNAPSHOT.format)),
        Command::Blobs {
            action: BlobsAction::Verify(args),
        } => (
            verify::run(&args.store, args.limit),
            args.output.or(VERIFY.format),
        ),
        Command::Blobs {
            action: BlobsAction::Pack(args),
        } => (pack(args), args.output.or(PACK.format)),
        Command::Schema(args) => (
            schema(&args.command).map(|value| (value, 0)),
            args.output.or(SCHEMA.format),
        ),
    };
    render(&answered, format, argv, out, err)
}

/// One command's streams: the result on stdout, else one error on stderr and nothing on stdout.
/// Returns the exit.
pub fn render(
    answered: &Result<(Value, u8), MarketError>,
    format: Format,
    argv: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let written = match (answered, format) {
        (Ok((value, _)), Format::Json) => writeln!(out, "{value}"),
        (Ok((value, _)), Format::Human) => render_human(value, out),
        (Ok((value, _)), Format::Prometheus) => ledger::prometheus(value, out),
        (Err(why), Format::Json | Format::Prometheus) => {
            writeln!(err, "{}", why.object(argv, &help_of(argv)))
        }
        (Err(why), Format::Human) => writeln!(
            err,
            "error: {} (retryable {}): {}",
            why.code().name(),
            why.code().retryable(),
            why
        ),
    };
    match (written, answered) {
        (Err(_), _) => ErrorCode::IoFailed.exit(),
        (Ok(()), Ok((_, exit))) => *exit,
        (Ok(()), Err(why)) => why.code().exit(),
    }
}

/// The leaf `argv` names by its leading words.
fn leaf_of(argv: &[String]) -> Option<&'static Leaf> {
    LEAVES.iter().copied().find(|leaf| {
        let words: Vec<&str> = leaf.path.split(' ').collect();
        argv.get(1..=words.len())
            .is_some_and(|given| given.iter().map(String::as_str).eq(words.iter().copied()))
    })
}

/// The argv that prints the help of the command `argv` names, or of the binary.
fn help_of(argv: &[String]) -> Vec<String> {
    let path = leaf_of(argv).map_or("", |leaf| leaf.path);
    argv.iter()
        .take(1)
        .cloned()
        .chain(path.split_whitespace().map(str::to_owned))
        .chain(["--help".to_owned()])
        .collect()
}

/// A refusal of the parser: help is a result on stdout, exit 0; anything else is
/// `invalid_argument` carrying the parser's whole text, in the format argv asks for, else the
/// format of the command it names, else human.
pub fn refused(why: &clap::Error, argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    use clap::error::ErrorKind;
    let text = why.render().to_string();
    let text = match why.kind() {
        ErrorKind::DisplayHelp => {
            return match write!(out, "{text}") {
                Ok(()) => 0,
                Err(_) => ErrorCode::IoFailed.exit(),
            };
        }
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            format!("a command is required\n\n{text}")
        }
        _ => text.strip_prefix("error: ").unwrap_or(&text).to_owned(),
    };
    let asked = [Format::Json, Format::Prometheus, Format::Human]
        .into_iter()
        .find(|format| {
            let name = format.name();
            argv.iter()
                .any(|arg| *arg == format!("--{FORMAT_OPTION}={name}"))
                || argv
                    .windows(2)
                    .any(|pair| pair[0] == format!("--{FORMAT_OPTION}") && pair[1] == name)
                || (*format == Format::Json && argv.iter().any(|arg| arg == "--json"))
        });
    let format = asked
        .or_else(|| leaf_of(argv).map(|leaf| leaf.format))
        .unwrap_or(Format::Human);
    let refusal = Err(MarketError::Usage(text.trim_end().to_owned()));
    render(&refusal, format, argv, out, err)
}

/// The human rendering of a result, the JSON's facts: one field per line, a scalar as itself and
/// an object or a list as compact JSON.
fn render_human(value: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    let Some(fields) = value.as_object() else {
        return writeln!(out, "{value}");
    };
    for (name, field) in fields {
        writeln!(out, "{name:<20} {field}")?;
    }
    Ok(())
}
