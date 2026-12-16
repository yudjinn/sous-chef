//! The tools as commands: `sous-chef recipe | var | search | layers | ...`.
//!
//! The commands are generated from the MCP tool registry: [`COMMANDS`] says only what a
//! schema cannot (the one-line help for a person, which arguments are positional, which
//! need another name on a command line), and every option, its help and its accepted values
//! come from the tool's argument schema. A tool argument added later is an option without
//! any work here, and a test fails when a new tool has neither a command nor a reason not
//! to have one.
//!
//! The answer is the tool's. Three things differ from a tool call, because the reader is a
//! person or a script and not a model paying for context: there is no output budget unless
//! `--budget` gives one, long values are printed whole instead of going to a handle, and on
//! a terminal the text is laid out by [`crate::term`]. Into a pipe or a file goes the
//! documented text, where only the follow-up calls in the notes differ: they are commands
//! ([`crate::hints`]).

use std::io::Write;

use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, ArgMatches, Command, ValueEnum};
use rmcp::model::JsonObject;
use serde_json::{Value, json};

use crate::complete;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::mcp::{self, Ctx, ToolEntry};
use crate::{hints, render, term};

/// What a tool's schema does not say about its command.
#[derive(Debug, Clone, Copy)]
pub struct ToolCommand {
    /// The tool, and the command of the same name.
    pub tool: &'static str,
    pub about: &'static str,
    /// Arguments given by position, in order; the others are options.
    pub positional: &'static [&'static str],
    /// Positional arguments that must be given although the tool can do without (`-` then
    /// stands for leaving it out).
    pub required: &'static [&'static str],
    /// The output is source or log text, not a table: never laid out.
    pub raw: bool,
}

const fn command(
    tool: &'static str,
    positional: &'static [&'static str],
    about: &'static str,
) -> ToolCommand {
    ToolCommand {
        tool,
        about,
        positional,
        required: &[],
        raw: false,
    }
}

/// The generated commands, in the order of `--help`.
pub const COMMANDS: &[ToolCommand] = &[
    command(
        "recipe",
        &["name"],
        "Show a recipe: files, versions, bbappends, classes, sources, tasks, packages",
    ),
    command(
        "var",
        &["name", "recipe"],
        "Show the final value of a variable and every statement it comes from",
    ),
    command(
        "deps",
        &["recipe"],
        "Show a recipe's dependencies, what depends on it, or who provides a name",
    ),
    ToolCommand {
        required: &["recipe"],
        ..command(
            "compare",
            &["recipe", "name"],
            "Compare a recipe ('-': the configuration), or one variable, across machines, distros or multiconfigs",
        )
    },
    command(
        "overrides",
        &["recipe"],
        "Show the OVERRIDES in effect, the statements they select, and overrides that match nothing",
    ),
    command(
        "search",
        &["query"],
        "Find statements, text or a regular expression in the layers",
    ),
    ToolCommand {
        raw: true,
        ..command(
            "item",
            &["loc"],
            "Print the lines of a pointer (layer:path:A-B) or of a named statement",
        )
    },
    command(
        "class",
        &["name"],
        "Show a class: which file wins, its interface and tasks, who inherits it",
    ),
    command(
        "layers",
        &[],
        "List the layers; or what is shadowed, what the bbappends match, what is incompatible",
    ),
    command(
        "kconfig",
        &["option"],
        "Show the kernel's config fragments, what sets a CONFIG_ option, or why it did not take",
    ),
    command(
        "devicetree",
        &["node"],
        "Show the device trees a machine builds, the files of one, or what sets a node",
    ),
    command(
        "image",
        &["image", "package"],
        "Show what an image holds or would hold, why a package is in it, or what changed between builds",
    ),
    command(
        "pkgdata",
        &["path"],
        "Find the package and recipe that ship a file, or what a built package holds",
    ),
    command(
        "log",
        &["recipe", "task"],
        "Show the first error of a failed task's log (default: the last failure)",
    ),
    command("sigs", &["recipe", "task"], "Show why a task ran again"),
    command(
        "scaffold",
        &["kind", "name"],
        "Create a recipe, bbappend, layer, class or .inc split (shown only, unless --write)",
    ),
    ToolCommand {
        raw: true,
        ..command(
            "slice",
            &["handle"],
            "Print part of a stored output, by the handle (h:...) another command gave",
        )
    },
    command(
        "status",
        &[],
        "Show the workspace, the index and the build environment sous-chef found",
    ),
];

