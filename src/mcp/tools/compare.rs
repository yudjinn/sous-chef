//! Tool `compare`: one variable, or a whole recipe, evaluated in several configurations.
//! See docs/mcp-tools.md.
//!
//! A configuration is a machine and a distro (`machines` × `distros`), or a multiconfig
//! (`mcs`). With `mcs`, or when the arguments name only one configuration, the configured
//! default comes first as the one to compare against. Each is a normal static evaluation
//! (`eval::evaluate`): nothing is inferred from one configuration about another.
//!
//! - With `name`: one row per operation whose status is not the same everywhere (the
//!   operations that make the difference), a column per configuration, `-` where the
//!   statement's file is not read. The notes give each distinct final value with the
//!   configurations that have it, and the words each adds and lacks against the first.
//! - Without `name`: one row per variable that is *set* differently: its value differs and
//!   so do its own operations. A variable that differs only because a variable it
//!   references does (`WORKDIR` through `MACHINE_ARCH`) is counted in a note, not listed.
//!   Rows whose difference is made by the recipe's own files come first, then by classes.
//!   With a recipe, those only the configuration makes (a machine's tune variables) are
//!   counted, not listed: they are the same for every recipe, and a call without one lists
//!   them.
//!
//! A value the evaluator flags (python not evaluated, an unresolved name) keeps its flag:
//! neither "the same" nor "different" is claimed as certain for it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

use super::var;
use crate::error::{Error, Result};
use crate::eval::{self, DataStore, Target, Value};
use crate::index::Index;
use crate::index::query;
use crate::mcp::{Ctx, progress};
use crate::render::{self, Format, Table};
use crate::types::{FileKind, Loc};
use crate::workspace::{Workspace, resolve};

/// Most configurations one call evaluates.
pub const MAX_CONFIGS: usize = 12;

/// A cell that gives words added and lacking is cut at this many characters.
const MAX_CELL_CHARS: usize = 240;

/// At most this many differing references are named.
const MAX_THROUGH: usize = 6;

/// Unknown-machine errors name at most this many known ones.
const MAX_KNOWN: usize = 20;

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct Args {
    /// Variable, `VAR[flag]` or function; omit for every variable set differently.
    pub name: Option<String>,
    /// Recipe; omit for global configuration.
    pub recipe: Option<String>,
    /// Machines; one alone is compared with the default.
    #[serde(default)]
    pub machines: Vec<String>,
    /// Distros, combined with each machine.
    #[serde(default)]
    pub distros: Vec<String>,
    /// Multiconfigs, compared with the default.
    #[serde(default)]
    pub mcs: Vec<String>,
    /// Output budget in tokens (default 600).
    pub budget_tokens: Option<usize>,
    /// `text` (default) or `json`.
    pub format: Option<Format>,
}

/// One configuration and its evaluation.
struct Side {
    label: String,
    ds: DataStore,
}

pub async fn run(ctx: &Ctx, args: Args) -> Result<String> {
    let configs = configurations(&args)?;
    let name = match args.name.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(n) => Some(var::split_flag(n)?),
    };
    let mut index = ctx.index.lock().await;
    let report = index.refresh(&ctx.workspace)?;
    check_conf(&index, &ctx.workspace, "machine", &args.machines)?;
    check_conf(&index, &ctx.workspace, "distro", &args.distros)?;
    let total = configs.len() as u64;
    let mut sides = Vec::new();
    for (i, c) in configs.iter().enumerate() {
        let target = var::recipe_target_in(
            &index,
            args.recipe.as_deref(),
            c.machine.as_deref(),
            c.distro.as_deref(),
            c.mc.as_deref(),
        )?;
        let ds = progress::blocking(|| eval::evaluate(&index, &ctx.workspace, &target))?;
        sides.push(Side {
            label: label(c),
            ds,
        });
        progress::of(i as u64 + 1, total, &format!("compare: {}", label(c)));
    }
    drop(index);

    let full = args.budget_tokens == Some(render::WHOLE);
    let mut t = match &name {
        Some((n, flag)) => one_variable(ctx, &sides, n, flag.as_deref(), full)?,
        None => progress::blocking(|| whole(&sides, args.recipe.is_some())),
    };
    config_notes(&mut t, &sides);
    if let Some(line) = render::freshness_line(&report) {
        t.note(&line);
    }
    let budget = args
        .budget_tokens
        .unwrap_or(ctx.config.output.budget_tokens);
    Ok(t.render_as(args.format.unwrap_or_default(), budget))
}

