//! `show=update`: what moving layers to other git revisions does to an image.
//!
//! The workspace is evaluated as it is (or at `OLD`) and with the layers at `NEW`, the changed
//! side in a [`Shadow`]; nothing is checked out or fetched. A layer's whole repository moves, as
//! a checkout would. On both sides [`super::preview`] gives the packages of the image, and
//! `DEPENDS` the recipes that are only built for it. Each of those recipes is evaluated on both
//! sides and compared by version, source revision, licence, `PACKAGECONFIG`, the CVEs its patches
//! and `CVE_STATUS` deal with, and the files it is made of.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::preview::{self, Place, Planner, list};
use super::{Args, LIMIT, because};
use crate::bitbake::cve::{self, CveRules};
use crate::diff::validate_revision;
use crate::error::{Error, Result};
use crate::eval::{self, DataStore, Target, supply};
use crate::gitcmd;
use crate::handles::HandleKind;
use crate::index::{Index, query};
use crate::lint::Severity;
use crate::lint::rules::org_layer_conf::{self, LayerCheck};
use crate::mcp::tools::{impact, recipe};
use crate::mcp::{Ctx, progress};
use crate::render::Table;
use crate::shadow::{Edits, Shadow};
use crate::types::{FileKind, LineSpan};
use crate::workspace::{Layer, Workspace};

/// One repository that moves.
struct Move<'a> {
    /// Its directory's name.
    name: String,
    root: PathBuf,
    layers: Vec<&'a Layer>,
    /// The given revisions; `None`: the working tree.
    old: Option<String>,
    new: String,
}

/// How [`Facts::cves`] says that a patch of the recipe fixes a CVE.
const PATCHED: &str = "patched";

/// What is compared of a recipe.
#[derive(Debug, Clone, Default)]
struct Facts {
    bpn: String,
    version: String,
    revision: String,
    license: String,
    options: BTreeSet<String>,
    /// CVE id to how the recipe deals with it.
    cves: BTreeMap<String, String>,
    /// Its files, without classes and configuration, and the files and directories of its
    /// layers that `SRC_URI` names.
    files: BTreeSet<(String, PathBuf)>,
    file: String,
    skip: Option<String>,
}

/// One side of the comparison.
struct Side<'a> {
    ws: &'a Workspace,
    index: &'a Index,
    shadow: Option<&'a Shadow>,
}

impl Side<'_> {
    fn image(&self, image: &str) -> Result<DataStore> {
        let (row, _, v) = recipe::resolve_selected_variant(self.index, self.ws, image, None)?;
        let target = Target {
            recipe: Some(recipe::eval_label(&row, v.as_ref())),
            ..Target::default()
        };
        eval::evaluate(self.index, self.ws, &target)
    }

    fn real(&self, text: &str) -> String {
        self.shadow
            .map_or_else(|| text.to_string(), |s| s.real(text))
    }
}

/// How much a row matters, the first first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Package,
    Recipe,
    BuildOnly,
}

