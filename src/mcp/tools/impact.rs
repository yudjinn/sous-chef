//! Tool `impact`: which final values a change changes. See docs/mcp-tools.md.
//!
//! Two kinds of change: `edits`, files as they would be (before: the workspace; after: a
//! copy with the edits), and `base`, a git revision (before: a copy with the files of that
//! revision; after: the workspace, or a copy at `to`). The copies are
//! [`crate::shadow::Shadow`]s: both sides are ordinary static evaluations.
//!
//! **Which recipes.** Those whose files the change reaches in either index: the changed
//! recipe or bbappend, every recipe that includes or inherits a changed file, those a changed
//! configuration statement names (`:pn-<recipe>`, `PREFERRED_VERSION_<recipe>`), and those
//! asked for. Each is evaluated by name, so the file BitBake would choose counts. When a file
//! of the configuration changed, the configuration itself is compared too; recipes it only
//! reaches through a global variable are not searched for, and a note says so.
//!
//! **Which rows.** A variable whose final value differs and whose own statements do too.
//! Statements are compared without their line numbers, so moving one is no change. A variable
//! that differs only through what it references is counted.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use schemars::JsonSchema;
use serde::Deserialize;

use super::{compare, deps};
use crate::diff::validate_revision;
use crate::error::{Error, Result};
use crate::eval::supply::{self, Found, Need, Supply};
use crate::eval::variant::ClassExtend;
use crate::eval::{self, DataStore, OpStatus, Target};
use crate::gitcmd;
use crate::index::{Index, query};
use crate::mcp::{Ctx, progress};
use crate::parse::words as pwords;
use crate::render::{self, Format, Table};
use crate::shadow::{Content, Edits, Shadow};
use crate::types::{FileKind, LineSpan, Loc};
use crate::workspace::{Layer, Workspace};

/// Recipes evaluated unless the CLI asks for more.
const MAX_RECIPES: usize = 100;

/// Machines in one call.
const MAX_MACHINES: usize = 8;

/// Names listed in a note.
const MAX_LISTED: usize = 12;

const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Marks a change of a value that is not certain.
const UNCERTAIN: &str = " (uncertain)";

/// The label of the configuration's own rows.
const CONFIGURATION: &str = "(configuration)";

/// One file as it would be: give `content`, or `append`, or `old` and `new`, or `delete`.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct Edit {
    /// `layer:path` (`build:conf/local.conf`); may be a new file.
    pub file: String,
    /// The whole new text.
    pub content: Option<String>,
    /// Text added at the end.
    pub append: Option<String>,
    /// Text to replace (must occur once).
    pub old: Option<String>,
    pub new: Option<String>,
    #[serde(default)]
    pub delete: bool,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct Args {
    /// Edits to try; nothing is written.
    #[serde(default)]
    pub edits: Vec<Edit>,
    /// Or: compare with this git revision (from its merge base).
    pub base: Option<String>,
    /// With `base`: the newer revision (default: the working tree).
    pub to: Option<String>,
    /// With `base`: the layer (default: the writable ones).
    pub layer: Option<String>,
    /// More recipes to compare.
    #[serde(default)]
    pub recipes: Vec<String>,
    /// Default: the configured machine.
    #[serde(default)]
    pub machines: Vec<String>,
    /// Output budget in tokens (default 600).
    pub budget_tokens: Option<usize>,
    /// `text` (default) or `json`.
    pub format: Option<Format>,
}

pub async fn run(ctx: &Ctx, args: Args) -> Result<String> {
    let mut index = ctx.index.lock().await;
    let report = index.refresh(&ctx.workspace)?;
    let found = progress::blocking(|| compute(ctx, &index, &args, MAX_RECIPES))?;
    drop(index);
    let mut t = found.table();
    if let Some(line) = render::freshness_line(&report) {
        t.note(&line);
    }
    let budget = args
        .budget_tokens
        .unwrap_or(ctx.config.output.budget_tokens);
    Ok(t.render_as(args.format.unwrap_or_default(), budget))
}

// ---- the answer ----

/// One changed value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Row {
    recipe: String,
    variable: String,
    change: String,
    loc: String,
    /// The machines it holds for; empty: all that were compared.
    machines: Vec<String>,
}

/// What [`compute`] found.
#[derive(Debug, Default)]
pub struct Impact {
    title: String,
    several_machines: bool,
    rows: Vec<Row>,
    notes: Vec<String>,
}

impl Impact {
    fn cells(&self) -> (Vec<&'static str>, Vec<Vec<String>>) {
        let mut header = vec!["recipe", "variable", "change", "loc"];
        if self.several_machines {
            header.push("machines");
        }
        let rows = self
            .rows
            .iter()
            .map(|r| {
                let mut c = vec![
                    r.recipe.clone(),
                    r.variable.clone(),
                    r.change.clone(),
                    r.loc.clone(),
                ];
                if self.several_machines {
                    c.push(if r.machines.is_empty() {
                        "all".into()
                    } else {
                        r.machines.join(" ")
                    });
                }
                c
            })
            .collect();
        (header, rows)
    }

    pub fn table(&self) -> Table {
        let (header, rows) = self.cells();
        let mut t = Table::new(&header);
        for r in &rows {
            t.row(&r.iter().map(String::as_str).collect::<Vec<_>>());
        }
        t.note(&self.title);
        for n in &self.notes {
            t.note(n);
        }
        t
    }

    /// For a pull request comment.
    pub fn markdown(&self) -> String {
        // A value of the metadata must not become markup: code spans, fenced by more
        // backticks than it holds.
        let code = |s: &str| {
            let s = s.replace(['\n', '\r'], " ").replace('|', "\\|");
            let longest = s
                .split(|c| c != '`')
                .map(str::len)
                .max()
                .unwrap_or_default();
            let fence = "`".repeat(longest + 1);
            let pad = if s.starts_with('`') || s.ends_with('`') {
                " "
            } else {
                ""
            };
            format!("{fence}{pad}{s}{pad}{fence}")
        };
        let (header, rows) = self.cells();
        let mut out = format!("### Evaluated changes\n\n{}\n", code(&self.title));
        if !rows.is_empty() {
            out.push_str(&format!("\n| {} |\n", header.join(" | ")));
            out.push_str(&format!("|{}\n", "---|".repeat(header.len())));
            for r in &rows {
                let cells: Vec<String> = r.iter().map(|c| code(c)).collect();
                out.push_str(&format!("| {} |\n", cells.join(" | ")));
            }
        }
        if !self.notes.is_empty() {
            out.push('\n');
            for n in &self.notes {
                out.push_str(&format!("- {}\n", code(n.trim_start_matches("note: "))));
            }
        }
        out
    }
}