// ---- configurations ----

/// The configurations the arguments name, as targets without a recipe, each once.
fn configurations(args: &Args) -> Result<Vec<Target>> {
    fn clean(v: &[String]) -> Vec<String> {
        v.iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }
    let (machines, distros, mcs) = (
        clean(&args.machines),
        clean(&args.distros),
        clean(&args.mcs),
    );
    if machines.is_empty() && distros.is_empty() && mcs.is_empty() {
        return Err(Error::Invalid {
            msg: "nothing to compare: give machines, distros or mcs (one is compared with the configured default)".into(),
        });
    }
    if args
        .recipe
        .as_deref()
        .is_some_and(|r| eval::multiconfig::split_mc(r.trim()).is_some())
    {
        return Err(Error::Invalid {
            msg: "give the recipe without mc:<name>: and name the multiconfigs in mcs".into(),
        });
    }
    let or_default = |v: Vec<String>| -> Vec<Option<String>> {
        if v.is_empty() {
            vec![None]
        } else {
            v.into_iter().map(Some).collect()
        }
    };
    let mut out: Vec<Target> = Vec::new();
    if !machines.is_empty() || !distros.is_empty() {
        let distros = or_default(distros);
        for m in or_default(machines) {
            for d in &distros {
                out.push(Target {
                    machine: m.clone(),
                    distro: d.clone(),
                    ..Target::default()
                });
            }
        }
    }
    if out.len() + mcs.len() == 1 || out.is_empty() {
        out.insert(0, Target::default());
    }
    out.extend(mcs.into_iter().map(|m| Target {
        mc: Some(m),
        ..Target::default()
    }));
    let mut seen = Vec::new();
    out.retain(|t| {
        let new = !seen.contains(t);
        if new {
            seen.push(t.clone());
        }
        new
    });
    if out.len() > MAX_CONFIGS {
        return Err(Error::Invalid {
            msg: format!(
                "{} configurations; compare at most {MAX_CONFIGS} at a time",
                out.len()
            ),
        });
    }
    Ok(out)
}

fn label(t: &Target) -> String {
    if let Some(mc) = &t.mc {
        return format!("mc:{mc}");
    }
    match (&t.machine, &t.distro) {
        (Some(m), Some(d)) => format!("{m}/{d}"),
        (Some(m), None) => m.clone(),
        (None, Some(d)) => d.clone(),
        (None, None) => "default".into(),
    }
}