struct Row {
    part: Part,
    cells: [String; 4],
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    ctx: &Ctx,
    index: &Index,
    ds: &DataStore,
    image: &str,
    args: &Args,
    dir: Option<PathBuf>,
    full: bool,
    notes: &mut Vec<String>,
) -> Result<Table> {
    let ws = &ctx.workspace;
    if args
        .package
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty())
    {
        return Err(Error::Invalid {
            msg: "show=update takes no package; show=preview says why a package is in the image"
                .into(),
        });
    }
    let moves = moves(ws, &args.update)?;
    let (mut old, mut new) = (Edits::new(), Edits::new());
    for m in &moves {
        history(m, notes)?;
        for l in &m.layers {
            if let Some(o) = &m.old {
                impact::tracked_at(&l.root, &commit(m, o)?, &mut old)?;
            }
            impact::tracked_at(&l.root, &commit(m, &m.new)?, &mut new)?;
        }
    }
    progress::of(1, 6, "update: the layers as they are");
    let shadow = |edits: &Edits| -> Result<Option<Shadow>> {
        (!edits.is_empty())
            .then(|| Shadow::new(&ctx.config, ws, edits))
            .transpose()
    };
    let before = shadow(&old)?;
    progress::of(2, 6, "update: the layers at the new revision");
    let after = shadow(&new)?;
    fn side<'a>(ws: &'a Workspace, index: &'a Index, s: &'a Option<Shadow>) -> Side<'a> {
        match s {
            Some(s) => Side {
                ws: &s.ws,
                index: &s.index,
                shadow: Some(s),
            },
            None => Side {
                ws,
                index,
                shadow: None,
            },
        }
    }
    let before = side(ws, index, &before);
    let after = side(ws, index, &after);

    for s in [&before, &after] {
        known_format(s)?;
    }
    let mut stops = Vec::new();
    layers_fit(&before, &after, &mut stops);
    appends_fit(&before, &after, &mut stops)?;

    let confine = |p: &Path| ws.confine(p);
    let on = |s: &Side<'_>| -> Result<DataStore> {
        if s.shadow.is_none() {
            return Ok(ds.clone());
        }
        s.image(image)
    };
    progress::of(3, 6, "update: the image as it is");
    let a = preview::plan(
        Place {
            ws: before.ws,
            index: before.index,
            data: dir.as_deref(),
            confine: &confine,
        },
        &on(&before)?,
        &args.add,
        &mut Vec::new(),
    )?;
    progress::of(4, 6, "update: the image after it");
    let after_image = match on(&after) {
        Ok(ds) => ds,
        Err(e) => {
            return Err(Error::Invalid {
                msg: format!("{image} cannot be evaluated with the new revisions: {e}"),
            });
        }
    };
    let mut plan_notes = Vec::new();
    let b = preview::plan(
        Place {
            ws: after.ws,
            index: after.index,
            data: dir.as_deref(),
            confine: &confine,
        },
        &after_image,
        &args.add,
        &mut plan_notes,
    )?;
    for (name, by) in b
        .nothing
        .iter()
        .filter(|(n, _)| !a.nothing.contains_key(*n))
    {
        stops.push(format!(
            "would stop the build: nothing provides {name}, which {by} needs"
        ));
    }

    progress::of(5, 6, "update: the recipes");
    let in_image = |p: &Planner<'_>| -> BTreeSet<String> {
        p.plan
            .values()
            .filter(|p| !p.perhaps)
            .map(|p| p.pn.clone())
            .collect()
    };
    let (pa, pb) = (in_image(&a), in_image(&b));
    let ((ca, was_missing), (cb, missing)) = (closure(&a, &pa), closure(&b, &pb));
    for (name, by) in missing
        .iter()
        .filter(|(n, _)| !was_missing.contains_key(*n))
    {
        stops.push(format!(
            "would stop the build: nothing provides {name}, which {by} has in DEPENDS"
        ));
    }
    // A recipe that is skipped on one side is in the closure of the other only.
    let all: BTreeSet<String> = ca.union(&cb).cloned().collect();
    let (fa, _) = facts(&before, &all)?;
    let (fb, failed) = facts(&after, &all)?;

    let mut rows: Vec<Row> = Vec::new();
    packages(&a, &b, &mut rows);
    let mut only_files: BTreeSet<String> = BTreeSet::new();
    let changed_files = changed(ws, &old, &new);
    let mut told: BTreeSet<(String, &str, String)> = BTreeSet::new();
    let mut fixed: BTreeSet<String> = BTreeSet::new();
    for shipped in [true, false] {
        for pn in all
            .iter()
            .filter(|pn| (pa.contains(*pn) || pb.contains(*pn)) == shipped)
        {
            let (Some(x), Some(y)) = (fa.get(pn), fb.get(pn)) else {
                continue;
            };
            if let (None, Some(why)) = (&x.skip, &y.skip) {
                stops.push(format!("BitBake would skip {pn}: {why}"));
            }
            if !ca.contains(pn) || !cb.contains(pn) {
                continue;
            }
            let mut changes = compare(x, y);
            if !shipped {
                // What does not reach the device is told by version.
                changes.retain(|(what, _)| matches!(*what, "version" | "source" | "cve"));
            }
            fixed.extend(
                y.cves
                    .iter()
                    .filter(|(id, how)| *how == PATCHED && x.cves.get(*id) != Some(*how))
                    .map(|(id, _)| id.clone()),
            );
            if changes.is_empty()
                && shipped
                && x.files.union(&y.files).any(|f| {
                    changed_files
                        .range(f.clone()..)
                        .next()
                        .is_some_and(|c| c.0 == f.0 && c.1.starts_with(&f.1))
                })
            {
                only_files.insert(pn.clone());
            }
            for (what, detail) in changes {
                // `zlib-native` mostly has the news of `zlib`.
                if !told.insert((y.bpn.clone(), what, detail.clone())) && !shipped {
                    continue;
                }
                rows.push(Row {
                    part: if shipped {
                        Part::Recipe
                    } else {
                        Part::BuildOnly
                    },
                    cells: [
                        if shipped { pn.clone() } else { y.bpn.clone() },
                        what.into(),
                        detail,
                        y.file.clone(),
                    ],
                });
            }
        }
    }
    let shared = changed_files
        .iter()
        .filter(|(_, p)| {
            matches!(
                FileKind::from_path(p),
                Some(FileKind::Class | FileKind::Conf)
            )
        })
        .count();
    if shared > 0 {
        notes.push(format!(
            "note: {shared} classes and configuration files change too; what they change is only shown as far as the columns go"
        ));
    }
    if !failed.is_empty() {
        notes.push(format!(
            "warning: not compared, because they could not be evaluated after the update: {}",
            list(&failed)
        ));
    }
    for (what, from, to) in [
        ("recipes the build needs after it and not before", &cb, &ca),
        ("recipes the build needs no more", &ca, &cb),
    ] {
        let names: Vec<String> = from
            .difference(to)
            .filter(|pn| !pa.contains(*pn) && !pb.contains(*pn))
            .cloned()
            .collect();
        if !names.is_empty() {
            notes.push(format!("note: {what}: {}", list(&names)));
        }
    }
    retargeted(&before, &after, &pb, &mut rows)?;
    rows.sort_by(|a, b| (a.part, &a.cells[0]).cmp(&(b.part, &b.cells[0])));

    table(
        ctx,
        image,
        &a,
        &b,
        rows,
        &stops,
        &only_files,
        &fixed,
        full,
        &moves,
        notes,
    )
}

