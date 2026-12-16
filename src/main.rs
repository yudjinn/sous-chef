//! `sous-chef` command line. Each subcommand calls one library entry point, so the owning
//! tasks change their library file, not this one:
//!
//! - `serve` -> `mcp::serve` (T2.5)
//! - `index` -> `mcp::index_command` (T2.5)
//! - `lint`  -> `lint::cli`, arguments in `lint::LintCliArgs` (T4.1)
//! - `hook`  -> `hook::handle` (T7.1)
//! - `audit` -> `audit::cli`, arguments in `audit::AuditCliArgs` (T8.6)
//! - `diff`  -> `diff::cli`, arguments in `diff::DiffCliArgs` (T8.4)
//! - `recipe`, `var`, `deps`, `compare`, `image`, `impact` -> the functions of `query_cli`

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use clap::{Parser, Subcommand};

use sous_chef::config::{CliOverrides, Config};

#[derive(Debug, Parser)]
#[command(
    name = "sous-chef",
    version,
    about = "MCP server for Yocto / BitBake layers"
)]
struct Cli {
    /// Build directory (where conf/bblayers.conf lives).
    #[arg(long, global = true, value_name = "DIR")]
    build_dir: Option<PathBuf>,

    /// Configuration file (default: ./sous-chef.toml if present).
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Extra layer root; repeatable.
    #[arg(long = "layer", global = true, value_name = "DIR")]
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
    /// Show a recipe: files, versions, bbappends, classes, sources, tasks, packages.
    Recipe(sous_chef::query_cli::RecipeCliArgs),
    /// Show the final value of a variable and every statement it comes from.
    Var(sous_chef::query_cli::VarCliArgs),
    /// Show a recipe's dependencies, what depends on it, or who provides a name.
    Deps(sous_chef::query_cli::DepsCliArgs),
    /// Compare a recipe, or one variable of it, across machines, distros or multiconfigs.
    Compare(sous_chef::query_cli::CompareCliArgs),
    /// Show what a built image holds, why a package is in it, or what changed between builds.
    Image(sous_chef::query_cli::ImageCliArgs),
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
            eprintln!("sous-chef {name}: {e:#}");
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
            println!("{report}");
            Ok(ExitCode::SUCCESS)
        }
        Command::Lint(args) => {
            // Exit status: 0 clean, 1 a finding at or above --fail-on, 2 lint could not run.
            let result = load_config(&cli).and_then(|cfg| Ok(sous_chef::lint::cli(&cfg, args)?));
            match result {
                Ok(code) => Ok(ExitCode::from(u8::try_from(code).unwrap_or(2))),
                Err(e) => {
                    eprintln!("sous-chef lint: {e:#}");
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
                    eprintln!("sous-chef audit: {e:#}");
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
                    eprintln!("sous-chef diff: {e:#}");
                    Ok(ExitCode::from(2))
                }
            }
        }
        // Exit status: 0 answered, 2 it could not be (an unknown recipe, a bad argument).
        Command::Recipe(args) => Ok(lookup("recipe", load_config(&cli), |cfg| {
            sous_chef::query_cli::recipe(cfg, args)
        })),
        Command::Var(args) => Ok(lookup("var", load_config(&cli), |cfg| {
            sous_chef::query_cli::var(cfg, args)
        })),
        Command::Deps(args) => Ok(lookup("deps", load_config(&cli), |cfg| {
            sous_chef::query_cli::deps(cfg, args)
        })),
        Command::Compare(args) => Ok(lookup("compare", load_config(&cli), |cfg| {
            sous_chef::query_cli::compare(cfg, args)
        })),
        Command::Image(args) => Ok(lookup("image", load_config(&cli), |cfg| {
            sous_chef::query_cli::image(cfg, args)
        })),
        Command::Impact(args) => Ok(lookup("impact", load_config(&cli), |cfg| {
            let text = sous_chef::mcp::tools::impact::cli(cfg, args)?;
            sous_chef::query_cli::print(&text)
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

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("sous-chef: {e:#}");
            ExitCode::FAILURE
        }
    }
}