// ---- the two sides ----

/// The workspace as it is, or a changed copy.
enum Side<'a> {
    Live(&'a Workspace, &'a Index),
    Copy(Box<Shadow>),
}

impl Side<'_> {
    fn ws(&self) -> &Workspace {
        match self {
            Side::Live(ws, _) => ws,
            Side::Copy(s) => &s.ws,
        }
    }

    fn index(&self) -> &Index {
        match self {
            Side::Live(_, i) => i,
            Side::Copy(s) => &s.index,
        }
    }

    fn real(&self, text: &str) -> String {
        match self {
            Side::Live(..) => text.to_string(),
            Side::Copy(s) => s.real(text),
        }
    }

    /// The evaluation of `target`; `None` when this side has no such recipe.
    fn evaluate(&self, target: &Target) -> Result<Option<DataStore>> {
        match eval::evaluate(self.index(), self.ws(), target) {
            Ok(ds) => Ok(Some(ds)),
            Err(Error::NotFound { .. }) if target.recipe.is_some() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// The comparison `args` asks for. `max` recipes are evaluated.
pub fn compute(ctx: &Ctx, index: &Index, args: &Args, max: usize) -> Result<Impact> {
    let ws = &ctx.workspace;
    let machines = machines(ws, index, &args.machines)?;
    let mut out = Impact {
        several_machines: machines.len() > 1,
        ..Impact::default()
    };
    let base = args
        .base
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty());
    let live = || Side::Live(ws, index);
    let copy = |edits: &Edits| -> Result<Side<'_>> {
        Ok(if edits.is_empty() {
            live()
        } else {
            Side::Copy(Box::new(Shadow::new(&ctx.config, ws, edits)?))
        })
    };
    let (before, after, changed, what) = match (base, args.edits.is_empty()) {
        (Some(_), false) | (None, true) => {
            return Err(Error::Invalid {
                msg: "give either edits (files as they would be) or base (a git revision to compare with)"
                    .into(),
            });
        }
        (None, false) => {
            let edits = planned(ws, &args.edits)?;
            let changed: BTreeSet<PathBuf> = edits.keys().cloned().collect();
            (
                live(),
                copy(&edits)?,
                changed,
                "with the edits (nothing is written)".to_string(),
            )
        }
        (Some(base), true) => {
            let r = revisions(ws, args, base, &mut out.notes)?;
            let changed: BTreeSet<PathBuf> = r
                .base
                .keys()
                .chain(r.to.keys())
                .filter(|p| r.base.get(*p) != r.to.get(*p))
                .cloned()
                .collect();
            (copy(&r.base)?, copy(&r.to)?, changed, r.what)
        }
    };

    // ---- what changed ----
    let mut metadata: BTreeSet<(String, PathBuf)> = BTreeSet::new();
    let mut other = 0usize;
    for abs in &changed {
        match ws.loc_for(abs, LineSpan::line(1)) {
            Some(l) if FileKind::from_path(abs).is_some() => {
                metadata.insert((l.layer, l.path));
            }
            _ => other += 1,
        }
    }
    let mut recipes = reached(&before, &metadata)?;
    recipes.extend(reached(&after, &metadata)?);
    for r in args.recipes.iter().map(|r| r.trim()) {
        if r.is_empty() {
            continue;
        }
        if query::find_recipes(before.index(), r)?.is_empty()
            && query::find_recipes(after.index(), r)?.is_empty()
        {
            return Err(recipe_unknown(r));
        }
        recipes.insert(r.to_string());
    }

    let mut merged: BTreeMap<(String, String, String, String), Vec<String>> = BTreeMap::new();
    let mut counts = Counts::default();
    let mut global = false;
    // ---- the configuration ----
    let mut config_rows: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for m in &machines {
        let target = Target {
            machine: m.clone(),
            ..Target::default()
        };
        let (Some(a), Some(b)) = (before.evaluate(&target)?, after.evaluate(&target)?) else {
            continue;
        };
        let reads = |ds: &DataStore| {
            ds.files()
                .iter()
                .any(|f| metadata.contains(&(f.loc.layer.clone(), f.loc.path.clone())))
        };
        if !reads(&a) && !reads(&b) {
            continue;
        }
        global = true;
        let d = differences(&before, &after, &a, &b);
        for name in changed_names(&before, &after, &a, &b)
            .iter()
            .filter_map(|n| named_recipe(n))
        {
            if !query::find_recipes(after.index(), &name)?.is_empty() {
                recipes.insert(name);
            }
        }
        let seen = config_rows.entry(label(m)).or_default();
        for (variable, change, loc) in d.rows {
            seen.insert((variable.clone(), certain(&change).to_string()));
            merged
                .entry((CONFIGURATION.into(), variable, change, loc))
                .or_default()
                .push(label(m));
        }
    }

    let mut asked: BTreeMap<String, Asked> = BTreeMap::new();
    // ---- the recipes ----
    let total = recipes.len();
    let mut changed_recipes: BTreeSet<&String> = BTreeSet::new();
    let steps = (total.min(max) * machines.len()) as u64;
    let mut step = 0u64;
    for pn in recipes.iter().take(max) {
        for m in &machines {
            step += 1;
            progress::of(step, steps, &format!("impact: {pn}"));
            // The recipe, then its BBCLASSEXTEND variants. What a variant shares with the
            // recipe is listed once, for the recipe.
            let mut names: Vec<String> = vec![pn.clone()];
            let mut base_rows: BTreeSet<(String, String, String)> = BTreeSet::new();
            let mut i = 0;
            while let Some(name) = names.get(i).cloned() {
                let variant = i > 0;
                i += 1;
                let target = Target {
                    recipe: Some(name.clone()),
                    machine: m.clone(),
                    ..Target::default()
                };
                let file = |ds: &DataStore| {
                    ds.replay()
                        .recipe
                        .as_ref()
                        .map(|l| format!("{}:{}", l.layer, l.path.display()))
                        .unwrap_or_default()
                };
                let mut rows: Vec<(String, String, String)> = Vec::new();
                let (a, b) = (before.evaluate(&target)?, after.evaluate(&target)?);
                asked
                    .entry(label(m))
                    .or_default()
                    .add(&name, a.as_ref(), b.as_ref());
                if let (Some(da), Some(db)) = (&a, &b) {
                    let change = match (supply::skip_reason(da), supply::skip_reason(db)) {
                        (None, Some(why)) => Some(format!("BitBake now skips it: {why}")),
                        (Some(why), None) => Some(format!("no longer skipped ({why})")),
                        _ => None,
                    };
                    if let Some(change) = change {
                        rows.push(("(recipe)".into(), change, file(db)));
                    }
                }
                match (&a, &b) {
                    (None, None) => {
                        if variant {
                            counts.not_evaluated.insert(name);
                        }
                        continue;
                    }
                    (None, Some(b)) => rows.push(("(recipe)".into(), "added".into(), file(b))),
                    (Some(a), None) => rows.push(("(recipe)".into(), "removed".into(), file(a))),
                    (Some(a), Some(b)) => {
                        let (fa, fb) = (file(a), file(b));
                        if fa != fb {
                            rows.push(("(recipe file)".into(), format!("{fa} -> {fb}"), fb));
                        }
                        let mut d = differences(&before, &after, a, b);
                        // What the configuration did is listed once, above.
                        if let Some(seen) = config_rows.get(&label(m)) {
                            d.rows.retain(|(v, c, _)| {
                                !seen.contains(&(v.clone(), certain(c).to_string()))
                            });
                        }
                        rows.extend(d.rows);
                        if d.derived > 0 {
                            counts.only_derived.insert(pn.clone());
                        }
                        let n = counts.derived.entry(pn.clone()).or_default();
                        *n = d.derived.max(*n);
                        counts.elsewhere.extend(d.elsewhere);
                    }
                }
                if variant {
                    counts.variants.insert(name.clone());
                    rows.retain(|(v, c, l)| {
                        !base_rows.contains(&(v.clone(), certain(c).to_string(), l.clone()))
                    });
                } else {
                    base_rows.extend(
                        rows.iter()
                            .map(|(v, c, l)| (v.clone(), certain(c).to_string(), l.clone())),
                    );
                    let (known, unknown) = variants(a.as_ref(), b.as_ref());
                    names.extend(known);
                    counts.not_evaluated.extend(unknown);
                }
                if !rows.is_empty() {
                    changed_recipes.insert(pn);
                }
                for (variable, change, loc) in rows {
                    merged
                        .entry((name.clone(), variable, change, loc))
                        .or_default()
                        .push(label(m));
                }
            }
        }
    }
    counts
        .only_derived
        .retain(|pn| !changed_recipes.contains(pn));
    out.rows = merged
        .into_iter()
        .map(|((recipe, variable, change, loc), on)| Row {
            recipe,
            variable,
            change,
            loc,
            machines: if on.len() == machines.len() {
                Vec::new()
            } else {
                on
            },
        })
        .collect();

    // ---- what is needed and not there ----
    let mut found: Vec<(String, Vec<String>)> = Vec::new();
    for m in &machines {
        for line in asked
            .remove(&label(m))
            .unwrap_or_default()
            .check(&after, m.as_deref())?
        {
            match found.iter_mut().find(|(l, _)| *l == line) {
                Some((_, on)) => on.push(label(m)),
                None => found.push((line, vec![label(m)])),
            }
        }
    }
    // Warnings before notes.
    found.sort_by_key(|(line, _)| !line.starts_with("warning"));
    for (line, on) in found {
        out.notes.push(if on.len() == machines.len() {
            line
        } else {
            format!("{line} ({})", on.join(", "))
        });
    }

    // ---- the notes ----
    let evaluated = total.min(max);
    out.title = format!(
        "{what}: {} changed, {evaluated} recipe{} evaluated, {} with a value set differently",
        plural(metadata.len(), "metadata file"),
        if evaluated == 1 { "" } else { "s" },
        changed_recipes.len()
    );
    if total > max {
        out.notes.push(format!(
            "note: {} more recipes are reached and were not evaluated (limit {max}): {}{}",
            total - max,
            recipes
                .iter()
                .skip(max)
                .take(MAX_LISTED)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
            if total - max > MAX_LISTED {
                ", ..."
            } else {
                ""
            }
        ));
    }
    if global {
        out.notes.push("note: a file of the configuration changed, which every recipe reads: only the recipes it names are evaluated; give others in recipes".into());
    }
    if !counts.variants.is_empty() {
        out.notes.push(format!(
            "note: {} evaluated too (BBCLASSEXTEND); a change that is the same as the recipe's is listed once, for the recipe: {}",
            plural(counts.variants.len(), "variant"),
            listed(&counts.variants)
        ));
    }
    if !counts.not_evaluated.is_empty() {
        out.notes.push(format!(
            "note: {} of BBCLASSEXTEND not evaluated: {}",
            plural(counts.not_evaluated.len(), "variant"),
            listed(&counts.not_evaluated)
        ));
    }
    if other > 0 {
        out.notes.push(format!(
            "note: {} changed that {} not metadata (patches, sources, scripts): no value shows that",
            plural(other, "file"),
            if other == 1 { "is" } else { "are" }
        ));
    }
    let derived: usize = counts.derived.values().sum();
    if derived > 0 {
        let only: Vec<&str> = counts
            .only_derived
            .iter()
            .take(MAX_LISTED)
            .map(String::as_str)
            .collect();
        out.notes.push(format!(
            "note: {} more values differ only through the variables they reference{}",
            derived,
            if only.is_empty() {
                String::new()
            } else {
                format!(
                    "; nothing else differs in {}{}",
                    only.join(", "),
                    if counts.only_derived.len() > MAX_LISTED {
                        ", ..."
                    } else {
                        ""
                    }
                )
            }
        ));
    }
    // Those with no effect in any evaluation that has them.
    let elsewhere: Vec<&String> = counts
        .elsewhere
        .iter()
        .filter(|n| {
            let base = n.split(':').next().unwrap_or(n);
            !out.rows.iter().any(|r| r.variable == base)
        })
        .collect();
    if !elsewhere.is_empty() {
        out.notes.push(format!(
            "note: changed with no effect on what was evaluated (another machine, class or recipe): {}{}",
            elsewhere
                .iter()
                .take(MAX_LISTED)
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            if elsewhere.len() > MAX_LISTED {
                ", ..."
            } else {
                ""
            }
        ));
    }
    if out.rows.iter().any(|r| r.change.ends_with(UNCERTAIN)) {
        out.notes.push("note: (uncertain): the value depends on python that was not evaluated or an unresolved name, so BitBake's may differ otherwise".into());
    }
    Ok(out)
}