/// The repositories `layer=REV` names, each once.
fn moves<'a>(ws: &'a Workspace, given: &[String]) -> Result<Vec<Move<'a>>> {
    let bad = |g: &str, why: &str| Error::Invalid {
        msg: format!("update {g:?}: {why}; give layer=REV or layer=OLD..NEW"),
    };
    if given.is_empty() {
        return Err(Error::Invalid {
            msg: "show=update needs update: layer=REV, for each layer that moves".into(),
        });
    }
    let top = |l: &Layer| {
        gitcmd::git_text(&l.root, &["rev-parse", "--show-toplevel"])
            .map(|t| PathBuf::from(t.trim_end_matches('\n')))
    };
    let mut out: Vec<Move<'a>> = Vec::new();
    for g in given {
        let (name, revs) = g.trim().split_once('=').ok_or_else(|| bad(g, "no `=`"))?;
        let (old, new) = match revs.split_once("..") {
            Some((o, n)) => (Some(o.to_string()), n),
            None => (None, revs),
        };
        for r in old.iter().map(String::as_str).chain([new]) {
            if r.is_empty() {
                return Err(bad(g, "a revision is missing"));
            }
            validate_revision(r)?;
        }
        let named = |l: &Layer| {
            l.name == name
                || top(l)
                    .is_some_and(|t| t.file_name().is_some_and(|n| n.to_string_lossy() == name))
        };
        let layer = ws
            .layers
            .iter()
            .find(|l| named(l))
            .ok_or_else(|| Error::NotFound {
                what: format!("layer or layer repository {name}; list layers with the layers tool"),
            })?;
        let root = top(layer).ok_or_else(|| bad(g, "the layer is in no git repository"))?;
        if out.iter().any(|m| m.root == root) {
            return Err(bad(g, "its repository is named twice"));
        }
        out.push(Move {
            name: root
                .file_name()
                .map_or_else(|| name.to_string(), |n| n.to_string_lossy().into_owned()),
            layers: ws
                .layers
                .iter()
                .filter(|l| top(l).is_some_and(|t| t == root))
                .collect(),
            root,
            old,
            new: new.to_string(),
        });
    }
    Ok(out)
}