/// OE-core's `sanity.bbclass` (`check_sanity_everybuild`) stops the build on a `MACHINE`
/// without `conf/machine/<m>.conf` along `BBPATH`, and on a `DISTRO` other than `nodistro`
/// with neither `conf/distro/<d>.conf` nor `conf/distro/include/<d>.inc`. Evaluated here,
/// such a name would silently look like a configuration that sets nothing: an error.
pub(super) fn check_conf(
    index: &Index,
    ws: &Workspace,
    kind: &str,
    names: &[String],
) -> Result<()> {
    let valid = |n: &str| {
        let has = |rel: String| resolve::find_in_bbpath(ws, &rel, Path::new("")).is_some();
        has(format!("conf/{kind}/{n}.conf"))
            || (kind == "distro"
                && (n == "nodistro" || has(format!("conf/distro/include/{n}.inc"))))
    };
    let Some(bad) = names
        .iter()
        .map(|n| n.trim())
        .find(|n| !n.is_empty() && !valid(n))
    else {
        return Ok(());
    };
    let dir = PathBuf::from(format!("conf/{kind}"));
    let mut known = BTreeSet::new();
    for l in query::layer_stats(index)? {
        for f in query::files_in_layer(index, &l.name)? {
            if f.path.parent() == Some(dir.as_path())
                && f.path.extension().is_some_and(|e| e == "conf")
                && let Some(stem) = f.path.file_stem()
            {
                known.insert(stem.to_string_lossy().into_owned());
            }
        }
    }
    let list: Vec<&str> = known.iter().take(MAX_KNOWN).map(String::as_str).collect();
    let more = match known.len().saturating_sub(MAX_KNOWN) {
        0 => String::new(),
        n => format!(" (+{n} more)"),
    };
    Err(Error::NotFound {
        what: format!(
            "{kind} {bad}: no enabled layer has conf/{kind}/{bad}.conf; known: {}{more}",
            if list.is_empty() {
                "none".to_string()
            } else {
                list.join(", ")
            }
        ),
    })
}

// ---- one variable ----

/// What identifies an operation across evaluations: the statement (pointer, name as
/// written, operator). Two evaluations of one file give equal keys.
type OpKey = (String, String, String);