/// What the change makes the evaluated recipes need, and what they no longer provide, on one
/// machine.
#[derive(Default)]
struct Asked {
    needs: Vec<(String, Need, String)>,
    /// Those of the recipes that are `BBCLASSEXTEND` variants.
    variants: BTreeSet<String>,
    lost: BTreeMap<(bool, String), String>,
    patterns: Vec<(String, String)>,
}

impl Asked {
    fn add(&mut self, recipe: &str, a: Option<&DataStore>, b: Option<&DataStore>) {
        if let Some(a) = a {
            let (names, patterns) = supply::gives(a).lost(b.map(supply::gives).as_ref());
            for n in names {
                self.lost.entry(n).or_insert_with(|| recipe.to_string());
            }
            self.patterns
                .extend(patterns.into_iter().map(|p| (p, recipe.to_string())));
        }
        let Some(b) = b.filter(|b| supply::skip_reason(b).is_none()) else {
            return;
        };
        if b.replay().variant.is_some() {
            self.variants.insert(recipe.to_string());
        }
        let old = a
            .filter(|a| supply::skip_reason(a).is_none())
            .map(supply::needs)
            .unwrap_or_default();
        for n in supply::needs(b) {
            if old
                .iter()
                .any(|o| o.name == n.name && o.runtime == n.runtime)
            {
                continue;
            }
            let loc = match &n.option {
                Some(o) => deps::flag_source(b, "PACKAGECONFIG", o),
                None => deps::word_source(b, &n.var, &n.written).or_else(|| {
                    let w = n.written.trim_end_matches("-native");
                    deps::word_source(b, &n.var, w.trim_start_matches("nativesdk-"))
                }),
            };
            let var = match &n.option {
                Some(o) => format!("PACKAGECONFIG[{o}]"),
                None => n.var.clone(),
            };
            let at = match loc {
                Some(l) => format!("{var} at {l}"),
                None => var,
            };
            self.needs.push((recipe.to_string(), n, at));
        }
    }

