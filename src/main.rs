//! `sous-chef` command line. Each subcommand calls one library entry point, so the owning
//! tasks change their library file, not this one:
//!
//! - `serve` -> `mcp::serve` (T2.5)
//! - `index` -> `mcp::index_command` (T2.5)
//! - `lint`  -> `lint::cli`, arguments in `lint::LintCliArgs` (T4.1)
//! - `hook`  -> `hook::handle` (T7.1)
//! - `audit` -> `audit::cli`, arguments in `audit::AuditCliArgs` (T8.6)
//! - `diff`  -> `diff::cli`, arguments in `diff::DiffCliArgs` (T8.4)
//! - `impact` -> `mcp::tools::impact::cli`
//!
//! The other MCP tools are commands too (`recipe`, `var`, `search`, ...), generated from the
//! tool registry by `query_cli`.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

use sous_chef::config::{CliOverrides, Config};

#[derive(Debug, Parser)]
#[command(
    name = "sous-chef",
    version,
    about = "Understand and change Yocto / BitBake layers, without running BitBake",
    long_about = "Understand and change Yocto / BitBake layers, without running BitBake.\n\n\
        Run it in a build repository or directory. The same answers are there for an AI \
        assistant over MCP (`sous-chef serve`).\n\n\
        Shell completion, with the names of your recipes, variables and machines:\n  \
        source <(COMPLETE=bash sous-chef)     (or zsh, fish, elvish, powershell)"
)]
struct Cli {
    /// Build directory (where conf/bblayers.conf lives).
    #[arg(
        long,
        global = true,
        value_name = "DIR",
        help_heading = "Global options"
    )]
    build_dir: Option<PathBuf>,

    /// Configuration file (default: ./sous-chef.toml if present).
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        help_heading = "Global options"
    )]
    config: Option<PathBuf>,

    /// Extra layer root; repeatable.
    #[arg(
        long = "layer",
        global = true,
        value_name = "DIR",
        help_heading = "Global options"
    )]
    layers: Vec<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Serve MCP over stdio.
    Serve,
    /// Refresh the index and print what changed.
    Index,
    /// Lint layers, recipes or files.
    Lint(sous_chef::lint::LintCliArgs),
    /// Claude Code hook: reads the event JSON on stdin, writes the response on stdout.
    Hook,
    /// Write one findings report for a whole build repository (every layer under ROOT).
    Audit(sous_chef::audit::AuditCliArgs),
    /// Statement-level diff of a layer's recipes between two revisions of its repository,
    /// and its effect on the bbappends of your writable layers. Read-only.
    Diff(sous_chef::diff::DiffCliArgs),
    /// Show which final values a change changes, against a git revision or for edits not made.
    Impact(sous_chef::mcp::tools::impact::ImpactCliArgs),
}

/// The configuration for `audit`: discovery starts at ROOT, and the global flags are
/// taken relative to the working directory, as for the other commands.
fn audit_config(cli: &Cli, args: &sous_chef::audit::AuditCliArgs) -> anyhow::Result<Config> {
    let cwd = std::env::current_dir().context("reading the working directory")?;
    let root = cwd.join(args.root.clone().unwrap_or_else(|| PathBuf::from(".")));
    let overrides = CliOverrides {
        build_dir: cli.build_dir.as_ref().map(|b| cwd.join(b)),
        config: cli.config.as_ref().map(|c| cwd.join(c)),
        layers: cli.layers.iter().map(|l| cwd.join(l)).collect(),
        work_dir: root,
    };
    Ok(Config::load(&overrides)?)
}

fn load_config(cli: &Cli) -> anyhow::Result<Config> {
    let overrides = CliOverrides {
        build_dir: cli.build_dir.clone(),
        config: cli.config.clone(),
        layers: cli.layers.clone(),
        work_dir: std::env::current_dir().context("reading the working directory")?,
    };
    Ok(Config::load(&overrides)?)
}