/// The operations on `name` in parse order with their status in this evaluation.
fn ops(ds: &DataStore, name: &str, flag: Option<&str>) -> Vec<(OpKey, [String; 4], &'static str)> {
    let list = match flag {
        Some(f) => ds.flag_history(name, f),
        None => ds.history(name),
    };
    let mut out: Vec<(OpKey, [String; 4], &'static str)> = list
        .iter()
        .map(|(op, st)| {
            let label = op.kind.label(op.op);
            let ovr = var::override_str(op);
            let loc = op.loc.to_string();
            (
                (loc.clone(), ovr.clone(), label.clone()),
                [label, ovr, loc, var::op_snippet(ds, op)],
                var::status_str(*st),
            )
        })
        .collect();
    for u in ds.unsets(name) {
        if u.flag.as_deref() != flag || (name.contains(':') && u.name != name) {
            continue;
        }
        let loc = u.loc.to_string();
        out.push((
            (loc.clone(), u.name.clone(), "unset".into()),
            [
                "unset".into(),
                "-".into(),
                loc,
                render::snippet(&format!("unset {}", u.name)),
            ],
            "applied",
        ));
    }
    out
}

/// The rows of every evaluation merged: the first one's order, an operation only a later
/// one has placed after the operation it follows there.
fn merged_ops(
    sides: &[Side],
    names: &[String],
    flag: Option<&str>,
) -> Vec<([String; 4], Vec<&'static str>)> {
    let mut rows: Vec<(OpKey, [String; 4], Vec<&'static str>)> = Vec::new();
    for (i, (s, name)) in sides.iter().zip(names).enumerate() {
        let mut after = 0usize;
        for (key, cells, status) in ops(&s.ds, name, flag) {
            // A statement may repeat (a file read twice): match the next free occurrence.
            match rows.iter().position(|r| r.0 == key && r.2[i] == "-") {
                Some(at) => {
                    rows[at].2[i] = status;
                    after = at + 1;
                }
                None => {
                    let mut st = vec!["-"; sides.len()];
                    st[i] = status;
                    rows.insert(after, (key, cells, st));
                    after += 1;
                }
            }
        }
    }
    rows.into_iter().map(|(_, c, s)| (c, s)).collect()
}

/// A value as compared: its text and whether it is certain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Shown {
    /// `None`: not set.
    pub(super) text: Option<String>,
    function: bool,
    pub(super) uncertain: bool,
}

fn flagged(v: &Value) -> bool {
    v.unevaluated_python || !v.unresolved.is_empty()
}

pub(super) fn value_of(ds: &DataStore, name: &str, flag: Option<&str>) -> Shown {
    let function = flag.is_none() && ds.is_function(name);
    let v = match flag {
        Some(f) => ds.flag(name, f),
        None => ds.value(name),
    };
    Shown {
        uncertain: v.as_ref().is_some_and(flagged),
        text: v.map(|v| v.text),
        function,
    }
}

fn one_variable(
    ctx: &Ctx,
    sides: &[Side],
    name: &str,
    flag: Option<&str>,
    full: bool,
) -> Result<Table> {
    // `FILES:${PN}` is expanded in each configuration.
    let names: Vec<String> = sides
        .iter()
        .map(|s| {
            if name.contains("${") {
                s.ds.expand(name).text
            } else {
                name.to_string()
            }
        })
        .collect();
    let mut header = vec!["op", "override", "loc", "snippet"];
    header.extend(sides.iter().map(|s| s.label.as_str()));
    let mut t = Table::new(&header);
    let rows = merged_ops(sides, &names, flag);
    let mut same = 0usize;
    for (cells, statuses) in &rows {
        if statuses.iter().all(|s| *s == statuses[0]) {
            same += 1;
            continue;
        }
        let mut row: Vec<&str> = cells.iter().map(String::as_str).collect();
        row.extend(statuses.iter());
        t.row(&row);
    }

    let values: Vec<Shown> = sides
        .iter()
        .zip(&names)
        .map(|(s, n)| value_of(&s.ds, n, flag))
        .collect();
    // Distinct values in order, each with the configurations that have it.
    let mut groups: Vec<(&Shown, Vec<usize>)> = Vec::new();
    for (i, v) in values.iter().enumerate() {
        match groups.iter_mut().find(|(g, _)| g.text == v.text) {
            Some((_, at)) => at.push(i),
            None => groups.push((v, vec![i])),
        }
    }
    let shown_name = match flag {
        Some(f) => format!("{name}[{f}]"),
        None => name.to_string(),
    };
    let uncertain: Vec<&str> = sides
        .iter()
        .zip(&values)
        .filter(|(_, v)| v.uncertain)
        .map(|(s, _)| s.label.as_str())
        .collect();
    let never_set = rows.is_empty() && values.iter().all(|v| v.text.is_none());
    t.note(&match (groups.len(), uncertain.is_empty()) {
        // Python may set it, differently in each.
        _ if never_set => format!("{shown_name} is set by no statement in any of the {}", sides.len()),
        (1, true) => format!("{shown_name} is the same in all {}", sides.len()),
        (1, false) => format!(
            "{shown_name} has the same text in all {}, but is uncertain in {}: BitBake's values may differ",
            sides.len(),
            uncertain.join(", ")
        ),
        (n, true) => format!("{shown_name} has {n} different values"),
        (n, false) => format!(
            "{shown_name} has {n} different texts; uncertain in {}",
            uncertain.join(", ")
        ),
    });
    for (v, at) in &groups {
        let who: Vec<&str> = at.iter().map(|i| sides[*i].label.as_str()).collect();
        let text = match &v.text {
            None => "not set".to_string(),
            Some(x) if v.function => format!("function: {}", x.trim().replace('\n', ", ")),
            Some(x) => {
                let side = &sides[at[0]];
                let mut s = var::shown_value(
                    ctx,
                    x,
                    &format!("compare {shown_name} ({})", side.label),
                    full,
                )?;
                let v = match flag {
                    Some(f) => side.ds.flag(&names[at[0]], f),
                    None => side.ds.value(&names[at[0]]),
                };
                if let Some(v) = v {
                    s.push_str(&var::unresolved_note(&side.ds, &v));
                }
                s
            }
        };
        t.note(&format!("final {}: {text}", who.join(", ")));
    }
    if let Some(((first, first_at), rest)) = groups.split_first()
        && !first.function
    {
        for (v, at) in rest {
            if let (Some(a), Some(b)) = (&first.text, &v.text)
                && let Some(d) = word_diff(a, b, full)
            {
                t.note(&format!(
                    "{} against {}: {d}",
                    sides[at[0]].label, sides[first_at[0]].label
                ));
            }
        }
    }
    if t.is_empty() && groups.len() > 1 {
        let through = differing_references(sides, &names, flag);
        t.note(&if through.is_empty() {
            "note: no statement of its own differs: the difference comes through what the value references".to_string()
        } else {
            format!(
                "note: no statement of its own differs: the difference comes through {}",
                through.join(", ")
            )
        });
    }
    if same > 0 {
        t.note(&format!(
            "note: {same} operation{} with the same status in every configuration not shown (var shows them)",
            if same == 1 { "" } else { "s" }
        ));
    }
    if rows.is_empty() {
        t.note(&format!("note: no operation on {shown_name}: if it exists, python sets it (not run), and it may differ"));
    }
    let per_side: Vec<Vec<String>> = sides
        .iter()
        .zip(&names)
        .map(|(s, n)| {
            let mut v = Vec::new();
            if flag.is_none() && !s.ds.is_function(n) {
                v.extend(var::uncertain_notes(&s.ds, n));
            }
            // The warnings about anonymous python that bear on this variable; those every
            // value of the recipe carries are summed up below.
            v.extend(var::replay_notes(&s.ds, n).into_iter().filter(|l| {
                !s.ds.replay().target_notes.contains(l)
                    && !l.contains("anonymous python functions were not run")
                    && !l.contains("anonymous python function was not run")
                    && !l.contains("variables through computed names")
            }));
            v
        })
        .collect();
    merge_notes(&mut t, sides, per_side);
    let opaque = sides
        .iter()
        .flat_map(|s| &s.ds.replay().anonymous)
        .filter(|a| a.opaque && a.returns_early.is_none())
        .map(|a| a.loc.to_string())
        .collect::<BTreeSet<_>>()
        .len();
    if opaque > 0 {
        t.note(&format!(
            "warning: {opaque} anonymous python function{} variables through computed names and {} not run, so any value may differ (var lists them)",
            if opaque == 1 { " changes" } else { "s change" },
            if opaque == 1 { "is" } else { "are" }
        ));
    }
    Ok(t)
}

/// The variables the statements of `names` name (`${X}`, or a quoted `'X'` in python) whose
/// values differ between the configurations, at most [`MAX_THROUGH`].
fn differing_references(sides: &[Side], names: &[String], flag: Option<&str>) -> Vec<String> {
    let mut words: BTreeSet<String> = BTreeSet::new();
    for (s, name) in sides.iter().zip(names) {
        let list = match flag {
            Some(f) => s.ds.flag_history(name, f),
            None => s.ds.history(name),
        };
        for (op, _) in &list {
            words.extend(
                op.value
                    .split(|c: char| !(c.is_ascii_alphanumeric() || "_-:/.+".contains(c)))
                    // Variable names start with a capital or `_` by convention; a lowercase
                    // path variable (`bindir`) is taken only as a whole `${...}`.
                    .filter(|w| {
                        w.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
                            || op.value.contains(&format!("${{{w}}}"))
                    })
                    .map(str::to_string),
            );
        }
    }
    words
        .into_iter()
        .filter(|w| !names.contains(w))
        .filter(|w| {
            let v: Vec<Option<String>> = sides
                .iter()
                .map(|s| value_of(&s.ds, w, None).text)
                .collect();
            v.iter().any(|x| *x != v[0])
        })
        .take(MAX_THROUGH)
        .collect()
}

/// The words `b` adds to and lacks from `a`, counted with repeats; `None` when there is
/// nothing to say beyond the two values (one word each).
pub(super) fn word_diff(a: &str, b: &str, full: bool) -> Option<String> {
    let count = |s: &str| {
        let mut m: BTreeMap<String, i64> = BTreeMap::new();
        for w in s.split_whitespace() {
            *m.entry(w.to_string()).or_default() += 1;
        }
        m
    };
    let (ca, cb) = (count(a), count(b));
    if ca.values().sum::<i64>() <= 1 && cb.values().sum::<i64>() <= 1 {
        return None;
    }
    let only_in = |x: &BTreeMap<String, i64>, y: &BTreeMap<String, i64>, verb: &str| {
        let mut out: Vec<&str> = Vec::new();
        for (w, n) in x {
            for _ in 0..(n - y.get(w).copied().unwrap_or(0)).max(0) {
                out.push(w);
            }
        }
        if out.is_empty() {
            return None;
        }
        let text = out.join(" ");
        Some(if full {
            format!("{verb} {text}")
        } else {
            format!(
                "{verb} {}",
                render::truncate_value(&text, var::MAX_FINAL_CHARS, None)
            )
        })
    };
    let d: Vec<String> = [only_in(&cb, &ca, "adds"), only_in(&ca, &cb, "lacks")]
        .into_iter()
        .flatten()
        .collect();
    if d.is_empty() {
        return Some("the same words, in another order or spacing".into());
    }
    Some(d.join("; "))
}

// ---- every variable ----

/// Whose statement it is: 0 the recipe's own files, 1 a class, 2 the configuration (which
/// has `.inc` files too, under `conf/`).
const RECIPE: u8 = 0;
const CLASS: u8 = 1;
const CONFIGURATION: u8 = 2;

fn tier(loc: &str, kinds: &HashMap<(String, PathBuf), FileKind>) -> u8 {
    let Ok(l) = loc.parse::<Loc>() else {
        return CONFIGURATION;
    };
    if l.path.starts_with("conf") {
        return CONFIGURATION;
    }
    match kinds.get(&(l.layer, l.path)) {
        Some(FileKind::Recipe | FileKind::Append | FileKind::Include) => RECIPE,
        Some(FileKind::Class) => CLASS,
        _ => CONFIGURATION,
    }
}

fn whole(sides: &[Side], for_recipe: bool) -> Table {
    let mut header = vec!["variable", "loc"];
    header.extend(sides.iter().map(|s| s.label.as_str()));
    let mut t = Table::new(&header);
    let names: BTreeSet<String> = sides
        .iter()
        .flat_map(|s| s.ds.names())
        // BitBake's internal names of anonymous functions, which hold the file's path.
        .filter(|n| !n.starts_with("__anon_"))
        // Variants for another recipe or tune: they say nothing about this evaluation, and
        // what an active one does is in the base name's value.
        .filter(|n| !n.contains(":pn-") && !n.contains(":tune-"))
        .collect();
    let mut kinds: HashMap<(String, PathBuf), FileKind> = HashMap::new();
    for s in sides {
        for f in s.ds.files() {
            kinds.insert((f.loc.layer.clone(), f.loc.path.clone()), f.kind);
        }
    }
    let mut rows: Vec<(u8, Vec<String>)> = Vec::new();
    let mut listed: BTreeSet<&str> = BTreeSet::new();
    let (mut derived, mut unsure, mut config) = (0usize, 0usize, 0usize);
    // Sorted, so `X` comes before its variants `X:o`.
    for name in &names {
        // A variant of a variable already listed adds nothing to its row.
        if let Some((base, _)) = name.split_once(':')
            && listed.contains(base)
        {
            continue;
        }
        let values: Vec<Shown> = sides.iter().map(|s| value_of(&s.ds, name, None)).collect();
        if values.iter().all(|v| v.text == values[0].text) {
            unsure += usize::from(values.iter().any(|v| v.uncertain));
            continue;
        }
        let per_side = vec![name.clone(); sides.len()];
        let merged = merged_ops(sides, &per_side, None);
        // Its own operations: a status that differs, or (an immediate `:=`, a class
        // extension) a statement that gives another text.
        // Of several, the one nearest the recipe.
        let own = merged
            .iter()
            .filter(|(_, st)| st.iter().any(|s| *s != st[0]))
            .map(|(cells, _)| (tier(&cells[2], &kinds), cells[2].clone()))
            .min_by_key(|(tier, _)| *tier)
            .or_else(|| {
                let raw: Vec<Option<String>> = sides.iter().map(|s| s.ds.raw(name)).collect();
                raw.iter().any(|r| *r != raw[0]).then(|| {
                    merged.last().map_or_else(
                        || (CONFIGURATION, "-".to_string()),
                        |(c, _)| (tier(&c[2], &kinds), c[2].clone()),
                    )
                })
            });
        let Some((at, loc)) = own else {
            derived += 1;
            continue;
        };
        listed.insert(name.as_str());
        if for_recipe && at == CONFIGURATION {
            config += 1;
            continue;
        }
        let mut row = vec![name.clone(), loc];
        row.extend(cells(&values));
        rows.push((at, row));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1[0].cmp(&b.1[0])));
    for (_, r) in &rows {
        t.row(&r.iter().map(String::as_str).collect::<Vec<_>>());
    }
    t.note(&format!(
        "note: {} of {} variables set differently{}; loc is the first statement whose effect differs, name=<variable> shows every one",
        rows.len(),
        names.len(),
        if for_recipe {
            " by the recipe's files or its classes"
        } else {
            ""
        }
    ));
    if config > 0 {
        t.note(&format!(
            "note: {config} more set differently by the configuration alone (machine, distro, layer confs), the same for every recipe: omit recipe to list them"
        ));
    }
    if derived > 0 {
        t.note(&format!(
            "note: {derived} more {} only through the variables they reference",
            if derived == 1 { "differs" } else { "differ" }
        ));
    }
    if unsure > 0 {
        t.note(&format!(
            "note: {unsure} more {} uncertain in some configuration (python not evaluated or an unresolved name), though the text is the same: BitBake's values may differ",
            if unsure == 1 { "is" } else { "are" }
        ));
    }
    t
}