    /// The warnings and notes, against what `after` provides.
    fn check(self, after: &Side<'_>, machine: Option<&str>) -> Result<Vec<String>> {
        let mut out = Vec::new();
        if self.needs.is_empty() && self.lost.is_empty() && self.patterns.is_empty() {
            return Ok(out);
        }
        // Most names are found where they are expected; only what is not is looked for in every
        // recipe.
        let (index, ws) = (after.index(), after.ws());
        let all: Vec<&Need> = self.needs.iter().map(|(_, n, _)| n).collect();
        let near = Supply::near(index, ws, machine, &all)?;
        let open: Vec<&(String, Need, String)> = self
            .needs
            .iter()
            .filter(|(_, n, _)| near.need(n) != Found::Yes)
            .collect();
        if open.is_empty() && self.lost.is_empty() && self.patterns.is_empty() {
            return Ok(out);
        }
        let supply = Supply::collect(index, ws, machine)?;
        let mut missing = 0usize;
        let mut nothing: BTreeSet<(&str, &str)> = BTreeSet::new();
        for (recipe, n, at) in &open {
            let either = match &n.or {
                Some(or) => format!("{} or {or}", n.name),
                None => n.name.clone(),
            };
            let name = &n.name;
            let what = if n.runtime { "RPROVIDES" } else { "PROVIDES" };
            let line = match supply.need(n) {
                Found::Yes => continue,
                Found::Nothing => {
                    // Said for the recipe; its variants' names fail with it.
                    let key = (at.as_str(), n.written.as_str());
                    if !self.variants.contains(recipe) {
                        nothing.insert(key);
                    } else if nothing.contains(&key) {
                        continue;
                    }
                    let hint = if !n.runtime && supply.run(name) == Found::Yes {
                        "; it is a package, and DEPENDS takes the names recipes provide"
                    } else if n.runtime && supply.build(name) == Found::Yes {
                        "; a recipe provides that name for DEPENDS, but no package has it"
                    } else {
                        ""
                    };
                    format!(
                        "warning: nothing provides {either}, which {recipe} now needs ({at}): BitBake stops with \"Nothing {what}\"{hint}"
                    )
                }
                Found::Skipped { recipe: by, why } => format!(
                    "warning: {either}, which {recipe} now needs ({at}), comes only from {by}, which BitBake skips: {why}"
                ),
                Found::Restricted { recipe: by, flags } => format!(
                    "warning: {either}, which {recipe} now needs ({at}), comes from {by}, which has LICENSE_FLAGS = \"{flags}\": BitBake skips it unless LICENSE_FLAGS_ACCEPTED accepts that"
                ),
                Found::Unsure { recipe: by } => format!(
                    "note: whether anything provides {either}, which {recipe} now needs ({at}), is not known: nothing does for certain, and what {by} provides depends on python"
                ),
            };
            missing += 1;
            if missing <= MAX_LISTED {
                out.push(line);
            }
        }
        if missing > MAX_LISTED {
            out.push(format!(
                "warning: {} more new dependencies are not provided for certain",
                missing - MAX_LISTED
            ));
        }
        let mut lost = self.lost;
        for (pattern, by) in self.patterns {
            for name in supply.needed_like(&pattern) {
                lost.entry((true, name)).or_insert_with(|| by.clone());
            }
        }
        let mut gone = 0usize;
        for ((runtime, name), by) in lost {
            let found = if runtime {
                supply.run(&name)
            } else {
                supply.build(&name)
            };
            let why = match found {
                Found::Nothing => String::new(),
                Found::Skipped { why, .. } => format!(" (skipped: {why})"),
                _ => continue,
            };
            let users = supply.users(runtime, &name);
            if users.is_empty() {
                continue;
            }
            gone += 1;
            if gone <= MAX_LISTED {
                let set: BTreeSet<String> = users.iter().cloned().collect();
                out.push(format!(
                    "warning: {by} no longer provides {name}{why}, nor does anything else, and {} still {}: {}",
                    plural(users.len(), "recipe"),
                    match (runtime, users.len()) {
                        (true, 1) => "needs it at run time",
                        (true, _) => "need it at run time",
                        (false, 1) => "needs it to build",
                        (false, _) => "need it to build",
                    },
                    listed(&set)
                ));
            }
        }
        if gone > MAX_LISTED {
            out.push(format!(
                "warning: {} more names recipes need are no longer provided",
                gone - MAX_LISTED
            ));
        }
        if missing + gone > 0 && !supply.failed.is_empty() {
            out.push(format!(
                "note: {} could not be evaluated, so what is provided there is not known",
                plural(supply.failed.len(), "recipe")
            ));
        }
        Ok(out)
    }
}

