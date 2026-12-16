//! The lookup subcommands: `sous-chef recipe | var | deps | compare | image`.
//!
//! Each builds the arguments of the MCP tool of the same name and calls it through the
//! registry ([`mcp::find_tool`]), so the answer and the accepted values are the tool's and
//! cannot drift from it. Two things differ from a tool call, because the reader is a person
//! or a script and not a model paying for context: there is no output budget unless
//! `--budget` gives one, and long values are printed whole instead of going to a handle.

use std::io::Write;

use clap::Args;
use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::mcp::{self, Ctx};
use crate::render::{self, Format};

/// Output arguments every lookup command takes.
#[derive(Debug, Clone, Args)]
pub struct OutputArgs {
    #[arg(long, value_enum, default_value_t = Format::Text)]
    pub format: Format,
    /// Cut the output to about this many tokens, as the MCP tool does (default: everything).
    #[arg(long, value_name = "TOKENS")]
    pub budget: Option<usize>,
}

#[derive(Debug, Clone, Args)]
pub struct RecipeCliArgs {
    /// A recipe name, name_version, or a pointer to a .bb or .bbappend.
    pub name: String,
    /// The version to show (default: the one BitBake picks).
    #[arg(long = "recipe-version", value_name = "PV")]
    pub version: Option<String>,
    /// summary, tree, outline, sources, tasks, packages or cve.
    #[arg(long, default_value = "summary")]
    pub show: String,
    /// Evaluate in this multiconfig.
    #[arg(long)]
    pub mc: Option<String>,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Clone, Args)]
pub struct VarCliArgs {
    /// The variable: SRC_URI, 'FILES:${PN}', VAR[flag], or a function such as do_install.
    pub name: String,
    /// The recipe (default: the global configuration).
    pub recipe: Option<String>,
    #[arg(long)]
    pub machine: Option<String>,
    #[arg(long)]
    pub distro: Option<String>,
    /// Evaluate in this multiconfig.
    #[arg(long)]
    pub mc: Option<String>,
    /// Also show VAR[flag] operations.
    #[arg(long)]
    pub flags: bool,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Clone, Args)]
pub struct DepsCliArgs {
    /// A recipe, or with --kind providers a provided name such as virtual/kernel.
    pub recipe: String,
    /// build, runtime, packageconfig, reverse, providers or mcdepends.
    #[arg(long, default_value = "build")]
    pub kind: String,
    #[arg(long)]
    pub depth: Option<u32>,
    /// Evaluate in this multiconfig.
    #[arg(long)]
    pub mc: Option<String>,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Clone, Args)]
pub struct CompareCliArgs {
    /// The recipe ('-' for the global configuration).
    pub recipe: String,
    /// The variable (default: every variable that is set differently).
    pub name: Option<String>,
    /// Machines, comma-separated; a single one is compared with the configured default.
    #[arg(long, value_delimiter = ',')]
    pub machines: Vec<String>,
    /// Distros, comma-separated, combined with each machine.
    #[arg(long, value_delimiter = ',')]
    pub distros: Vec<String>,
    /// Multiconfigs, comma-separated, compared with the default configuration.
    #[arg(long, value_delimiter = ',')]
    pub mcs: Vec<String>,
    #[command(flatten)]
    pub output: OutputArgs,
}

#[derive(Debug, Clone, Args)]
pub struct ImageCliArgs {
    /// The image recipe, e.g. core-image-minimal.
    pub image: String,
    /// Show why this package is installed (default: the image's packages by size).
    pub package: Option<String>,
    /// Show what changed between two builds instead (needs buildhistory).
    #[arg(long, conflicts_with = "package")]
    pub changes: bool,
    /// With --changes: the older buildhistory revision (default: the build before).
    #[arg(long, value_name = "REV", requires = "changes")]
    pub from: Option<String>,
    /// With --changes: the newer buildhistory revision (default: the last build).
    #[arg(long, value_name = "REV", requires = "changes")]
    pub to: Option<String>,
    #[command(flatten)]
    pub output: OutputArgs,
}

pub fn recipe(cfg: &Config, a: &RecipeCliArgs) -> Result<()> {
    let args = json!({ "name": a.name, "version": a.version, "show": a.show, "mc": a.mc });
    call(cfg, "recipe", args, &a.output)
}

pub fn var(cfg: &Config, a: &VarCliArgs) -> Result<()> {
    let args = json!({
        "name": a.name, "recipe": a.recipe, "machine": a.machine, "distro": a.distro,
        "mc": a.mc, "flags": a.flags,
    });
    call(cfg, "var", args, &a.output)
}

pub fn deps(cfg: &Config, a: &DepsCliArgs) -> Result<()> {
    let args = json!({ "recipe": a.recipe, "kind": a.kind, "depth": a.depth, "mc": a.mc });
    call(cfg, "deps", args, &a.output)
}

pub fn compare(cfg: &Config, a: &CompareCliArgs) -> Result<()> {
    let recipe = (a.recipe != "-").then_some(&a.recipe);
    let args = json!({
        "recipe": recipe, "name": a.name, "machines": a.machines, "distros": a.distros,
        "mcs": a.mcs,
    });
    call(cfg, "compare", args, &a.output)
}

pub fn image(cfg: &Config, a: &ImageCliArgs) -> Result<()> {
    let show = a.changes.then_some("changes");
    let args = json!({
        "image": a.image, "package": a.package, "show": show, "from": a.from, "to": a.to,
    });
    call(cfg, "image", args, &a.output)
}

/// Calls the tool `name` with `args` and prints its answer on stdout.
fn call(cfg: &Config, name: &str, args: Value, output: &OutputArgs) -> Result<()> {
    let tool = mcp::find_tool(name).ok_or_else(|| Error::NotFound {
        what: format!("tool {name}"),
    })?;
    let mut object: Map<String, Value> = match args {
        Value::Object(o) => o.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Map::new(),
    };
    object.insert(
        "budget_tokens".into(),
        json!(output.budget.unwrap_or(render::WHOLE)),
    );
    object.insert(
        "format".into(),
        match output.format {
            Format::Text => "text".into(),
            Format::Json => "json".into(),
        },
    );
    let ctx = Ctx::open(cfg.clone())?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let text = rt.block_on(async {
        // Refreshed here, so the answer carries no "reindexed N files" line.
        ctx.index.lock().await.refresh(&ctx.workspace)?;
        (tool.call)(&ctx, object).await
    })?;
    print(&text)
}

/// Writes an answer to stdout, ending in a newline.
pub fn print(text: &str) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    let written = stdout
        .write_all(text.as_bytes())
        .and_then(|()| {
            if text.ends_with('\n') {
                Ok(())
            } else {
                stdout.write_all(b"\n")
            }
        })
        .and_then(|()| stdout.flush());
    match written {
        // `sous-chef var ... | head` closes the pipe: not an error.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        r => Ok(r?),
    }
}