fn commit(m: &Move<'_>, rev: &str) -> Result<String> {
    impact::commit_of(&m.root, rev).ok_or_else(|| Error::Invalid {
        msg: format!(
            "revision {rev:?} is no commit in the repository {} (nothing is fetched: run git fetch there first)",
            m.name
        ),
    })
}

/// How far the repository moves, and what of it would be lost.
fn history(m: &Move<'_>, notes: &mut Vec<String>) -> Result<()> {
    let old = commit(m, m.old.as_deref().unwrap_or("HEAD"))?;
    let new = commit(m, &m.new)?;
    let count = |range: String| -> Option<usize> {
        gitcmd::git_text(&m.root, &["rev-list", "--count", &range])?
            .trim()
            .parse()
            .ok()
    };
    let short = |c: &str| c.chars().take(10).collect::<String>();
    let ahead = count(format!("{old}..{new}")).unwrap_or(0);
    let lost = count(format!("{new}..{old}")).unwrap_or(0);
    let names: Vec<String> = m.layers.iter().map(|l| l.name.clone()).collect();
    notes.push(format!(
        "note: {} {} -> {}{}: {ahead} new commits; its layers here: {}",
        m.name,
        short(&old),
        short(&new),
        if new.starts_with(&m.new) {
            String::new()
        } else {
            format!(" ({})", m.new)
        },
        list(&names)
    ));
    if lost > 0 {
        notes.push(format!(
            "note: {lost} commits of {} are not in {}: what they do is not in the result",
            m.name, m.new
        ));
    }
    if m.old.is_none() {
        let dirty = gitcmd::git_text(&m.root, &["status", "--porcelain", "--untracked-files=no"])
            .is_some_and(|t| !t.trim().is_empty());
        if dirty {
            notes.push(format!(
                "note: {} has uncommitted changes: they count before the update, not after it",
                m.name
            ));
        }
    }
    Ok(())
}

/// Refuses layers in the format BitBake has since the end of October 2026: `LAYERNAME` names the
/// layer, and BitBake itself sets `BBPATH` and `BBFILES`. sous-chef does not read it yet, and
/// would find no recipes.
fn known_format(s: &Side<'_>) -> Result<()> {
    for l in s.ws.layers.iter().filter(|l| l.collections.is_empty()) {
        let text = fs::read_to_string(s.ws.confine(&l.root.join("conf/layer.conf"))?)?;
        if text.lines().any(|line| line.starts_with("LAYERNAME")) {
            return Err(Error::Invalid {
                msg: format!(
                    "layer {} has the new layer.conf format there (LAYERNAME instead of \
                     BBFILE_COLLECTIONS, BBPATH and BBFILES), which sous-chef cannot read yet; \
                     give a revision before that change",
                    l.name
                ),
            });
        }
    }
    Ok(())
}