/// Runs one lookup command and turns its result into the exit status.
fn lookup(
    name: &str,
    cfg: anyhow::Result<Config>,
    f: impl FnOnce(&Config) -> sous_chef::Result<()>,
) -> ExitCode {
    match cfg.and_then(|cfg| Ok(f(&cfg)?)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            sous_chef::say!(
                "sous-chef {name}: {}",
                sous_chef::hints::error(name, &format!("{e:#}"))
            );
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match &cli.command {
        Command::Serve => {
            let rt = tokio::runtime::Runtime::new().context("starting the async runtime")?;
            match load_config(&cli) {
                Ok(cfg) => rt.block_on(sous_chef::mcp::serve(cfg))?,
                // Exiting would leave the MCP client with a dead server and no reason; serve
                // degraded instead, so every tool call and `status` report the error.
                Err(e) => {
                    let cfg = Config {
                        build_dir: cli.build_dir.clone(),
                        layers: cli.layers.clone(),
                        work_dir: std::env::current_dir()
                            .context("reading the working directory")?,
                        ..Config::default()
                    };
                    rt.block_on(sous_chef::mcp::serve_degraded(
                        cfg,
                        format!("loading the configuration: {e:#}"),
                    ))?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Index => {
            let cfg = load_config(&cli)?;
            let report = sous_chef::mcp::index_command(&cfg)?;
            sous_chef::query_cli::print(&report.to_string())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Lint(args) => {
            // Exit status: 0 clean, 1 a finding at or above --fail-on, 2 lint could not run.
            let result = load_config(&cli).and_then(|cfg| Ok(sous_chef::lint::cli(&cfg, args)?));
            match result {
                Ok(code) => Ok(ExitCode::from(u8::try_from(code).unwrap_or(2))),
                Err(e) => {
                    sous_chef::say!("sous-chef lint: {e:#}");
                    Ok(ExitCode::from(2))
                }
            }
        }
        Command::Audit(args) => {
            // Exit status: 0 the report was produced (findings never fail it; `lint
            // --fail-on` is for that), 2 it could not be produced.
            let result =
                audit_config(&cli, args).and_then(|cfg| Ok(sous_chef::audit::cli(&cfg, args)?));
            match result {
                Ok(_) => Ok(ExitCode::SUCCESS),
                Err(e) => {
                    sous_chef::say!("sous-chef audit: {e:#}");
                    Ok(ExitCode::from(2))
                }
            }
        }
        Command::Diff(args) => {
            // Exit status: 0 the diff was produced (whatever it finds), 2 it could not be.
            let result = load_config(&cli).and_then(|cfg| Ok(sous_chef::diff::cli(&cfg, args)?));
            match result {
                Ok(_) => Ok(ExitCode::SUCCESS),
                Err(e) => {
                    sous_chef::say!("sous-chef diff: {e:#}");
                    Ok(ExitCode::from(2))
                }
            }
        }
        Command::Impact(args) => Ok(lookup("impact", load_config(&cli), |cfg| {
            let text = sous_chef::mcp::tools::impact::cli(cfg, args)?;
            if args.format.is_none() {
                sous_chef::query_cli::print_text(&text)
            } else {
                sous_chef::query_cli::print(&text)
            }
        })),
        Command::Hook => {
            // Hooks fail open: any error means no output and exit status 0. The workspace
            // is found from the event's `cwd`; the global flags apply relative to it.
            // A watchdog exits 0 with no output if the call blocks.
            sous_chef::hook::arm_watchdog();
            let opts = sous_chef::hook::Options {
                build_dir: cli.build_dir.clone(),
                config: cli.config.clone(),
                layers: cli.layers.clone(),
                ..Default::default()
            };
            let mut input = String::new();
            if std::io::stdin().read_to_string(&mut input).is_err() {
                return Ok(ExitCode::SUCCESS);
            }
            if let Some(out) = sous_chef::hook::run(&input, &opts) {
                sous_chef::hook::begin_output();
                let mut stdout = std::io::stdout().lock();
                let _ = stdout.write_all(out.as_bytes());
                let _ = stdout.flush();
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The whole command line: the commands above and the generated ones.
fn command_line() -> clap::Command {
    Cli::command().subcommands(sous_chef::query_cli::commands())
}

/// The configuration flags of a generated command. Global flags are passed down to the
/// command's own matches, so they count before and after its name.
fn generated_config(m: &clap::ArgMatches) -> anyhow::Result<Config> {
    let overrides = CliOverrides {
        build_dir: m.get_one::<PathBuf>("build_dir").cloned(),
        config: m.get_one::<PathBuf>("config").cloned(),
        layers: m
            .get_many::<PathBuf>("layers")
            .map(|l| l.cloned().collect())
            .unwrap_or_default(),
        work_dir: std::env::current_dir().context("reading the working directory")?,
    };
    Ok(Config::load(&overrides)?)
}

fn main() -> ExitCode {
    // Answers the shell and exits when `COMPLETE` is set (shell completion).
    clap_complete::CompleteEnv::with_factory(command_line).complete();
    let matches = command_line().get_matches();
    if let Some((name, m)) = matches.subcommand()
        && sous_chef::query_cli::COMMANDS
            .iter()
            .any(|c| c.tool == name)
    {
        // Exit status: 0 answered, 2 it could not be (an unknown recipe, a bad argument).
        return lookup(name, generated_config(m), |cfg| {
            sous_chef::query_cli::run(cfg, name, m)
        });
    }
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            sous_chef::say!("sous-chef: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::command_line;

    const COMMANDS_MD: &str = include_str!("../docs/commands.md");

    /// The words of a shell line: blanks separate, single quotes keep, ` #` starts a comment.
    fn words(line: &str) -> Vec<String> {
        let mut out = vec![String::new()];
        let mut quoted = false;
        for c in line.chars() {
            match c {
                '\'' => quoted = !quoted,
                ' ' if !quoted => out.push(String::new()),
                '#' if !quoted && out.last().is_some_and(String::is_empty) => break,
                c => out.last_mut().unwrap().push(c),
            }
        }
        out.retain(|w| !w.is_empty());
        out
    }

    #[test]
    fn every_command_is_described_and_no_other() {
        let mut documented: Vec<&str> = COMMANDS_MD
            .lines()
            .filter_map(|l| l.strip_prefix("### `")?.strip_suffix('`'))
            .collect();
        documented.sort_unstable();
        let cmd = command_line();
        let mut commands: Vec<&str> = cmd
            .get_subcommands()
            .filter(|c| !c.is_hide_set())
            .map(|c| c.get_name())
            .collect();
        commands.sort_unstable();
        assert_eq!(documented, commands);
    }

    #[test]
    fn the_examples_are_accepted() {
        let mut n = 0;
        for line in COMMANDS_MD.lines() {
            let Some(line) = line
                .strip_prefix("$ ")
                .filter(|l| l.starts_with("sous-chef "))
            else {
                continue;
            };
            n += 1;
            if let Err(e) = command_line().try_get_matches_from(words(line)) {
                panic!("{line}\n{e}");
            }
        }
        assert!(n > 40, "{n} examples");
    }
}
