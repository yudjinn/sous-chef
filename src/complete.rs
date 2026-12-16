//! Shell completion of names the workspace knows: recipes, variables, machines, distros,
//! classes, layers.
//!
//! The shell runs `sous-chef` itself on every completion (`clap_complete`'s dynamic
//! completion, set up by `source <(COMPLETE=bash sous-chef)`), so the candidates are the
//! workspace's. They come from the index as the last command left it: nothing is parsed
//! or refreshed, a key press must not wait for that. Anything that fails gives no
//! candidates and no message, which would land in the middle of the user's prompt.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::Duration;

use clap_complete::engine::{ArgValueCompleter, CompletionCandidate};

use crate::config::{CliOverrides, Config};
use crate::error::Result;
use crate::index::{Index, query};
use crate::mcp;
use crate::types::FileKind;
use crate::workspace::Workspace;

/// More candidates than this help nobody.
const MAX: usize = 2000;

/// Where the candidates of an argument come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Recipe,
    Variable,
    Machine,
    Distro,
    Class,
    Layer,
}

/// The source of a tool's argument, if its values are names of the workspace.
pub fn source(tool: &str, arg: &str) -> Option<Source> {
    Some(match (tool, arg) {
        ("recipe" | "scaffold", "name") | (_, "recipe" | "image") => Source::Recipe,
        ("class", "name") => Source::Class,
        ("var" | "compare", "name") | ("search", "query") => Source::Variable,
        (_, "machine" | "machines") => Source::Machine,
        (_, "distro" | "distros") => Source::Distro,
        (_, "layer") => Source::Layer,
        _ => return None,
    })
}

pub fn completer(source: Source) -> ArgValueCompleter {
    ArgValueCompleter::new(move |current: &OsStr| {
        let current = current.to_string_lossy();
        // The last of a comma-separated list is being typed.
        let (before, word) = match current.rfind(',') {
            Some(i) => current.split_at(i + 1),
            None => ("", current.as_ref()),
        };
        let names = workspace_names(source, word).unwrap_or_default();
        names
            .into_iter()
            .map(|n| CompletionCandidate::new(format!("{before}{n}")))
            .collect()
    })
}

fn workspace_names(source: Source, prefix: &str) -> Result<Vec<String>> {
    let cfg = Config::load(&overrides(std::env::args_os().collect()))?;
    let ws = Workspace::discover(&cfg)?;
    let index = Index::open_read_only(&mcp::index_path(&ws), Duration::from_millis(200))?;
    names(&index, &ws, source, prefix)
}

/// The global options already on the command line being completed, so the names are those
/// of the workspace the command will use.
fn overrides(args: Vec<OsString>) -> CliOverrides {
    let mut out = CliOverrides {
        work_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        ..CliOverrides::default()
    };
    let mut args = args.into_iter();
    while let Some(a) = args.next() {
        let a = a.to_string_lossy().into_owned();
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) => (f.to_string(), Some(PathBuf::from(v))),
            None => (a, None),
        };
        if !matches!(flag.as_str(), "--build-dir" | "--config" | "--layer") {
            continue;
        }
        let Some(value) = inline.or_else(|| args.next().map(PathBuf::from)) else {
            break;
        };
        match flag.as_str() {
            "--build-dir" => out.build_dir = Some(value),
            "--config" => out.config = Some(value),
            _ => out.layers.push(value),
        }
    }
    out
}

/// The names of `source` that start with `prefix`, sorted.
pub fn names(index: &Index, ws: &Workspace, source: Source, prefix: &str) -> Result<Vec<String>> {
    let conf_stems = |dir: &str| -> Result<BTreeSet<String>> {
        Ok(query::files_by_kind(index, &[FileKind::Conf])?
            .into_iter()
            .filter(|f| f.path.parent().is_some_and(|p| p.ends_with(dir)))
            .filter_map(|f| Some(f.path.file_stem()?.to_str()?.to_string()))
            .collect())
    };
    let all: BTreeSet<String> = match source {
        Source::Recipe => query::recipe_names_like(index, prefix, usize::MAX >> 1)?
            .into_iter()
            .collect(),
        Source::Class => query::class_names_like(index, prefix, usize::MAX)?
            .into_iter()
            .collect(),
        Source::Variable => query::variable_names(index, prefix, MAX)?
            .into_iter()
            .collect(),
        Source::Machine => conf_stems("conf/machine")?,
        Source::Distro => conf_stems("conf/distro")?,
        Source::Layer => ws.layers.iter().map(|l| l.name.clone()).collect(),
    };
    Ok(all
        .into_iter()
        .filter(|n| n.starts_with(prefix))
        .take(MAX)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_options_are_read_from_the_line() {
        let o = overrides(
            [
                "sous-chef",
                "--build-dir=/b",
                "var",
                "--layer",
                "/l",
                "--config",
            ]
            .map(OsString::from)
            .to_vec(),
        );
        assert_eq!(o.build_dir, Some(PathBuf::from("/b")));
        assert_eq!(o.layers, [PathBuf::from("/l")]);
        assert_eq!(o.config, None);
    }
}