/// New errors of `LAYERSERIES_COMPAT` and `LAYERDEPENDS`, layers that are gone, and the BitBake
/// the new metadata asks for.
fn layers_fit(before: &Side<'_>, after: &Side<'_>, stops: &mut Vec<String>) {
    let mut unfit: Vec<String> = Vec::new();
    for l in &before.ws.layers {
        if after.ws.layer(&l.name).is_none() {
            stops.push(format!(
                "would stop the build: layer {} is not there any more, but bblayers.conf names it",
                l.name
            ));
            continue;
        }
        let was = org_layer_conf::layer_problems(before.ws, before.index, &l.name);
        for p in org_layer_conf::layer_problems(after.ws, after.index, &l.name) {
            if p.severity != Severity::Error || was.iter().any(|w| w.check == p.check) {
                continue;
            }
            match p.check {
                LayerCheck::CompatNotCore => unfit.push(l.name.clone()),
                _ if matches!(p.check.group(), "collections" | "compat" | "depends") => {
                    stops.push(format!(
                        "would stop the build: layer {}: {}",
                        l.name,
                        after.real(&p.message)
                    ));
                }
                _ => {}
            }
        }
    }
    if !unfit.is_empty() {
        stops.push(format!(
            "would stop the build: the core layer is then for {}, which LAYERSERIES_COMPAT of these layers does not name: {}; they need an update too",
            org_layer_conf::core_names(after.ws).join(" "),
            list(&unfit)
        ));
    }
    let min = |s: &Side<'_>| {
        eval::evaluate(s.index, s.ws, &Target::default())
            .ok()
            .and_then(|ds| super::certain(&ds, "BB_MIN_VERSION"))
    };
    if let (a, Some(b)) = (min(before), min(after))
        && a.as_deref() != Some(b.as_str())
    {
        stops.push(format!(
            "the new metadata needs BitBake {b} or later (BB_MIN_VERSION, now {})",
            a.as_deref().unwrap_or("not set")
        ));
    }
}

/// bbappends that match no recipe after the update and did before.
fn appends_fit(before: &Side<'_>, after: &Side<'_>, stops: &mut Vec<String>) -> Result<()> {
    let orphans = |s: &Side<'_>| -> Result<BTreeSet<(String, PathBuf)>> {
        Ok(query::orphan_appends(s.index)?
            .into_iter()
            .map(|f| (f.layer, f.path))
            .collect())
    };
    let was = orphans(before)?;
    for (layer, path) in orphans(after)? {
        if !was.contains(&(layer.clone(), path.clone())) {
            stops.push(format!(
                "would stop the build: {layer}:{} matches no recipe any more",
                path.display()
            ));
        }
    }
    Ok(())
}

/// The recipe files each bbappend applies to.
type Targets = BTreeMap<(String, PathBuf), BTreeSet<String>>;

fn append_targets(s: &Side<'_>, pn: &str) -> Result<Targets> {
    let mut out = Targets::new();
    for r in query::find_recipes(s.index, pn)? {
        for f in query::appends_for(s.index, r.file.id)? {
            let name = r
                .file
                .path
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.entry((f.layer, f.path)).or_default().insert(name);
        }
    }
    Ok(out)
}

/// bbappends of other layers that now apply to another version of a recipe of the image.
fn retargeted(
    before: &Side<'_>,
    after: &Side<'_>,
    recipes: &BTreeSet<String>,
    rows: &mut Vec<Row>,
) -> Result<()> {
    for pn in recipes {
        let (a, b) = (append_targets(before, pn)?, append_targets(after, pn)?);
        for (file, to) in &b {
            let Some(from) = a.get(file).filter(|from| *from != to) else {
                continue;
            };
            let text = |s: &BTreeSet<String>| s.iter().cloned().collect::<Vec<_>>().join(", ");
            rows.push(Row {
                part: Part::Recipe,
                cells: [
                    pn.clone(),
                    "bbappend".into(),
                    format!("applies to {} -> {}", text(from), text(to)),
                    format!("{}:{}", file.0, file.1.display()),
                ],
            });
        }
    }
    Ok(())
}