/// Tools without a generated command, and why.
pub const NOT_GENERATED: &[(&str, &str)] = &[
    ("lint", "its own command, with exit statuses and CI formats"),
    ("audit", "its own command, which writes a report"),
    ("diff", "its own command, which writes the whole diff"),
    ("impact", "its own command, which reads edits from files"),
    (
        "bitbake",
        "background jobs need a server; run bitbake itself",
    ),
];

/// The name of a tool argument on the command line, where it is not the argument's own:
/// `--layer` and `--version` mean something else there.
pub(crate) fn option_name(arg: &str) -> String {
    match arg {
        "layer" => "in-layer".into(),
        "version" => "recipe-version".into(),
        "options" => "option".into(),
        a => a.replace('_', "-"),
    }
}

/// `--format` of the generated commands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum CliFormat {
    /// `table` on a terminal, else `text`.
    #[default]
    Auto,
    /// Aligned columns.
    Table,
    /// Tab-separated, header row first.
    Text,
    /// The same data as JSON.
    Json,
}

impl CliFormat {
    /// Whether the answer is laid out for a person.
    fn for_person(self) -> bool {
        match self {
            CliFormat::Auto => term::is_terminal(),
            CliFormat::Table => true,
            CliFormat::Text | CliFormat::Json => false,
        }
    }
}

/// Every generated command, for [`clap::Command::subcommands`].
pub fn commands() -> Vec<Command> {
    COMMANDS
        .iter()
        .filter_map(|c| Some(build(c, mcp::find_tool(c.tool)?)))
        .collect()
}

/// The kind of value a schema property takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Integer,
    Switch,
    List,
    Object,
}

pub(crate) fn kind_of(property: &Value) -> Kind {
    match property.get("type").and_then(Value::as_str) {
        Some("integer") => Kind::Integer,
        Some("boolean") => Kind::Switch,
        Some("array") => Kind::List,
        Some("object") => Kind::Object,
        _ => Kind::Text,
    }
}

/// The argument schema's properties, compacted (enums in place, `Option<T>` as `T`).
pub(crate) fn properties(tool: &ToolEntry) -> (JsonObject, Vec<String>) {
    let schema = mcp::compact_schema(&(tool.schema)());
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(|v| Some(v.as_str()?.into())).collect())
        .unwrap_or_default();
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    (props, required)
}

fn build(c: &ToolCommand, tool: &ToolEntry) -> Command {
    let (props, required) = properties(tool);
    let mut cmd = Command::new(c.tool).about(c.about);
    for name in c.positional {
        if let Some(p) = props.get(*name) {
            let must = required.iter().any(|r| r == name) || c.required.contains(name);
            cmd = cmd.arg(
                arg(c.tool, name, p)
                    .value_name(name.to_uppercase())
                    .required(must),
            );
        }
    }
    for (name, p) in &props {
        if c.positional.contains(&name.as_str())
            || matches!(name.as_str(), "budget_tokens" | "format")
        {
            continue;
        }
        cmd = cmd.arg(
            arg(c.tool, name, p)
                .long(option_name(name))
                .required(required.contains(name)),
        );
    }
    cmd.arg(
        Arg::new("format")
            .long("format")
            .value_name("FORMAT")
            .value_parser(clap::value_parser!(CliFormat))
            .default_value("auto")
            .help("auto is table on a terminal, text (tab-separated) otherwise"),
    )
    .arg(
        Arg::new("budget_tokens")
            .long("budget")
            .value_name("TOKENS")
            .value_parser(clap::value_parser!(usize))
            .help("Cut the output to about this many tokens, as the MCP tool does (default: everything)"),
    )
}