/// The value cells of a row. Where the first value is too long to show whole, the others
/// give the words they add and lack instead: cut, they would all look the same.
fn cells(values: &[Shown]) -> Vec<String> {
    let whole = |v: &Shown| v.text.as_ref().map(|x| format!("\"{x}\""));
    let first = &values[0];
    let long = !first.function && whole(first).is_some_and(|x| render::snippet(&x) != x);
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            if i > 0
                && long
                && !v.function
                && let (Some(a), Some(b)) = (&first.text, &v.text)
            {
                let d = if a == b {
                    Some("(the same)".to_string())
                } else {
                    word_diff(a, b, false)
                };
                if let Some(d) = d {
                    let d = render::truncate_value(&d, MAX_CELL_CHARS, None);
                    return if v.uncertain {
                        format!("{d} (uncertain)")
                    } else {
                        d
                    };
                }
            }
            cell(v)
        })
        .collect()
}

fn cell(v: &Shown) -> String {
    let text = match &v.text {
        None => return "(not set)".into(),
        Some(x) if v.function => {
            let n = x.lines().count();
            format!("function, {n} piece{}", if n == 1 { "" } else { "s" })
        }
        Some(x) => render::snippet(&format!("\"{x}\"")),
    };
    if v.uncertain {
        format!("{text} (uncertain)")
    } else {
        text
    }
}