/// The image's recipes and what they need to be built.
fn closure(
    p: &Planner<'_>,
    start: &BTreeSet<String>,
) -> (BTreeSet<String>, BTreeMap<String, String>) {
    p.supply.build_closure(start.iter().cloned(), |name, by| {
        p.config
            .value(&format!("PREFERRED_PROVIDER_{name}"))
            .map(|v| v.text.trim().to_string())
            .filter(|v| by.contains(v))
            .or_else(|| by.iter().find(|p| *p == name).or(by.first()).cloned())
    })
}

/// The facts of each recipe, worked out on several threads,
/// and the recipes that are there but cannot be evaluated.
fn facts(s: &Side<'_>, names: &BTreeSet<String>) -> Result<(BTreeMap<String, Facts>, Vec<String>)> {
    let names: Vec<&String> = names.iter().collect();
    let rules = CveRules::for_release(s.ws.release.release);
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 16)
        .min(names.len().max(1));
    let (ws, path) = (s.ws, s.index.path());
    type Found = Vec<(String, Option<Facts>)>;
    let parts: Vec<Result<Found>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let index = Index::open_read_only(path, Duration::from_secs(5))?;
                    let mut out = Vec::new();
                    while let Some(pn) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let Ok((row, _, v)) =
                            recipe::resolve_selected_variant(&index, ws, pn, None)
                        else {
                            continue;
                        };
                        let target = Target {
                            recipe: Some(recipe::eval_label(&row, v.as_ref())),
                            ..Target::default()
                        };
                        let found = eval::evaluate(&index, ws, &target)
                            .ok()
                            .map(|ds| of(ws, &ds, recipe::file_label(&row.file), rules));
                        out.push((pn.to_string(), found));
                    }
                    Ok(out)
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|w| {
                w.join().unwrap_or_else(|_| {
                    Err(Error::Invalid {
                        msg: "evaluating the recipes failed".into(),
                    })
                })
            })
            .collect()
    });
    let (mut out, mut failed) = (BTreeMap::new(), Vec::new());
    for p in parts {
        for (pn, f) in p? {
            match f {
                Some(f) => {
                    out.insert(pn, f);
                }
                None => failed.push(pn),
            }
        }
    }
    failed.sort();
    Ok((out, failed))
}

fn of(ws: &Workspace, ds: &DataStore, file: String, rules: CveRules) -> Facts {
    let text = |name: &str| ds.value(name).map(|v| v.text.trim().to_string());
    let one = |name: &str| text(name).unwrap_or_default();
    let mut cves: BTreeMap<String, String> = BTreeMap::new();
    if rules.status {
        for id in ds.flag_names("CVE_STATUS") {
            if let Some(v) = ds.flag("CVE_STATUS", &id).filter(|_| cve::is_cve_id(&id)) {
                let how = if v.unevaluated_python {
                    "depends on python, not evaluated".into()
                } else {
                    cve::decode_status(&v.text, rules).detail
                };
                cves.insert(id, how);
            }
        }
    }
    let mut files: BTreeSet<(String, PathBuf)> = ds
        .files()
        .iter()
        .filter(|f| {
            matches!(
                FileKind::from_path(&f.loc.path),
                Some(FileKind::Recipe | FileKind::Include | FileKind::Append)
            )
        })
        .map(|f| (f.loc.layer.clone(), f.loc.path.clone()))
        .collect();
    for f in recipe::source_files(ws, ds).0 {
        if let Some(l) = f
            .found
            .as_ref()
            .and_then(|p| ws.loc_for(p, LineSpan::line(1)))
        {
            files.insert((l.layer, l.path));
        }
        if !f.patch {
            continue;
        }
        let mut ids: Vec<String> = cve::cve_from_filename(&f.path, rules).into_iter().collect();
        if let Some(text) = f
            .found
            .and_then(|p| ws.confine(&p).ok())
            .and_then(|p| fs::read(p).ok())
        {
            ids.extend(cve::cves_from_patch_text(
                &String::from_utf8_lossy(&text),
                rules,
            ));
        }
        for id in ids {
            cves.insert(id, PATCHED.into());
        }
    }
    let mut revision: Vec<String> = ds
        .names()
        .into_iter()
        .filter(|n| n == "SRCREV" || (n.starts_with("SRCREV_") && !n.contains(':')))
        .filter(|n| n != "SRCREV_FORMAT")
        .filter_map(|n| text(&n))
        .filter(|t| !t.is_empty() && !t.contains("${"))
        .collect();
    revision.dedup();
    Facts {
        bpn: text("BPN").unwrap_or_else(|| one("PN")),
        version: one("PV"),
        revision: revision.join(" "),
        license: one("LICENSE"),
        options: one("PACKAGECONFIG")
            .split_whitespace()
            .filter(|w| !w.contains("${"))
            .map(str::to_string)
            .collect(),
        cves,
        files,
        file,
        skip: supply::skip_reason(ds),
    }
}

