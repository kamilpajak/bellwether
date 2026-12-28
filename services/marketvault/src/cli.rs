//! The command line: one parser, one renderer, and `schema` and each `--help` generated from the
//! parser's own metadata, [`ErrorCode::ALL`] and the tables below, so neither can drift from the
//! options.

use std::io::Write;
use std::path::PathBuf;

use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use serde_json::{json, Value};
use vendor_wire::{credential, SystemClock};

use crate::calendar;
use crate::collect::{self, COLLECT_SCHEMA};
use crate::error::{ErrorCode, MarketError, ERROR_SCHEMA};
use crate::pace_option::Pace;

pub const SCHEMA_SCHEMA: &str = "marketvault.schema/1";
/// The file holding the vendor's key. No variable holds the key itself (section 13.6).
pub const KEY_FILE_VARIABLE: &str = "MASSIVE_API_KEY_FILE";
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
    /// The command tree, its outputs, exits and error codes.
    Schema(SchemaArgs),
}

#[derive(Subcommand, Debug)]
pub enum SessionsAction {
    /// One ledgered run: robots.txt, then each missing session, oldest first.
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
    /// Accepted for scripts: the command never prompts.
    #[arg(long)]
    pub non_interactive: bool,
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
}

/// What one leaf command's help and its `schema` entry state beside its options.
struct Leaf {
    path: &'static str,
    output: &'static str,
    exits: &'static [(u8, &'static str)],
    example: &'static str,
}

const LEAVES: [Leaf; 2] = [
    Leaf {
        path: "sessions collect",
        output: COLLECT_SCHEMA,
        exits: &[
            (0, "no session that may be asked is missing: the run held each, or planned none and asked nothing"),
            (2, "invalid_argument, input_unparseable (the calendar; a key holding white space or a control character), input_schema_mismatch (another user_version), calendar_uncovered, credential_key_missing, credential_key_exposed, pace_root_split, io_failed"),
            (4, "input_absent: the calendar file, the key file or the pace root"),
            (7, "lease_held, robots_stopped, gate_refused, vendor_unreachable (the run held no session and the answer that stopped it was a transient failure): retryable, stdout empty; the last three carry the run's report in details"),
            (8, "partial_collect (the run held a session and a later answer stopped it), vendor_refused_all (it held none and the answer that stopped it was a permanent failure): the report on stdout, exit.error_code naming which"),
        ],
        example: "marketvault sessions collect --store /var/lib/marketvault --pace-root /var/lib/shared --calendar sessions.json --format json",
    },
    Leaf {
        path: "schema",
        output: SCHEMA_SCHEMA,
        exits: &[
            (0, "the schema"),
            (2, "invalid_argument: no command has the path asked for"),
        ],
        example: "marketvault schema sessions collect",
    },
];

const HEAD: &str = "{about}\n\nUSAGE:\n  {usage}\n";
const GROUP_HELP: &str = "\nCOMMANDS:\n{subcommands}\n\nOPTIONS:\n{options}\n\nOUTPUT:\n  One JSON value on stdout under --format json; `marketvault schema` names each command's.\n\nEXIT CODES:\n  0 ok   2 usage, input, credential, io   4 not found   7 retryable   8 partial\n\nEXAMPLES:\n  marketvault schema --format json\n";

/// A leaf's help after its options: the fixed headings, filled from its [`Leaf`].
fn leaf_help(leaf: &Leaf) -> String {
    let exits: String = leaf
        .exits
        .iter()
        .map(|(code, means)| format!("  {code}  {means}\n"))
        .collect();
    let on_stdout: Vec<String> = leaf
        .exits
        .iter()
        .filter(|(code, _)| STDOUT_EXITS.contains(code))
        .map(|(code, _)| code.to_string())
        .collect();
    format!(
        "{HEAD}\nOPTIONS:\n{{options}}\n\nOUTPUT:\n  stdout: one {} object for exit {}, nothing otherwise.\n  stderr: one {ERROR_SCHEMA} object for every other exit under --format json; otherwise `error: <code> (retryable <bool>): <text>`.\n  No stream holds a price, a volume or a return.\n\nEXIT CODES:\n{exits}\nEXAMPLES:\n  {}\n",
        leaf.output,
        on_stdout.join(" or "),
        leaf.example
    )
}