// ---- notes ----

/// What each configuration is, the recipe file each chose when they differ, and the notes
/// of the evaluations (a skipped recipe, the multiconfig).
fn config_notes(t: &mut Table, sides: &[Side]) {
    let what: Vec<String> = sides
        .iter()
        .map(|s| {
            let v = |n: &str| {
                s.ds.value(n)
                    .map(|v| v.text)
                    .filter(|x| !x.is_empty())
                    .unwrap_or_else(|| "(not set)".into())
            };
            format!(
                "{}: MACHINE={} DISTRO={}",
                s.label,
                v("MACHINE"),
                v("DISTRO")
            )
        })
        .collect();
    t.note(&format!("note: {}", what.join("; ")));
    let files: Vec<Option<&Loc>> = sides
        .iter()
        .map(|s| s.ds.replay().recipe.as_ref())
        .collect();
    if files.iter().any(|f| *f != files[0]) {
        let list: Vec<String> = sides
            .iter()
            .zip(&files)
            .map(|(s, f)| {
                format!(
                    "{}: {}",
                    s.label,
                    f.map_or_else(
                        || "none".to_string(),
                        |l| format!("{}:{}", l.layer, l.path.display())
                    )
                )
            })
            .collect();
        t.note(&format!(
            "note: the configurations choose different recipe files: {}",
            list.join("; ")
        ));
    }
    let notes = sides
        .iter()
        .map(|s| s.ds.replay().target_notes.clone())
        .collect();
    merge_notes(t, sides, notes);
}