fn compare(a: &Facts, b: &Facts) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let arrow = |a: &str, b: &str| format!("{a} -> {b}");
    if a.version != b.version {
        out.push(("version", arrow(&a.version, &b.version)));
    } else if a.revision != b.revision {
        out.push(("source", revisions(&a.revision, &b.revision)));
    }
    let (mut patched, mut judged) = (Vec::new(), Vec::new());
    for (id, how) in &b.cves {
        if a.cves.get(id) == Some(how) {
        } else if how == PATCHED {
            patched.push(id.clone());
        } else {
            judged.push(format!("{id} ({how})"));
        }
    }
    let dropped: Vec<String> = a
        .cves
        .iter()
        .filter(|(id, how)| *how == PATCHED && !b.cves.contains_key(*id))
        .map(|(id, _)| id.clone())
        .collect();
    if !patched.is_empty() {
        out.push(("cve", format!("patched: {}", patched.join(", "))));
    }
    if !judged.is_empty() {
        out.push(("cve", format!("status set: {}", list(&judged))));
    }
    if !dropped.is_empty() {
        let why = if a.version == b.version && a.revision == b.revision {
            "patch gone"
        } else {
            "patch gone with the new version"
        };
        out.push(("cve", format!("{why}: {}", list(&dropped))));
    }
    if license_terms(&a.license) != license_terms(&b.license) {
        out.push(("license", arrow(&a.license, &b.license)));
    }
    let diff: Vec<String> = b
        .options
        .difference(&a.options)
        .map(|o| format!("+{o}"))
        .chain(a.options.difference(&b.options).map(|o| format!("-{o}")))
        .collect();
    if !diff.is_empty() {
        out.push(("PACKAGECONFIG", diff.join(" ")));
    }
    out
}

/// A licence expression for comparing: `&` and `AND`, and `|` and `OR`, are the same, and the
/// order of terms that are only joined by `AND` says nothing.
fn license_terms(text: &str) -> Vec<String> {
    let text = text
        .replace('&', " AND ")
        .replace('|', " OR ")
        .replace('(', " ( ")
        .replace(')', " ) ");
    let words: Vec<String> = text.split_whitespace().map(str::to_string).collect();
    if words.iter().any(|w| matches!(w.as_str(), "OR" | "(" | ")")) {
        return words;
    }
    let mut terms: Vec<String> = words
        .split(|w| w == "AND")
        .map(|term| term.join(" "))
        .collect();
    terms.sort();
    terms.dedup();
    terms
}