#[derive(Default)]
struct Counts {
    /// Per recipe, the most on one machine.
    derived: BTreeMap<String, usize>,
    only_derived: BTreeSet<String>,
    elsewhere: BTreeSet<String>,
    /// `BBCLASSEXTEND` variants evaluated, by name.
    variants: BTreeSet<String>,
    /// Variants that could not be: their name, or the `BBCLASSEXTEND` word.
    not_evaluated: BTreeSet<String>,
}

/// The names of the `BBCLASSEXTEND` variants either side has, and `<recipe> (<word>)` for the
/// words whose naming is not known (`ClassExtend::variant_name`).
fn variants(a: Option<&DataStore>, b: Option<&DataStore>) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut known, mut unknown) = (BTreeSet::new(), BTreeSet::new());
    for ds in [a, b].into_iter().flatten() {
        let Some(pn) = ds.value("PN").map(|v| v.text) else {
            continue;
        };
        let words = ds
            .value("BBCLASSEXTEND")
            .map(|v| v.text)
            .unwrap_or_default();
        // The words outside an expression that was not evaluated.
        for word in pwords::known_words(&words) {
            match ClassExtend::new(word).variant_name(&pn) {
                Some(name) => known.insert(name),
                None => unknown.insert(format!("{pn} ({word})")),
            };
        }
    }
    (known, unknown)
}

/// The first [`MAX_LISTED`] names.
fn listed(names: &BTreeSet<String>) -> String {
    let mut out = names
        .iter()
        .take(MAX_LISTED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > MAX_LISTED {
        out.push_str(", ...");
    }
    out
}

/// A change without its [`UNCERTAIN`] mark.
fn certain(change: &str) -> &str {
    change.strip_suffix(UNCERTAIN).unwrap_or(change)
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn recipe_unknown(name: &str) -> Error {
    Error::NotFound {
        what: format!("recipe {name}; list recipes with the recipe tool"),
    }
}

fn label(machine: &Option<String>) -> String {
    machine.clone().unwrap_or_else(|| "default".into())
}

fn machines(ws: &Workspace, index: &Index, given: &[String]) -> Result<Vec<Option<String>>> {
    let mut out: Vec<Option<String>> = Vec::new();
    for m in given.iter().map(|m| m.trim()).filter(|m| !m.is_empty()) {
        if !out.iter().any(|o| o.as_deref() == Some(m)) {
            out.push(Some(m.to_string()));
        }
    }
    if out.len() > MAX_MACHINES {
        return Err(Error::Invalid {
            msg: format!("{} machines; at most {MAX_MACHINES} at a time", out.len()),
        });
    }
    compare::check_conf(
        index,
        ws,
        "machine",
        &out.iter().flatten().cloned().collect::<Vec<_>>(),
    )?;
    if out.is_empty() {
        out.push(None);
    }
    Ok(out)
}

// ---- edits ----

/// The edits as file contents, each file once.
fn planned(ws: &Workspace, edits: &[Edit]) -> Result<Edits> {
    let mut out = Edits::new();
    for e in edits {
        let name = e.file.trim();
        let bad = |msg: &str| Error::Invalid {
            msg: format!("edit of {name}: {msg}"),
        };
        let abs = match name.parse::<Loc>().ok().and_then(|l| ws.abs_path(&l)) {
            Some(p) => p,
            None if Path::new(name).is_absolute() => PathBuf::from(name),
            // `Loc` wants lines; `layer:path` has none.
            None => name
                .split_once(':')
                .and_then(|(layer, path)| {
                    ws.abs_path(&Loc {
                        layer: layer.to_string(),
                        path: PathBuf::from(path),
                        lines: LineSpan::line(1),
                    })
                })
                .ok_or_else(|| bad("give the file as layer:path, with a layer of the workspace"))?,
        };
        let abs = ws.real_path(&abs);
        // Also refuses a path that leads out of the workspace through a symlink.
        let real = ws.confine(&abs)?;
        if FileKind::from_path(&abs).is_none() {
            return Err(bad(
                "not a metadata file (.bb, .bbappend, .inc, .bbclass, .conf), so no value depends on it",
            ));
        }
        let current = || -> Result<String> {
            match out.get(&abs) {
                Some(Content::File(b)) => Ok(String::from_utf8_lossy(b).into_owned()),
                Some(_) => Err(bad("it is deleted by an earlier edit")),
                None => fs::read_to_string(&real).map_err(|err| bad(&err.to_string())),
            }
        };
        let content = match (&e.content, &e.append, &e.old, &e.new, e.delete) {
            (Some(c), None, None, None, false) => Content::File(c.clone().into_bytes()),
            (None, Some(a), None, None, false) => {
                let mut text = current()?;
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(a);
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                Content::File(text.into_bytes())
            }
            (None, None, Some(old), Some(new), false) => {
                let text = current()?;
                match text.matches(old.as_str()).count() {
                    1 if !old.is_empty() => Content::File(text.replace(old, new).into_bytes()),
                    0 => return Err(bad("old does not occur in it")),
                    n => return Err(bad(&format!("old occurs {n} times; it must occur once"))),
                }
            }
            (None, None, None, None, true) => {
                current()?;
                Content::Absent
            }
            _ => return Err(bad("give one of content, append, old with new, or delete")),
        };
        out.insert(abs, content);
    }
    Ok(out)
}

// ---- git ----

struct Revisions {
    /// What turns the working tree into the older revision, and into the newer one (empty:
    /// the working tree itself).
    base: Edits,
    to: Edits,
    what: String,
}

fn revisions(
    ws: &Workspace,
    args: &Args,
    base: &str,
    notes: &mut Vec<String>,
) -> Result<Revisions> {
    validate_revision(base)?;
    let to = args.to.as_deref().map(str::trim).filter(|t| !t.is_empty());
    if let Some(t) = to {
        validate_revision(t)?;
    }
    let layers: Vec<&Layer> = match args.layer.as_deref().map(str::trim) {
        Some(n) => vec![ws.layer(n).ok_or_else(|| Error::NotFound {
            what: format!("layer {n}; list layers with the layers tool"),
        })?],
        None => ws.layers.iter().filter(|l| l.writable).collect(),
    };
    if layers.is_empty() {
        return Err(Error::Invalid {
            msg: "no layer is writable (sous-chef.toml writable_layers): name the layer to compare in layer".into(),
        });
    }
    let mut out = Revisions {
        base: Edits::new(),
        to: Edits::new(),
        what: String::new(),
    };
    let mut commits: BTreeSet<String> = BTreeSet::new();
    let mut without: Vec<&str> = Vec::new();
    for l in &layers {
        let Some(commit) = merge_base(&l.root, base, to.unwrap_or("HEAD")) else {
            without.push(&l.name);
            continue;
        };
        at_commit(&l.root, &commit, &mut out.base)?;
        if let Some(t) = to {
            let t = commit_of(&l.root, t).ok_or_else(|| no_revision(t, &l.name))?;
            at_commit(&l.root, &t, &mut out.to)?;
        }
        commits.insert(commit.chars().take(12).collect());
    }
    if commits.is_empty() {
        return Err(no_revision(base, &without.join(", ")));
    }
    if !without.is_empty() {
        notes.push(format!(
            "note: not compared, {base} is no revision with a common history there: {}",
            without.join(", ")
        ));
    }
    let commits: Vec<String> = commits.into_iter().collect();
    out.what = format!(
        "{} against {base} (from {})",
        to.unwrap_or("the working tree"),
        commits.join(", ")
    );
    Ok(out)
}

pub(super) fn no_revision(rev: &str, layer: &str) -> Error {
    Error::Invalid {
        msg: format!(
            "revision {rev:?} is not a commit with a common history in the repository of {layer} (nothing is fetched; a shallow clone may lack it)"
        ),
    }
}

pub(super) fn commit_of(dir: &Path, rev: &str) -> Option<String> {
    let spec = format!("{rev}^{{commit}}");
    let out = gitcmd::git_text(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &spec,
        ],
    )?;
    Some(out.trim().to_string()).filter(|h| h.len() >= 40)
}

fn merge_base(dir: &Path, a: &str, b: &str) -> Option<String> {
    let (a, b) = (commit_of(dir, a)?, commit_of(dir, b)?);
    let out = gitcmd::git_text(dir, &["merge-base", &a, &b])?;
    Some(out.trim().to_string()).filter(|h| h.len() >= 40)
}

/// Adds what turns the working tree under `root` into `commit`; metadata git does not track is
/// taken out.
fn at_commit(root: &Path, commit: &str, out: &mut Edits) -> Result<()> {
    tracked_at(root, commit, out)?;
    let untracked = gitcmd::git(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            ".",
        ],
    )
    .ok_or_else(|| Error::Invalid {
        msg: format!("git ls-files failed in {}", root.display()),
    })?;
    for p in gitcmd::nul_fields(&untracked) {
        // Relative to the directory git ran in, unlike the paths of `diff`.
        let path = root.join(p);
        if FileKind::from_path(&path).is_some() {
            out.insert(path, Content::Absent);
        }
    }
    Ok(())
}