/// Adds the notes of each evaluation: one common to all once, the others with the
/// configurations they are for.
fn merge_notes(t: &mut Table, sides: &[Side], notes: Vec<Vec<String>>) {
    let mut order: Vec<&String> = Vec::new();
    for n in notes.iter().flatten() {
        if !order.contains(&n) {
            order.push(n);
        }
    }
    for n in order {
        let who: Vec<&str> = sides
            .iter()
            .zip(&notes)
            .filter(|(_, v)| v.contains(n))
            .map(|(s, _)| s.label.as_str())
            .collect();
        if who.len() == sides.len() {
            t.note(n);
        } else {
            t.note(&format!("[{}] {n}", who.join(", ")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(machines: &[&str], distros: &[&str], mcs: &[&str]) -> Args {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect();
        Args {
            machines: v(machines),
            distros: v(distros),
            mcs: v(mcs),
            ..Args::default()
        }
    }

    fn labels(a: &Args) -> Vec<String> {
        configurations(a).unwrap().iter().map(label).collect()
    }

    #[test]
    fn one_configuration_is_compared_with_the_default() {
        assert_eq!(labels(&args(&["b"], &[], &[])), ["default", "b"]);
        assert_eq!(labels(&args(&[], &["d"], &[])), ["default", "d"]);
        assert_eq!(labels(&args(&[], &[], &["m"])), ["default", "mc:m"]);
    }

    #[test]
    fn machines_and_distros_are_combined_and_kept_once() {
        assert_eq!(labels(&args(&["a", "b", "a"], &[], &[])), ["a", "b"]);
        assert_eq!(
            labels(&args(&["a", "b"], &["x", "y"], &[])),
            ["a/x", "a/y", "b/x", "b/y"]
        );
        assert_eq!(labels(&args(&["a"], &[], &["m"])), ["a", "mc:m"]);
        assert_eq!(
            labels(&args(&[], &[], &["m", "n"])),
            ["default", "mc:m", "mc:n"]
        );
    }

    #[test]
    fn nothing_or_too_much_is_an_error() {
        assert!(configurations(&args(&[], &[" "], &[])).is_err());
        let many: Vec<String> = (0..MAX_CONFIGS + 1).map(|i| format!("m{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(configurations(&args(&many, &[], &[])).is_err());
    }

    #[test]
    fn words_added_and_removed() {
        assert_eq!(
            word_diff("a b b", "b c", false).unwrap(),
            "adds c; lacks a b"
        );
        assert_eq!(
            word_diff("a b", "b  a", false).unwrap(),
            "the same words, in another order or spacing"
        );
        assert_eq!(word_diff("a", "b", false), None);
    }
}