/// Two lists of source revisions, shortened: the words that differ.
fn revisions(a: &str, b: &str) -> String {
    let (x, y): (BTreeSet<&str>, BTreeSet<&str>) = (a.split(' ').collect(), b.split(' ').collect());
    let short = |from: &BTreeSet<&str>, other: &BTreeSet<&str>| {
        from.difference(other)
            .map(|r| r.chars().take(10).collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
    };
    format!("{} -> {}", short(&x, &y), short(&y, &x))
}

/// The metadata files that differ between the sides.
fn changed(ws: &Workspace, old: &Edits, new: &Edits) -> BTreeSet<(String, PathBuf)> {
    old.keys()
        .chain(new.keys())
        .filter(|p| old.get(*p) != new.get(*p))
        .filter_map(|p| ws.loc_for(p, LineSpan::line(1)))
        .map(|l| (l.layer, l.path))
        .collect()
}

fn packages(a: &Planner<'_>, b: &Planner<'_>, rows: &mut Vec<Row>) {
    for (name, p) in &b.plan {
        if let Some(was) = a
            .plan
            .get(name)
            .filter(|o| !o.perhaps && !p.perhaps && o.pn != p.pn)
        {
            rows.push(Row {
                part: Part::Package,
                cells: [
                    p.pn.clone(),
                    "package moved".into(),
                    format!("{name}: was made by {}", was.pn),
                    "-".into(),
                ],
            });
        }
    }
    for (from, to, what) in [(b, a, "package added"), (a, b, "package removed")] {
        for (name, p) in from
            .plan
            .iter()
            .filter(|(n, p)| !p.perhaps && to.plan.get(*n).is_none_or(|o| o.perhaps))
        {
            let detail = if what == "package added" {
                format!("{name}: {}", because(&p.why))
            } else {
                name.clone()
            };
            rows.push(Row {
                part: Part::Package,
                cells: [p.pn.clone(), what.into(), detail, "-".into()],
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn table(
    ctx: &Ctx,
    image: &str,
    a: &Planner<'_>,
    b: &Planner<'_>,
    rows: Vec<Row>,
    stops: &[String],
    only_files: &BTreeSet<String>,
    fixed: &BTreeSet<String>,
    full: bool,
    moves: &[Move<'_>],
    notes: &mut Vec<String>,
) -> Result<Table> {
    let mut t = Table::new(&["recipe", "change", "detail", "loc"]);
    let shown = if full { rows.len() } else { LIMIT };
    let named = |part: Part| -> BTreeSet<&str> {
        rows.iter()
            .filter(|r| r.part == part)
            .map(|r| r.cells[0].as_str())
            .collect()
    };
    let (shipped, built) = (named(Part::Recipe), named(Part::BuildOnly));
    let built = built.difference(&shipped).count();
    let mut lines: Vec<[String; 4]> = Vec::new();
    for r in &rows {
        let mut c = r.cells.clone();
        if r.part == Part::BuildOnly {
            c[0] = format!("{} (build only)", c[0]);
        }
        lines.push(c);
    }
    for c in lines.iter().take(shown) {
        t.row(&[&c[0], &c[1], &c[2], &c[3]]);
    }
    if lines.len() > shown {
        let text: Vec<String> = lines.iter().map(|l| l.join("\t")).collect();
        let h = ctx.handles.put(
            HandleKind::Text,
            &format!("update of {image}"),
            text.join("\n").as_bytes(),
        )?;
        t.limited(lines.len() - shown, shown);
        notes.push(format!(
            "note: all {} rows are stored under {h}: slice handle={h}",
            lines.len()
        ));
    }
    let certain = |p: &Planner<'_>| p.plan.values().filter(|p| !p.perhaps).count();
    for s in stops.iter().take(LIMIT) {
        t.note(&format!("warning: {s}"));
    }
    if stops.len() > LIMIT {
        t.note(&format!("warning: and {} more", stops.len() - LIMIT));
    }
    t.note(&format!(
        "{image}: {} packages -> {}; {} of its recipes change, and {built} that are only used to build it; {} CVEs newly patched",
        certain(a),
        certain(b),
        shipped.len(),
        fixed.len()
    ));
    if !only_files.is_empty() {
        let all: Vec<String> = only_files.iter().cloned().collect();
        let first = &moves[0];
        notes.push(format!(
            "note: changed in other ways than shown here: {}; `impact` with layer={} base={} to={} lists every value",
            list(&all),
            first.layers.first().map_or("", |l| l.name.as_str()),
            first.old.as_deref().unwrap_or("HEAD"),
            first.new
        ));
    }
    notes.push("note: a CVE that a new version fixes is not listed as patched: the metadata does not say so".into());
    Ok(t)
}