/// Adds what a checkout of `commit` changes under `root`: the files git tracks.
pub(super) fn tracked_at(root: &Path, commit: &str, out: &mut Edits) -> Result<()> {
    let git_failed = |what: &str| Error::Invalid {
        msg: format!("git {what} failed in {}", root.display()),
    };
    let top = gitcmd::git_text(root, &["rev-parse", "--show-toplevel"])
        .map(|t| PathBuf::from(t.trim_end_matches('\n')))
        .ok_or_else(|| git_failed("rev-parse"))?;
    // `:<old mode> <new mode> <old oid> <new oid> <status>\0<path>\0`; the old side is the
    // commit, the new one the working tree.
    let raw = gitcmd::git(
        root,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--ignore-submodules=all",
            commit,
            "--",
            ".",
        ],
    )
    .ok_or_else(|| git_failed("diff"))?;
    let fields = gitcmd::nul_fields(&raw);
    let mut wanted: Vec<(PathBuf, String, String)> = Vec::new();
    for [meta, path] in fields.as_chunks::<2>().0 {
        let meta: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        let [mode, _, oid, ..] = meta.as_slice() else {
            continue;
        };
        let path = top.join(path);
        match *mode {
            "000000" => {
                out.insert(path, Content::Absent);
            }
            // A submodule: not this repository's files.
            "160000" => {}
            mode => wanted.push((path, mode.to_string(), oid.to_string())),
        }
    }
    let oids: Vec<&str> = wanted.iter().map(|w| w.2.as_str()).collect();
    let blobs =
        gitcmd::cat_file_batch(root, &oids, GIT_TIMEOUT).map_err(|e| Error::Invalid { msg: e })?;
    for ((path, mode, _), blob) in wanted.into_iter().zip(blobs) {
        let bytes = blob.ok_or_else(|| git_failed("cat-file"))?;
        let content = if mode == "120000" {
            Content::Symlink(PathBuf::from(String::from_utf8_lossy(&bytes).into_owned()))
        } else {
            // Only the stat differed.
            if fs::read(&path).is_ok_and(|now| now == bytes)
                && fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
            {
                continue;
            }
            Content::File(bytes)
        };
        out.insert(path, content);
    }
    Ok(())
}

// ---- which recipes ----

/// The names of the recipes the files reach in this side's index.
fn reached(side: &Side<'_>, files: &BTreeSet<(String, PathBuf)>) -> Result<BTreeSet<String>> {
    let index = side.index();
    let mut out = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut queue = Vec::new();
    for (layer, path) in files {
        queue.extend(query::file_by_path(index, layer, path)?);
    }
    while let Some(f) = queue.pop() {
        if !seen.insert(f.id) {
            continue;
        }
        match f.kind {
            FileKind::Recipe => {
                if query::not_collected(index, f.id)?.is_none() {
                    out.extend(f.pn.clone());
                }
            }
            FileKind::Append => {
                for e in query::edges_from(index, f.id)? {
                    if e.kind == "bbappend" {
                        queue.extend(e.target);
                    }
                }
            }
            _ => {}
        }
        for e in query::edges_to(index, f.id)? {
            if e.kind != "bbappend" {
                queue.push(e.src);
            }
        }
    }
    Ok(out)
}

/// The recipe a configuration variable is about: `X:pn-<recipe>`, `PREFERRED_VERSION_<recipe>`,
/// `PREFERRED_PROVIDER_<recipe>`.
fn named_recipe(name: &str) -> Option<String> {
    if let Some(pn) = name.split(':').find_map(|w| w.strip_prefix("pn-")) {
        return Some(pn.to_string());
    }
    ["PREFERRED_VERSION_", "PREFERRED_PROVIDER_"]
        .iter()
        .find_map(|p| name.strip_prefix(p))
        .map(|n| n.split(':').next().unwrap_or(n).to_string())
}