/// The help text of a schema description, without Markdown code marks and what clap says
/// itself (a switch is off by default).
fn help_text(description: &str) -> String {
    let d = description
        .replace('`', "")
        .replace('\n', " ")
        .replace(" (default false)", "")
        .replace("(default false: ", "(otherwise: ");
    d.trim_end_matches('.').to_string()
}

fn arg(tool: &str, name: &str, property: &Value) -> Arg {
    let description = property
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let a = Arg::new(name.to_string()).help(help_text(description));
    let a = match kind_of(property) {
        Kind::Switch => return a.action(ArgAction::SetTrue),
        Kind::Integer => a.value_name("N").value_parser(clap::value_parser!(u64)),
        Kind::List => a
            .value_name(name.to_uppercase())
            .action(ArgAction::Append)
            .value_delimiter(','),
        Kind::Object => a.value_name("KEY=VALUE").action(ArgAction::Append),
        Kind::Text => a.value_name(name.to_uppercase()),
    };
    let values: Vec<String> = property
        .get("enum")
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(|v| Some(v.as_str()?.into())).collect())
        .unwrap_or_default();
    if !values.is_empty() {
        return a.value_parser(PossibleValuesParser::new(values));
    }
    match complete::source(tool, name) {
        Some(s) => a.add(complete::completer(s)),
        None => a,
    }
}

/// The tool's argument object from a parsed command line. Only what was given is set, so
/// the tool's own defaults apply.
fn arguments(tool: &ToolEntry, m: &ArgMatches) -> Result<JsonObject> {
    let (props, _) = properties(tool);
    let mut out = JsonObject::new();
    for (name, p) in &props {
        if matches!(name.as_str(), "budget_tokens" | "format") {
            continue;
        }
        let value = match kind_of(p) {
            Kind::Switch => m.get_flag(name).then_some(Value::Bool(true)),
            Kind::Integer => m.get_one::<u64>(name).map(|n| json!(n)),
            Kind::Text => m
                .get_one::<String>(name)
                .filter(|s| *s != "-")
                .map(|s| json!(s)),
            Kind::List => m
                .get_many::<String>(name)
                .map(|l| Value::Array(l.map(|s| json!(s)).collect())),
            Kind::Object => match m.get_many::<String>(name) {
                Some(l) => Some(Value::Object(key_values(l)?)),
                None => None,
            },
        };
        if let Some(v) = value {
            out.insert(name.clone(), v);
        }
    }
    Ok(out)
}

/// `KEY=VALUE` pairs as an object. A value that is a JSON object, array or boolean is
/// taken as such, anything else is text (`1.10` is a version, not a number).
fn key_values<'a>(pairs: impl Iterator<Item = &'a String>) -> Result<JsonObject> {
    let mut out = JsonObject::new();
    for p in pairs {
        let (k, v) = p.split_once('=').ok_or_else(|| Error::Invalid {
            msg: format!("--option {p}: give KEY=VALUE"),
        })?;
        let value = match serde_json::from_str::<Value>(v) {
            Ok(j @ (Value::Object(_) | Value::Array(_) | Value::Bool(_))) => j,
            Err(e) if v.starts_with(['{', '[']) => {
                return Err(Error::Invalid {
                    msg: format!("--option {k}: not valid JSON: {e}"),
                });
            }
            _ => json!(v),
        };
        if out.insert(k.to_string(), value).is_some() {
            return Err(Error::Invalid {
                msg: format!("--option {k} is given twice"),
            });
        }
    }
    Ok(out)
}

/// Runs the generated command `name` and prints the answer on stdout.
pub fn run(cfg: &Config, name: &str, m: &ArgMatches) -> Result<()> {
    let missing = || Error::NotFound {
        what: format!("command {name}"),
    };
    let command = COMMANDS
        .iter()
        .find(|c| c.tool == name)
        .ok_or_else(missing)?;
    let tool = mcp::find_tool(name).ok_or_else(missing)?;
    let format = m
        .get_one::<CliFormat>("format")
        .copied()
        .unwrap_or_default();
    let budget = m.get_one::<usize>("budget_tokens").copied();

    let mut args = arguments(tool, m)?;
    args.insert(
        "budget_tokens".into(),
        json!(budget.unwrap_or(render::WHOLE)),
    );
    let wire = if format == CliFormat::Json {
        "json"
    } else {
        "text"
    };
    args.insert("format".into(), wire.into());

    let ctx = Ctx::open(cfg.clone())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let text = rt.block_on(async {
        // Refreshed here, so the answer carries no "reindexed N files" line.
        ctx.index.lock().await.refresh(&ctx.workspace)?;
        (tool.call)(&ctx, args).await
    })?;
    if command.raw || format == CliFormat::Json {
        return print(&text);
    }
    let text = hints::as_commands(name, &text);
    if format.for_person() {
        print(&term::pretty(&text, term::Style::stdout()))
    } else {
        print(&text)
    }
}