/// The parser, every level's help under the fixed headings.
#[must_use]
pub fn command() -> clap::Command {
    let titled =
        |path: String, command: clap::Command| match LEAVES.iter().find(|leaf| leaf.path == path) {
            Some(leaf) => command.help_template(leaf_help(leaf)),
            None => command.help_template(format!("{HEAD}{GROUP_HELP}")),
        };
    Cli::command()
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

/// The manifest, generated from the parser: every leaf command whose path starts with `asked`,
/// with its options. No such command is `invalid_argument`.
pub fn schema(asked: &[String]) -> Result<Value, MarketError> {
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
        for (path, command) in leaves {
            let words: Vec<&str> = path.split(' ').collect();
            if !words.iter().zip(asked).all(|(word, asked)| word == asked)
                || asked.len() > words.len()
            {
                continue;
            }
            let options: Vec<Value> = command
                .get_arguments()
                .map(|arg| {
                    json!({
                        "name": arg.get_long().map_or_else(|| arg.get_id().to_string(), str::to_owned),
                        "positional": arg.is_positional(),
                        "required": arg.is_required_set(),
                        "takes_value": arg.get_action().takes_values(),
                        "values": arg.get_possible_values().iter().map(|value| value.get_name().to_owned()).collect::<Vec<String>>(),
                        "doc": arg.get_help().map(ToString::to_string),
                    })
                })
                .collect();
            let leaf = LEAVES.iter().find(|leaf| leaf.path == path);
            commands.push(json!({
                "path": words,
                "doc": command.get_about().map(ToString::to_string),
                "options": options,
                "output": leaf.map(|leaf| leaf.output),
                "exits": leaf.map(|leaf| leaf
                    .exits
                    .iter()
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
        "env": [
            {"name": KEY_FILE_VARIABLE, "doc": "a file holding the vendor's key, readable by its owner alone"},
        ],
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
/// The key goes to [`collect::wire_for`] and nowhere else.
fn collect(args: &CollectArgs) -> Result<(Value, u8), MarketError> {
    let key = credential::read(KEY_FILE_VARIABLE, |name| std::env::var_os(name))?;
    let calendar = calendar::read(&args.calendar)?;
    let pace_root = args.pace.resolve(&args.store)?;
    let ask = collect::Ask {
        store: args.store.clone(),
        calendar,
    };
    let wire = collect::wire_for(&key, &pace_root);
    let report = collect::run(&ask, &wire, &SystemClock)?;
    Ok((report.value, report.exit))
}

/// Runs one command and writes its streams through [`render`]. Returns the exit.
pub fn run(cli: &Cli, argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let (answered, format) = match &cli.command {
        Command::Sessions {
            action: SessionsAction::Collect(args),
        } => (collect(args), args.output.or(Format::Human)),
        Command::Schema(args) => (
            schema(&args.command).map(|value| (value, 0)),
            args.output.or(Format::Json),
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
        (Err(why), Format::Json) => writeln!(err, "{}", why.object(argv)),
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

/// A refusal of the parser: help is a result on stdout, exit 0; anything else is
/// `invalid_argument`, an object on stderr when argv asks for JSON, else clap's text.
pub fn refused(why: &clap::Error, argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    use clap::error::ErrorKind;
    let json = argv
        .iter()
        .any(|arg| arg == "--json" || arg == "--format=json")
        || argv
            .windows(2)
            .any(|pair| pair[0] == "--format" && pair[1] == "json");
    let written = match why.kind() {
        ErrorKind::DisplayHelp => {
            return match write!(out, "{}", why.render()) {
                Ok(()) => 0,
                Err(_) => ErrorCode::IoFailed.exit(),
            };
        }
        _ if json => writeln!(err, "{}", MarketError::Usage(first_line(why)).object(argv)),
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