// ---- the difference of two evaluations ----

#[derive(Default)]
struct Differences {
    /// Variable, change, pointer.
    rows: Vec<(String, String, String)>,
    derived: usize,
    /// Changed `X:<override>` that have no effect on `X` here.
    elsewhere: BTreeSet<String>,
}

/// A statement without its line: where it is, the name as written, the operator, the text
/// and whether it takes effect.
type Statement = (String, String, String, String, bool);

/// The statements on `name`, each with its pointer.
fn statements(side: &Side<'_>, ds: &DataStore, name: &str) -> Vec<(Statement, String)> {
    let function = ds.is_function(name);
    ds.history(name)
        .into_iter()
        .map(|(op, st)| {
            let text = if function {
                body(side.ws(), &op.loc).unwrap_or_else(|| op.value.clone())
            } else {
                op.value.clone()
            };
            let mut written = op.var.base.clone();
            for o in &op.var.overrides {
                written.push(':');
                written.push_str(o);
            }
            (
                (
                    format!("{}:{}", op.loc.layer, op.loc.path.display()),
                    written,
                    op.kind.label(op.op),
                    side.real(&text),
                    st == OpStatus::Applied,
                ),
                op.loc.to_string(),
            )
        })
        .collect()
}

fn body(ws: &Workspace, loc: &Loc) -> Option<String> {
    let text = fs::read_to_string(ws.confine(&ws.abs_path(loc)?).ok()?).ok()?;
    let from = (loc.lines.start as usize).saturating_sub(1);
    let n = (loc.lines.end as usize).saturating_sub(from);
    Some(
        text.lines()
            .skip(from)
            .take(n)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn differences(a: &Side<'_>, b: &Side<'_>, da: &DataStore, db: &DataStore) -> Differences {
    let mut out = Differences::default();
    let names: BTreeSet<String> = da
        .names()
        .into_iter()
        .chain(db.names())
        .filter(|n| !n.starts_with("__anon_"))
        // The layer's path as a regular expression.
        .filter(|n| !n.starts_with("BBFILE_PATTERN"))
        // `X:o` alone may make `X`.
        .flat_map(|n| match n.split_once(':') {
            Some((base, _)) => vec![base.to_string(), n],
            None => vec![n],
        })
        .collect();
    // `FILES:<package>` is a variable of its own; `X:<machine>` only a way to set `X`.
    let packages: BTreeSet<String> = [da, db]
        .iter()
        .filter_map(|ds| ds.value("PACKAGES"))
        .flat_map(|v| {
            v.text
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut listed: BTreeSet<&str> = BTreeSet::new();
    for name in &names {
        let function = da.is_function(name) || db.is_function(name);
        let (va, vb) = (
            compare::value_of(da, name, None),
            compare::value_of(db, name, None),
        );
        let (ta, tb) = (
            va.text.as_deref().map(|t| a.real(t)),
            vb.text.as_deref().map(|t| b.real(t)),
        );
        // A function's value lists its pieces by pointer, which move with the lines.
        if !function && ta == tb {
            continue;
        }
        let (sa, sb) = (statements(a, da, name), statements(b, db, name));
        let own = changed_statement(&sa, &sb);
        let Some(loc) = own else {
            if !function && ta != tb {
                out.derived += 1;
            }
            continue;
        };
        if let Some((base, rest)) = name.split_once(':') {
            if listed.contains(base) {
                continue;
            }
            if !rest.split(':').any(|o| packages.contains(o)) {
                out.elsewhere.insert(name.clone());
                continue;
            }
        }
        listed.insert(name);
        let change = if function {
            match (&ta, &tb) {
                (None, _) => "function added".to_string(),
                (_, None) => "function removed".to_string(),
                _ => "function changed".to_string(),
            }
        } else {
            describe(ta.as_deref(), tb.as_deref())
        };
        let change = if va.uncertain || vb.uncertain {
            format!("{change}{UNCERTAIN}")
        } else {
            change
        };
        out.rows.push((name.clone(), change, loc));
    }
    // Flags (checksums, task dependencies) of the variables and tasks of either side.
    for name in &names {
        let flags: BTreeSet<String> = da
            .flag_names(name)
            .into_iter()
            .chain(db.flag_names(name))
            .collect();
        for f in flags {
            let text = |s: &Side<'_>, ds: &DataStore| ds.flag(name, &f).map(|v| s.real(&v.text));
            let (ta, tb) = (text(a, da), text(b, db));
            if ta == tb {
                continue;
            }
            // Of the flag's own statements; BitBake's own flags have none.
            let last = |ds: &DataStore| {
                ds.flag_history(name, &f)
                    .into_iter()
                    .rev()
                    .find(|(_, st)| *st == OpStatus::Applied)
                    .map(|(op, _)| (op.value, op.loc.to_string()))
            };
            let (la, lb) = (last(da), last(db));
            if la.as_ref().map(|x| &x.0) == lb.as_ref().map(|x| &x.0) {
                out.derived += usize::from(la.is_some());
                continue;
            }
            let loc = match (lb, la) {
                (Some((_, l)), _) => l,
                (None, Some((_, l))) => format!("{l} (before)"),
                (None, None) => "-".into(),
            };
            out.rows.push((
                format!("{name}[{f}]"),
                describe(ta.as_deref(), tb.as_deref()),
                loc,
            ));
        }
    }
    let appends = |ds: &DataStore| -> Vec<String> {
        ds.replay()
            .appends
            .iter()
            .map(|l| format!("{}:{}", l.layer, l.path.display()))
            .collect()
    };
    let (pa, pb) = (appends(da), appends(db));
    for p in pb.iter().filter(|p| !pa.contains(p)) {
        out.rows
            .push(("(bbappend)".into(), "now applies".into(), p.clone()));
    }
    for p in pa.iter().filter(|p| !pb.contains(p)) {
        out.rows
            .push(("(bbappend)".into(), "no longer applies".into(), p.clone()));
    }
    let (ka, kb) = (da.tasks(), db.tasks());
    for (from, to, what) in [(ka, kb, "task added"), (kb, ka, "task removed")] {
        for t in to.iter().filter(|t| !from.contains(t)) {
            out.rows.push((t.clone(), what.into(), "-".into()));
        }
    }
    out
}

/// The names, as written, of every statement only one side has, whether or not it takes effect
/// here (`X:append:pn-foo` in a configuration does so only for foo).
fn changed_names(a: &Side<'_>, b: &Side<'_>, da: &DataStore, db: &DataStore) -> BTreeSet<String> {
    let all = |s: &Side<'_>, ds: &DataStore| -> BTreeSet<Statement> {
        ds.names()
            .iter()
            .flat_map(|n| statements(s, ds, n))
            .map(|(s, _)| s)
            .collect()
    };
    let (sa, sb) = (all(a, da), all(b, db));
    sa.symmetric_difference(&sb).map(|s| s.1.clone()).collect()
}

/// The pointer of the statement that makes the difference: the last new one, one that takes
/// effect first; else the last that is gone. `None` when both sides have the same statements.
fn changed_statement(a: &[(Statement, String)], b: &[(Statement, String)]) -> Option<String> {
    let only = |x: &[(Statement, String)], y: &[(Statement, String)]| -> Vec<(bool, String)> {
        let mut rest: Vec<&Statement> = y.iter().map(|s| &s.0).collect();
        let mut out = Vec::new();
        for (s, loc) in x {
            match rest.iter().position(|r| *r == s) {
                Some(i) => {
                    rest.swap_remove(i);
                }
                None => out.push((s.4, loc.clone())),
            }
        }
        out
    };
    let pick = |v: &[(bool, String)]| {
        v.iter()
            .rev()
            .find(|(applied, _)| *applied)
            .or(v.last())
            .cloned()
    };
    let (gone, new) = (only(a, b), only(b, a));
    match (pick(&new), pick(&gone)) {
        (Some((true, loc)), _) | (Some((false, loc)), None) => Some(loc),
        (_, Some((_, loc))) => Some(format!("{loc} (before)")),
        (None, None) => {
            // The same statements in another order.
            let order =
                |v: &[(Statement, String)]| v.iter().map(|s| s.0.clone()).collect::<Vec<_>>();
            (order(a) != order(b))
                .then(|| b.last().map(|s| s.1.clone()))
                .flatten()
        }
    }
}

/// `"a" -> "b"`, or the words added and lacking when the values are too long to show.
fn describe(a: Option<&str>, b: Option<&str>) -> String {
    let show = |v: Option<&str>| match v {
        None => "(not set)".to_string(),
        Some(t) => format!("\"{}\"", t.trim()),
    };
    let (x, y) = (show(a), show(b));
    let short = |s: &str| render::snippet(s) == s && s.len() <= 60;
    if let (Some(a), Some(b)) = (a, b)
        && !(short(&x) && short(&y))
        && let Some(d) = compare::word_diff(a, b, false)
    {
        return render::truncate_value(&d, 300, None);
    }
    format!("{} -> {}", render::snippet(&x), render::snippet(&y))
}

// ---- CLI ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ImpactFormat {
    #[default]
    Text,
    Json,
    /// For a pull request comment or a job summary.
    Markdown,
}

/// `sous-chef impact`.
#[derive(Debug, Clone, clap::Args)]
pub struct ImpactCliArgs {
    /// Compare with this git revision, from its merge base (a pull request's target branch).
    #[arg(long, value_name = "REV", required_unless_present = "edit")]
    pub base: Option<String>,
    /// The newer revision (default: the working tree).
    #[arg(long, value_name = "REV", requires = "base")]
    pub to: Option<String>,
    /// The layer to compare (default: the writable ones).
    // Not `--layer`: that is the global option for an extra layer directory.
    #[arg(long = "in-layer", value_name = "LAYER", requires = "base")]
    pub layer: Option<String>,
    /// Try a file with the contents of another instead: layer:path=NEWFILE.
    #[arg(long, value_name = "FILE=NEWFILE", conflicts_with = "base")]
    pub edit: Vec<String>,
    /// More recipes to compare.
    #[arg(long, value_delimiter = ',')]
    pub recipes: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    pub machines: Vec<String>,
    /// Evaluate at most this many of the recipes the change reaches.
    #[arg(long, default_value_t = 1000)]
    pub max_recipes: usize,
    /// Default: text, laid out when stdout is a terminal.
    #[arg(long, value_enum)]
    pub format: Option<ImpactFormat>,
}

pub fn cli(cfg: &crate::config::Config, a: &ImpactCliArgs) -> Result<String> {
    let mut edits = Vec::new();
    for e in &a.edit {
        let (file, from) = e.split_once('=').ok_or_else(|| Error::Invalid {
            msg: format!("--edit {e}: give layer:path=NEWFILE"),
        })?;
        edits.push(Edit {
            file: file.to_string(),
            content: Some(fs::read_to_string(from).map_err(|err| Error::Invalid {
                msg: format!("--edit {e}: {from}: {err}"),
            })?),
            ..Edit::default()
        });
    }
    let args = Args {
        edits,
        base: a.base.clone(),
        to: a.to.clone(),
        layer: a.layer.clone(),
        recipes: a.recipes.clone(),
        machines: a.machines.clone(),
        ..Args::default()
    };
    let ctx = Ctx::open(cfg.clone())?;
    let mut index = ctx.index.try_lock().map_err(|_| Error::Invalid {
        msg: "the index is in use".into(),
    })?;
    index.refresh(&ctx.workspace)?;
    let found = compute(&ctx, &index, &args, a.max_recipes)?;
    Ok(match a.format.unwrap_or_default() {
        ImpactFormat::Text => found.table().render_as(Format::Text, render::WHOLE),
        ImpactFormat::Json => found.table().render_as(Format::Json, render::WHOLE),
        ImpactFormat::Markdown => found.markdown(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipes_named_by_a_configuration_variable() {
        let n = |s: &str| named_recipe(s);
        assert_eq!(n("PACKAGECONFIG:append:pn-curl").as_deref(), Some("curl"));
        assert_eq!(
            n("PREFERRED_VERSION_linux-yocto:x").as_deref(),
            Some("linux-yocto")
        );
        assert_eq!(n("DISTRO_FEATURES"), None);
    }

    #[test]
    fn markdown_keeps_values_as_text() {
        let i = Impact {
            title: "t".into(),
            rows: vec![Row {
                recipe: "r".into(),
                variable: "V".into(),
                change: "\"a|b\" -> \"`x` @someone\"".into(),
                loc: "l:p:1".into(),
                machines: vec![],
            }],
            ..Impact::default()
        };
        let m = i.markdown();
        assert!(
            m.contains("| `r` | `V` | ``\"a\\|b\" -> \"`x` @someone\"`` | `l:p:1` |"),
            "{m}"
        );
    }
}