/// Prints a command's tab-separated text: laid out on a terminal, as it is otherwise.
pub fn print_text(text: &str) -> Result<()> {
    if term::is_terminal() {
        print(&term::pretty(text, term::Style::stdout()))
    } else {
        print(text)
    }
}

/// Writes an answer to stdout, ending in a newline.
pub fn print(text: &str) -> Result<()> {
    let mut out = Output::stdout();
    out.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        out.write_all(b"\n")?;
    }
    Ok(out.flush()?)
}

/// Stdout or stderr, whose reader may stop early: `sous-chef lint | head` closes the pipe,
/// and rust, unlike C programs, gets an error for the next write instead of a signal. What is
/// written after that goes nowhere, so the command ends as usual, with its own exit status.
pub struct Output<W: Write> {
    to: W,
    closed: bool,
}

impl Output<std::io::StdoutLock<'static>> {
    pub fn stdout() -> Self {
        Output::new(std::io::stdout().lock())
    }
}

impl<W: Write> Output<W> {
    pub fn new(to: W) -> Self {
        Output { to, closed: false }
    }

    fn unless_closed<T>(
        &mut self,
        done: T,
        f: impl FnOnce(&mut W) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        if self.closed {
            return Ok(done);
        }
        match f(&mut self.to) {
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {
                self.closed = true;
                Ok(done)
            }
            r => r,
        }
    }
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.unless_closed(buf.len(), |w| w.write(buf))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.unless_closed((), Write::flush)
    }
}

/// `eprintln!` that does not panic when nobody reads stderr (`2>&1 | head`).
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_a_command_or_a_reason() {
        for t in mcp::TOOLS {
            let generated = COMMANDS.iter().any(|c| c.tool == t.name);
            let excused = NOT_GENERATED.iter().any(|(n, _)| *n == t.name);
            assert!(generated != excused, "{}", t.name);
        }
        assert_eq!(COMMANDS.len() + NOT_GENERATED.len(), mcp::TOOLS.len());
    }

    #[test]
    fn a_closed_pipe_is_no_error() {
        struct Closed;
        impl Write for Closed {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }
        let mut out = Output::new(Closed);
        out.write_all(b"one").unwrap();
        out.write_all(b"two").unwrap();
        out.flush().unwrap();
    }

    #[test]
    fn positional_arguments_exist_in_the_schema() {
        for c in COMMANDS {
            let (props, _) = properties(mcp::find_tool(c.tool).unwrap());
            for p in c.positional.iter().chain(c.required) {
                assert!(props.contains_key(*p), "{}: {p}", c.tool);
            }
        }
    }

    #[test]
    fn an_option_value_is_json_only_when_it_is_structured() {
        let pairs: Vec<String> = [
            "pv=1.10",
            "ptest=true",
            r#"set={"A":"b"}"#,
            "u=http://x/?a=b",
        ]
        .map(String::from)
        .to_vec();
        let o = key_values(pairs.iter()).unwrap();
        assert_eq!(o["pv"], json!("1.10"));
        assert_eq!(o["ptest"], json!(true));
        assert_eq!(o["set"], json!({"A": "b"}));
        assert_eq!(o["u"], json!("http://x/?a=b"));
        for bad in [vec!["x"], vec!["a={"], vec!["a=1", "a=2"]] {
            let bad: Vec<String> = bad.into_iter().map(String::from).collect();
            assert!(key_values(bad.iter()).is_err(), "{bad:?}");
        }
    }
}
