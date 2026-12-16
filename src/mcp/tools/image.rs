//! Tool `image`: what is in a built image, why a package is there, what changed since the
//! build before, and what the next build would install ([`preview`]). See docs/mcp-tools.md and bitbake-semantics.md ("Images").
//!
//! Reads what a build left and never builds: the image's manifest
//! (`${DEPLOY_DIR_IMAGE}/${IMAGE_LINK_NAME}.manifest`, one `<package> <arch> <version>` line
//! per installed package, runtime names), the package data of each package
//! (`bitbake::pkgdata`: `RDEPENDS` / `RRECOMMENDS` after `do_package`, `PKGSIZE`), and for
//! `changes` the buildhistory repository. The statements that ask for a package come from
//! the evaluated image recipe.
//!
//! The graph has an edge from an installed package to each installed package its `RDEPENDS`
//! or `RRECOMMENDS` name (by runtime name, or through `RPROVIDES`). Its roots are the words
//! of the variables OE-core's `image.bbclass` builds `PACKAGE_INSTALL` from. A package no
//! root reaches is reported as such, never explained: complementary packages (`dev-pkgs`),
//! locales and what the package manager chose among several providers leave no edge.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

mod preview;
mod recipes;
mod review;
mod update;

use super::{pkgdata as pkgdata_tool, recipe};
use crate::bitbake::logs;
use crate::bitbake::pkgdata::{Package, PkgData};
use crate::error::{Error, Result};
use crate::eval::{self, DataStore, OpStatus, Target};
use crate::gitcmd;
use crate::handles::HandleKind;
use crate::index::Index;
use crate::mcp::{Ctx, progress};
use crate::render::{self, Format, Table};

/// Rows shown before the rest goes under a handle.
const LIMIT: usize = 40;

/// Other ways a package is asked for, listed by `why`.
const MAX_ALSO: usize = 10;

/// How deep [`origin`] follows `${VAR}` references to the statement that holds a word.
const MAX_REFERENCES: usize = 8;

/// What to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Show {
    /// Installed packages, largest first, each with why it is there.
    #[default]
    Contents,
    /// Why `package` is installed: the chain from the image to it, and what only it brings.
    Why,
    /// Packages added, removed or resized between two builds (needs buildhistory).
    Changes,
    /// What a build would install now, against the last image if there is one. With `package`:
    /// why that one.
    Preview,
    /// What moving layers to other revisions (`update`) does to the image.
    Update,
    /// The licences of the packages; `package`: a pattern (`*GPL-3*`).
    Licenses,
    /// Patched, ignored and open CVEs by recipe; `package`: one CVE id.
    Cves,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct Args {
    /// Image recipe, e.g. `core-image-minimal`.
    pub image: String,
    /// Default `contents`; `why` if `package` is given.
    pub show: Option<Show>,
    /// For `why` and `preview`: a package name.
    pub package: Option<String>,
    /// For `preview`: packages to add to `IMAGE_INSTALL`, as a trial.
    #[serde(default)]
    pub add: Vec<String>,
    /// For `update`: `layer=REV`, or `layer=OLD..NEW` for an update already made. The
    /// layer's whole git repository moves; nothing is fetched.
    #[serde(default)]
    pub update: Vec<String>,
    /// For `changes`: buildhistory revision (default: the build before `to`).
    pub from: Option<String>,
    /// For `changes`: default the last build.
    pub to: Option<String>,
    /// Output budget in tokens (default 600).
    pub budget_tokens: Option<usize>,
    /// `text` (default) or `json`.
    pub format: Option<Format>,
}

pub async fn run(ctx: &Ctx, args: Args) -> Result<String> {
    let image = args.image.trim().to_string();
    logs::check_name("image", &image)?;
    let show = args.show.unwrap_or(if !args.update.is_empty() {
        Show::Update
    } else if !args.add.is_empty() {
        Show::Preview
    } else if args.package.as_deref().is_some_and(review::is_cve) {
        Show::Cves
    } else if args.package.is_some() {
        Show::Why
    } else {
        Show::Contents
    });
    let full = args.budget_tokens == Some(render::WHOLE);
    let mut index = ctx.index.lock().await;
    let report = index.refresh(&ctx.workspace)?;
    let (ds, recipe_file) = {
        let (row, _, variant) =
            recipe::resolve_selected_variant(&index, &ctx.workspace, &image, None)?;
        let target = Target {
            recipe: Some(recipe::eval_label(&row, variant.as_ref())),
            ..Target::default()
        };
        (
            eval::evaluate(&index, &ctx.workspace, &target)?,
            recipe::file_label(&row.file),
        )
    };
    let mut notes: Vec<String> = Vec::new();
    let mut t = if show == Show::Changes {
        changes(ctx, &ds, &image, &args, full, &mut notes)?
    } else if matches!(
        show,
        Show::Preview | Show::Update | Show::Licenses | Show::Cves
    ) {
        let value = ds.value("PKGDATA_DIR");
        let dir = pkgdata_tool::locate(ctx, certain(&ds, "MACHINE"), value, &mut notes).await?;
        if show == Show::Update {
            progress::blocking(|| {
                update::run(ctx, &index, &ds, &image, &args, dir, full, &mut notes)
            })?
        } else if show == Show::Licenses {
            progress::blocking(|| {
                review::licenses(ctx, &index, &ds, &image, &args, dir, full, &mut notes)
            })?
        } else if show == Show::Cves {
            progress::blocking(|| {
                review::cves(ctx, &index, &ds, &image, &args, dir, full, &mut notes)
            })?
        } else {
            preview::run(ctx, &index, &ds, &image, &args, dir, full, &mut notes)?
        }
    } else {
        let machine = certain(&ds, "MACHINE");
        let value = ds.value("PKGDATA_DIR");
        let dir = pkgdata_tool::locate(ctx, machine, value, &mut notes).await?;
        let manifest = manifest(ctx, &ds, &image)?;
        let confine = |p: &Path| ctx.workspace.confine(p);
        let Some(dir) = dir else {
            return Err(Error::NotFound {
                what: format!(
                    "package data for {image}: nothing has been packaged in this build directory; build the image first (sous-chef does not)"
                ),
            });
        };
        notes.insert(0, format!("note: packages from {}", manifest.shown));
        let built = Built::read(&PkgData::new(dir, &confine), &manifest.packages);
        let graph = Graph::new(&ds, &built);
        // image.bbclass's anonymous python may always change IMAGE_FEATURES: worth saying only
        // when something is left unexplained.
        let unexplained = match show {
            Show::Why => args
                .package
                .as_deref()
                .and_then(|p| built.resolve(p.trim()).first().copied())
                .is_some_and(|p| !graph.first.contains_key(p)),
            _ => built
                .packages
                .keys()
                .any(|p| !graph.first.contains_key(p.as_str())),
        };
        if graph.roots_uncertain && unexplained {
            notes.push("note: the image's variables are uncertain (python not evaluated or an unresolved name): a package may also be asked for by a statement not found here".into());
        }
        match show {
            Show::Why => why(ctx, &index, &built, &graph, &image, &args, &mut notes)?,
            _ => contents(ctx, &built, &graph, &image, &recipe_file, full, &mut notes)?,
        }
    };
    for n in &notes {
        t.note(n);
    }
    if let Some(line) = render::freshness_line(&report) {
        t.note(&line);
    }
    let budget = args
        .budget_tokens
        .unwrap_or(ctx.config.output.budget_tokens);
    Ok(t.render_as(args.format.unwrap_or_default(), budget))
}

/// A variable's value when it is certain and not empty.
pub(super) fn certain(ds: &DataStore, name: &str) -> Option<String> {
    ds.value(name)
        .filter(|v| !v.unevaluated_python && v.unresolved.is_empty())
        .map(|v| v.text.trim().to_string())
        .filter(|v| !v.is_empty())
}

// ---- the manifest ----

struct Manifest {
    /// Runtime name to version.
    packages: BTreeMap<String, String>,
    shown: String,
}

/// The file `<IMAGE_LINK_NAME><ending>` a build left in `DEPLOY_DIR_IMAGE`, and where it was
/// looked for. The link name mostly depends on python that is not run, so without it: the newest
/// `<image>-<machine>*<ending>` whose middle part `fits`.
fn deployed(
    ctx: &Ctx,
    ds: &DataStore,
    image: &str,
    ending: &str,
    fits: &dyn Fn(&str) -> bool,
) -> (Option<PathBuf>, Vec<String>) {
    let mut tried = Vec::new();
    if let (Some(dir), Some(link)) = (
        certain(ds, "DEPLOY_DIR_IMAGE"),
        certain(ds, "IMAGE_LINK_NAME"),
    ) {
        let p = PathBuf::from(dir).join(format!("{link}{ending}"));
        tried.push(p.display().to_string());
        if p.is_file() {
            return (Some(p), tried);
        }
    }
    let (Some(build), Some(machine)) = (&ctx.workspace.build_dir, certain(ds, "MACHINE")) else {
        return (None, tried);
    };
    let stem = format!("{image}-{machine}");
    tried.push(format!(
        "{}/tmp*/deploy/images/{machine}/{stem}*{ending}",
        build.display()
    ));
    let mut hits: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for tmp in std::fs::read_dir(build).into_iter().flatten().flatten() {
        if !tmp.file_name().to_string_lossy().starts_with("tmp") {
            continue;
        }
        let dir = tmp.path().join("deploy/images").join(&machine);
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let ours = name
                .strip_prefix(&stem)
                .and_then(|r| r.strip_suffix(ending))
                .is_some_and(|r| (r.is_empty() || r.starts_with(['.', '-'])) && fits(r));
            if ours
                && let Ok(m) = std::fs::metadata(e.path())
                && let Ok(at) = m.modified()
            {
                hits.push((at, e.path()));
            }
        }
    }
    hits.sort();
    (hits.pop().map(|(_, p)| p), tried)
}

/// The image's manifest: where the evaluated recipe says it is deployed, else the newest
/// `<image>-<machine>*.manifest` under the build directory's `tmp*/deploy/images/<machine>`.
fn manifest(ctx: &Ctx, ds: &DataStore, image: &str) -> Result<Manifest> {
    let (found, tried) = deployed(ctx, ds, image, ".manifest", &|_| true);
    let Some(path) = found else {
        return Err(Error::NotFound {
            what: format!(
                "a manifest of {image} (looked for {}): do_rootfs writes it, so build the image first (sous-chef does not), or pick its machine in local.conf",
                tried.join(", then ")
            ),
        });
    };
    let real = ctx.workspace.confine(&path).map_err(|_| Error::Invalid {
        msg: format!(
            "{} is outside the workspace layers and build directory, so it is not read",
            path.display()
        ),
    })?;
    let text = String::from_utf8_lossy(&std::fs::read(real)?).into_owned();
    Ok(Manifest {
        packages: parse_manifest(&text),
        shown: pkgdata_tool::shown(ctx, &path),
    })
}

/// `oe.utils.format_pkg_list(pkgs, "ver")`: `<package> <arch> <version>` per line.
fn parse_manifest(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let name = w.next()?;
            Some((name.to_string(), w.nth(1).unwrap_or("").to_string()))
        })
        .collect()
}

// ---- the packages and the graph ----

/// The installed packages with their package data, by runtime name.
struct Built {
    packages: BTreeMap<String, Option<Package>>,
    /// What each installed package provides at runtime, to the packages providing it.
    provides: HashMap<String, Vec<String>>,
    /// Recipe-space names of the installed packages, to the runtime name.
    renamed: HashMap<String, String>,
}

impl Built {
    fn read(pd: &PkgData<'_>, installed: &BTreeMap<String, String>) -> Built {
        let mut packages = BTreeMap::new();
        let mut provides: HashMap<String, Vec<String>> = HashMap::new();
        let mut renamed = HashMap::new();
        for name in installed.keys() {
            // `lookup` prefers a package that *provides* the name; the installed one is
            // that whose runtime name it is.
            let p = pd
                .lookup(name)
                .into_iter()
                .map(|(p, _)| p)
                .find(|p| p.runtime_name() == name);
            if let Some(p) = &p {
                for v in dep_names(p.get("RPROVIDES").unwrap_or("")) {
                    provides.entry(v).or_default().push(name.clone());
                }
                if p.name != *name {
                    renamed.insert(p.name.clone(), name.clone());
                }
            }
            packages.insert(name.clone(), p);
        }
        Built {
            packages,
            provides,
            renamed,
        }
    }

    /// The installed packages a dependency name means: the package of that runtime name,
    /// the one of that recipe-space name, else those that provide it.
    fn resolve(&self, name: &str) -> Vec<&str> {
        if let Some((k, _)) = self.packages.get_key_value(name) {
            return vec![k];
        }
        if let Some(r) = self.renamed.get(name) {
            return vec![r];
        }
        self.provides
            .get(name)
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// `PKGSIZE` in bytes.
    fn size(&self, name: &str) -> Option<u64> {
        self.packages
            .get(name)?
            .as_ref()?
            .get("PKGSIZE")?
            .trim()
            .parse()
            .ok()
    }
}

/// The names of a dependency list, versions (`(>= 2.0)`) left out.
fn dep_names(list: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut depth = 0usize;
    for w in list.split_whitespace() {
        let inside = depth > 0 || w.starts_with('(');
        depth = (depth + w.matches('(').count()).saturating_sub(w.matches(')').count());
        if !inside && !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// How a package came to be installed, one step.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Reason {
    /// A word of an image variable: the variable, the word, the statement holding it.
    Asked {
        var: String,
        loc: Option<String>,
        optional: bool,
    },
    /// A dependency of an installed package: its runtime name, the variable and the name
    /// used there.
    Needed {
        by: String,
        var: &'static str,
        as_name: String,
    },
}

struct Graph {
    /// Every reason per package, in the order found (the image's own first).
    reasons: BTreeMap<String, Vec<Reason>>,
    /// The first reason on a shortest chain from the image.
    first: HashMap<String, Reason>,
    roots_uncertain: bool,
}

impl Graph {
    fn new(ds: &DataStore, built: &Built) -> Graph {
        let mut reasons: BTreeMap<String, Vec<Reason>> = BTreeMap::new();
        let (roots, roots_uncertain) = roots(ds);
        let mut queue = VecDeque::new();
        let mut first: HashMap<String, Reason> = HashMap::new();
        for (word, reason) in roots {
            for p in built.resolve(&word) {
                reasons
                    .entry(p.to_string())
                    .or_default()
                    .push(reason.clone());
                if !first.contains_key(p) {
                    first.insert(p.to_string(), reason.clone());
                    queue.push_back(p.to_string());
                }
            }
        }
        for (name, p) in &built.packages {
            let Some(p) = p else { continue };
            for var in ["RDEPENDS", "RRECOMMENDS"] {
                for dep in dep_names(p.get(var).unwrap_or("")) {
                    for to in built.resolve(&dep) {
                        if to != name {
                            reasons
                                .entry(to.to_string())
                                .or_default()
                                .push(Reason::Needed {
                                    by: name.clone(),
                                    var,
                                    as_name: dep.clone(),
                                });
                        }
                    }
                }
            }
        }
        // Edges by the package they leave, then breadth first: a shortest chain, and among
        // equals the first in name order.
        let edges = edges(&reasons);
        while let Some(at) = queue.pop_front() {
            for (to, reason) in edges.get(at.as_str()).into_iter().flatten() {
                if !first.contains_key(*to) {
                    first.insert(to.to_string(), (*reason).clone());
                    queue.push_back(to.to_string());
                }
            }
        }
        Graph {
            reasons,
            first,
            roots_uncertain,
        }
    }

    /// The packages reached from the image when `without` is not installed.
    fn reached(&self, without: Option<&str>) -> BTreeSet<&str> {
        let edges = edges(&self.reasons);
        let mut seen: BTreeSet<&str> = self
            .reasons
            .iter()
            .filter(|(p, r)| {
                Some(p.as_str()) != without && r.iter().any(|r| matches!(r, Reason::Asked { .. }))
            })
            .map(|(p, _)| p.as_str())
            .collect();
        let mut queue: Vec<&str> = seen.iter().copied().collect();
        while let Some(at) = queue.pop() {
            for (to, _) in edges.get(at).into_iter().flatten() {
                if Some(*to) != without && seen.insert(to) {
                    queue.push(to);
                }
            }
        }
        seen
    }
}

fn edges(reasons: &BTreeMap<String, Vec<Reason>>) -> HashMap<&str, Vec<(&str, &Reason)>> {
    let mut out: HashMap<&str, Vec<(&str, &Reason)>> = HashMap::new();
    for (to, list) in reasons {
        for r in list {
            if let Reason::Needed { by, .. } = r {
                out.entry(by).or_default().push((to, r));
            }
        }
    }
    out
}

/// What the image asks for, each word with the statement that holds it, and whether some of
/// it is not known. OE-core's `image.bbclass`: `PACKAGE_INSTALL ?= "${IMAGE_INSTALL}
/// ${ROOTFS_BOOTSTRAP_INSTALL} ${FEATURE_INSTALL}"`, where `FEATURE_INSTALL` is
/// `FEATURE_PACKAGES_<f>` of every `IMAGE_FEATURES` word (`oe.packagegroup`; a feature with
/// the `[optional]` flag goes to `PACKAGE_INSTALL_ATTEMPTONLY` instead), and
/// `LINGUAS_INSTALL`.
fn roots(ds: &DataStore) -> (Vec<(String, Reason)>, bool) {
    let mut out = Vec::new();
    let mut uncertain = false;
    let mut add = |var: &str, optional: bool, feature: Option<&str>| {
        let Some(v) = ds.value(var) else { return };
        for w in v.text.split_whitespace().filter(|w| plain(w)) {
            let (path, loc) = origin(ds, var, w);
            // PACKAGE_INSTALL only gathers the others: name it when nothing else does.
            let path = match path.as_slice() {
                [first, rest @ ..] if first == "PACKAGE_INSTALL" && !rest.is_empty() => rest,
                all => all,
            };
            let var = match path {
                [first, .., last] => format!("{first} via {last}"),
                [one] => one.clone(),
                [] => var.to_string(),
            };
            // For a feature's package, also where the feature is turned on.
            let loc = match (feature, loc) {
                (Some(f), loc) => {
                    let on = origin(ds, "IMAGE_FEATURES", f).1;
                    match (loc, on) {
                        (Some(l), Some(on)) => Some(format!("{l}; feature {f} at {on}")),
                        (l, on) => l.or(on),
                    }
                }
                (None, loc) => loc,
            };
            out.push((w.to_string(), Reason::Asked { var, loc, optional }));
        }
    };
    let features_used = uses_features(ds);
    // Not through PACKAGE_INSTALL's own text alone: FEATURE_INSTALL is python.
    add("PACKAGE_INSTALL", false, None);
    add("LINGUAS_INSTALL", false, None);
    if features_used {
        for f in &features(ds) {
            let var = format!("FEATURE_PACKAGES_{f}");
            let optional = ds
                .flag(&var, "optional")
                .is_some_and(|v| !v.text.trim().is_empty());
            add(&var, optional, Some(f));
        }
    }
    // PACKAGE_INSTALL itself is flagged in every image that uses FEATURE_INSTALL.
    let read: &[&str] = if features_used {
        &["IMAGE_INSTALL", "IMAGE_FEATURES"]
    } else {
        &["PACKAGE_INSTALL"]
    };
    for var in read {
        uncertain |= ds
            .value(var)
            .is_some_and(|v| v.unevaluated_python || !v.unresolved.is_empty());
    }
    (out, uncertain)
}

/// Whether `PACKAGE_INSTALL` is the class's own, with the packages of the features.
fn uses_features(ds: &DataStore) -> bool {
    ds.history("PACKAGE_INSTALL")
        .iter()
        .any(|(op, st)| *st == OpStatus::Applied && op.value.contains("FEATURE_INSTALL"))
}

/// The words of `IMAGE_FEATURES` that are in effect: the anonymous python of `image.bbclass`
/// takes out those another feature replaces (`IMAGE_FEATURES_REPLACES_<f>`).
fn features(ds: &DataStore) -> Vec<String> {
    let words = |name: &str| -> Vec<String> {
        ds.value(name)
            .map(|v| v.text.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default()
    };
    let all: Vec<String> = words("IMAGE_FEATURES")
        .into_iter()
        .filter(|w| plain(w))
        .collect();
    let replaced: BTreeSet<String> = all
        .iter()
        .flat_map(|f| words(&format!("IMAGE_FEATURES_REPLACES_{f}")))
        .collect();
    all.into_iter().filter(|f| !replaced.contains(f)).collect()
}

/// A package or feature name, not a piece of unexpanded text.
fn plain(w: &str) -> bool {
    w.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_.+-/".contains(&b))
}

/// The statement a word of `var` is written in, following `${X}` references of the
/// statements (`IMAGE_INSTALL = "${CORE_IMAGE_BASE_INSTALL}"`), and the variables on the
/// way, `var` first.
pub(super) fn origin(ds: &DataStore, var: &str, word: &str) -> (Vec<String>, Option<String>) {
    let mut at = var.to_string();
    let mut path = vec![at.clone()];
    let mut loc = None;
    let mut seen = BTreeSet::new();
    'follow: for _ in 0..MAX_REFERENCES {
        if !seen.insert(at.clone()) {
            break;
        }
        for (op, st) in ds.history(&at).into_iter().rev() {
            if st != OpStatus::Applied || op.var.flag.is_some() {
                continue;
            }
            if op.value.split_whitespace().any(|w| w == word) {
                return (path, Some(op.loc.to_string()));
            }
            for r in references(&op.value) {
                if ds
                    .value(&r)
                    .is_some_and(|v| v.text.split_whitespace().any(|w| w == word))
                {
                    loc = Some(op.loc.to_string());
                    at = r;
                    path.push(at.clone());
                    continue 'follow;
                }
            }
            if ds
                .expand(&op.value)
                .text
                .split_whitespace()
                .any(|w| w == word)
            {
                return (path, Some(op.loc.to_string()));
            }
        }
        break;
    }
    (path, loc)
}

/// The names of the plain `${NAME}` references of a value.
fn references(text: &str) -> Vec<String> {
    text.split("${")
        .skip(1)
        .filter_map(|r| r.split_once('}'))
        .map(|(n, _)| n.to_string())
        .filter(|n| !n.starts_with('@') && !n.is_empty())
        .collect()
}

// ---- show=contents ----

#[allow(clippy::too_many_arguments)]
fn contents(
    ctx: &Ctx,
    built: &Built,
    graph: &Graph,
    image: &str,
    recipe_file: &str,
    full: bool,
    notes: &mut Vec<String>,
) -> Result<Table> {
    let mut t = Table::new(&["package", "bytes", "recipe", "because"]);
    let mut rows: Vec<(Option<u64>, &String)> =
        built.packages.keys().map(|n| (built.size(n), n)).collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let total: u64 = rows.iter().filter_map(|r| r.0).sum();
    let lines: Vec<[String; 4]> = rows
        .iter()
        .map(|(size, name)| {
            let pn = built.packages[*name]
                .as_ref()
                .and_then(|p| p.get("PN"))
                .unwrap_or("-");
            [
                name.to_string(),
                size.map_or_else(|| "-".to_string(), |s| s.to_string()),
                pn.to_string(),
                graph
                    .first
                    .get(*name)
                    .map_or_else(|| "not reached from the image's variables".into(), because),
            ]
        })
        .collect();
    let shown = if full { lines.len() } else { LIMIT };
    for l in lines.iter().take(shown) {
        t.row(&[&l[0], &l[1], &l[2], &l[3]]);
    }
    if lines.len() > shown {
        let text: Vec<String> = lines.iter().map(|l| l.join("\t")).collect();
        let h = ctx.handles.put(
            HandleKind::Text,
            &format!("image {image}"),
            text.join("\n").as_bytes(),
        )?;
        t.limited(lines.len() - shown, shown);
        notes.push(format!(
            "note: all {} rows are stored under {h}: slice handle={h}",
            lines.len()
        ));
    }
    t.note(&format!(
        "{image} ({recipe_file}): {} packages, {total} bytes of files (sum of PKGSIZE; the root file system also holds what do_rootfs and the package manager write)",
        lines.len()
    ));
    let unreached = lines
        .iter()
        .filter(|l| !graph.first.contains_key(&l[0]))
        .count();
    if unreached > 0 {
        t.note(&format!(
            "note: {unreached} not reached from the image's variables: complementary packages (dev-pkgs, dbg-pkgs, doc-pkgs), locales or a provider the package manager chose"
        ));
    }
    let nodata = built.packages.values().filter(|p| p.is_none()).count();
    if nodata > 0 {
        t.note(&format!(
            "note: {nodata} of them have no package data here (not packaged by this build directory, or cleaned since)"
        ));
    }
    Ok(t)
}

fn because(r: &Reason) -> String {
    match r {
        Reason::Asked { var, optional, .. } => {
            format!("{var}{}", if *optional { " (optional)" } else { "" })
        }
        Reason::Needed {
            by,
            var,
            as_name: _,
        } => format!("{var} of {by}"),
    }
}

// ---- show=why ----

#[allow(clippy::too_many_arguments)]
fn why(
    ctx: &Ctx,
    index: &Index,
    built: &Built,
    graph: &Graph,
    image: &str,
    args: &Args,
    notes: &mut Vec<String>,
) -> Result<Table> {
    let asked = args
        .package
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Invalid {
            msg: "show=why needs package".into(),
        })?;
    logs::check_name("package", asked)?;
    let found = built.resolve(asked);
    let Some(name) = found.first().copied() else {
        let near: Vec<&str> = built
            .packages
            .keys()
            .map(String::as_str)
            .filter(|n| n.contains(asked) || asked.contains(n))
            .take(8)
            .collect();
        return Err(Error::NotFound {
            what: format!(
                "{asked} in {image}'s manifest: it is not installed{}",
                if near.is_empty() {
                    String::new()
                } else {
                    format!("; installed with a similar name: {}", near.join(", "))
                }
            ),
        });
    };
    if name != asked {
        notes.push(format!(
            "note: {asked} is installed as {name} ({})",
            if built.renamed.contains_key(asked) {
                "its runtime name"
            } else {
                "which provides it"
            }
        ));
    }
    let mut stores = Stores::default();
    let mut t = Table::new(&["step", "package", "because", "loc"]);
    // The chain, from the package back to the image.
    let mut chain: Vec<(String, Reason)> = Vec::new();
    let mut at = name.to_string();
    while let Some(r) = graph.first.get(&at) {
        chain.push((at.clone(), r.clone()));
        match r {
            Reason::Needed { by, .. } => at = by.clone(),
            Reason::Asked { .. } => break,
        }
    }
    if chain.is_empty() {
        t.row(&["-", name, "not reached from the image's variables", "-"]);
        notes.push("note: no IMAGE_INSTALL, feature or dependency leads to it: likely a complementary package (dev-pkgs, dbg-pkgs, doc-pkgs), a locale, or a provider the package manager chose".into());
    }
    for (i, (p, r)) in chain.iter().rev().enumerate() {
        t.row(&[
            &(i + 1).to_string(),
            p,
            &because(r),
            &stores.loc(ctx, index, built, r),
        ]);
    }
    let on_chain = chain.first().map(|(_, r)| r.clone());
    let others: Vec<&Reason> = graph
        .reasons
        .get(name)
        .into_iter()
        .flatten()
        .filter(|r| Some(*r) != on_chain.as_ref())
        .collect();
    for r in others.iter().take(MAX_ALSO) {
        t.row(&["also", name, &because(r), &stores.loc(ctx, index, built, r)]);
    }
    if others.len() > MAX_ALSO {
        notes.push(format!(
            "note: +{} more installed packages or variables ask for {name}",
            others.len() - MAX_ALSO
        ));
    }
    if graph.first.contains_key(name) {
        let with = graph.reached(None);
        let without = graph.reached(Some(name));
        let only: Vec<&str> = with
            .difference(&without)
            .copied()
            .filter(|p| *p != name)
            .collect();
        let own = built.size(name).unwrap_or(0);
        let more: u64 = only.iter().filter_map(|p| built.size(p)).sum();
        notes.insert(
            0,
            if only.is_empty() {
                format!("{name}: {own} bytes, and brings in no package that nothing else asks for")
            } else {
                format!(
                    "{name}: {own} bytes, and alone brings in {} more ({more} bytes): {}{}",
                    only.len(),
                    only.iter().take(12).copied().collect::<Vec<_>>().join(", "),
                    if only.len() > 12 { ", ..." } else { "" }
                )
            },
        );
    }
    notes.push("note: RDEPENDS and RRECOMMENDS as do_package recorded them; \"added by do_package\" is a shared-library, pkg-config or similar dependency no statement names".into());
    Ok(t)
}

/// The evaluated recipes of the packages on a chain, for the statement behind each step.
#[derive(Default)]
struct Stores(HashMap<String, Option<DataStore>>);

impl Stores {
    fn loc(&mut self, ctx: &Ctx, index: &Index, built: &Built, r: &Reason) -> String {
        let (by, var, as_name) = match r {
            Reason::Asked { loc, .. } => return loc.clone().unwrap_or_else(|| "-".into()),
            Reason::Needed { by, var, as_name } => (by, var, as_name),
        };
        let Some(Some(p)) = built.packages.get(by) else {
            return "-".into();
        };
        let Some(pn) = p.get("PN") else {
            return "-".into();
        };
        let ds = self.0.entry(pn.to_string()).or_insert_with(|| {
            let (row, _, v) =
                recipe::resolve_selected_variant(index, &ctx.workspace, pn, None).ok()?;
            let target = Target {
                recipe: Some(recipe::eval_label(&row, v.as_ref())),
                ..Target::default()
            };
            eval::evaluate(index, &ctx.workspace, &target).ok()
        });
        let Some(ds) = ds else {
            return format!("recipe {pn} is in no layer of the workspace");
        };
        // The statement may use the recipe-space name of a renamed package.
        let mut names = vec![as_name.as_str()];
        names.extend(
            built
                .renamed
                .iter()
                .filter(|(_, r)| *r == as_name)
                .map(|(n, _)| n.as_str()),
        );
        let full = format!("{var}:{}", p.name);
        for n in names {
            let Some(v) = ds.value(&full) else { break };
            if dep_names(&v.text).iter().any(|w| w == n)
                && let (_, Some(loc)) = origin(ds, &full, n)
            {
                return loc;
            }
        }
        match ds.value(&full) {
            Some(v) if v.unevaluated_python || !v.unresolved.is_empty() => {
                format!("{full} is uncertain (python not evaluated)")
            }
            _ => "added by do_package".into(),
        }
    }
}

// ---- show=changes ----

/// `buildhistory.bbclass` keeps, per image, `installed-package-sizes.txt` (`<KiB>\tKiB\t<package>`)
/// and `image-info.txt` (`IMAGESIZE = <KiB>`) in a git repository it commits after a build.
fn changes(
    ctx: &Ctx,
    ds: &DataStore,
    image: &str,
    args: &Args,
    full: bool,
    notes: &mut Vec<String>,
) -> Result<Table> {
    let top = certain(ds, "BUILDHISTORY_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            ctx.workspace
                .build_dir
                .as_ref()
                .map(|b| b.join("buildhistory"))
        });
    let Some(top) = top.filter(|t| t.is_dir()) else {
        return Err(Error::NotFound {
            what: "a buildhistory repository: OE-core records image contents per build only with INHERIT += \"buildhistory\" in local.conf (or the distro); enable it and build twice to compare".into(),
        });
    };
    let top = ctx.workspace.confine(&top).map_err(|_| Error::Invalid {
        msg: format!(
            "{} is outside the workspace layers and build directory, so it is not read",
            top.display()
        ),
    })?;
    let rel = image_history(ds, &top, image)?;
    let sizes = format!("{rel}/installed-package-sizes.txt");
    let to = args.to.as_deref().map(str::trim).unwrap_or("HEAD");
    crate::diff::validate_revision(to)?;
    // The commits in which this image's packages changed, newest first.
    let log = gitcmd::git_text(
        &top,
        &["log", "--format=%H %cI", "-n", "2", to, "--", &sizes],
    )
    .ok_or_else(|| Error::Invalid {
        msg: format!(
            "{} is not a git repository with a commit {to:?} (BUILDHISTORY_COMMIT = \"0\" leaves no history)",
            top.display()
        ),
    })?;
    let commits: Vec<(&str, &str)> = log.lines().filter_map(|l| l.split_once(' ')).collect();
    let Some((new, new_at)) = commits.first().copied() else {
        return Err(Error::NotFound {
            what: format!("{sizes} in buildhistory at {to}"),
        });
    };
    let (old, old_at) = match args.from.as_deref().map(str::trim) {
        Some(from) => {
            crate::diff::validate_revision(from)?;
            (from, "")
        }
        None => match commits.get(1).copied() {
            Some(c) => c,
            None => {
                return Err(Error::NotFound {
                    what: format!(
                        "an earlier record of {image}: its package sizes have one version in buildhistory ({new_at}), so there is nothing to compare yet"
                    ),
                });
            }
        },
    };
    let read = |rev: &str, file: &str| gitcmd::git_text(&top, &["show", &format!("{rev}:{file}")]);
    let table = |rev: &str| -> Result<BTreeMap<String, u64>> {
        read(rev, &sizes)
            .map(|t| parse_sizes(&t))
            .ok_or_else(|| Error::NotFound {
                what: format!("{sizes} in buildhistory at {rev}"),
            })
    };
    let (a, b) = (table(old)?, table(new)?);
    let mut rows: Vec<(i64, [String; 5])> = Vec::new();
    let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    let (mut added, mut removed, mut resized) = (0, 0, 0);
    for n in names {
        let (x, y) = (a.get(n).copied(), b.get(n).copied());
        if x == y {
            continue;
        }
        let change = match (x, y) {
            (None, _) => {
                added += 1;
                "added"
            }
            (_, None) => {
                removed += 1;
                "removed"
            }
            (Some(x), Some(y)) => {
                resized += 1;
                if y > x { "grew" } else { "shrank" }
            }
        };
        let d = y.unwrap_or(0) as i64 - x.unwrap_or(0) as i64;
        let cell = |v: Option<u64>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
        rows.push((
            d,
            [
                change.to_string(),
                n.clone(),
                cell(x),
                cell(y),
                format!("{d:+}"),
            ],
        ));
    }
    rows.sort_by(|a, b| b.0.abs().cmp(&a.0.abs()).then_with(|| a.1[1].cmp(&b.1[1])));
    let mut t = Table::new(&["change", "package", "KiB before", "KiB after", "KiB"]);
    let shown = if full { rows.len() } else { LIMIT };
    for (_, r) in rows.iter().take(shown) {
        t.row(&[&r[0], &r[1], &r[2], &r[3], &r[4]]);
    }
    if rows.len() > shown {
        let text: Vec<String> = rows.iter().map(|(_, r)| r.join("\t")).collect();
        let h = ctx.handles.put(
            HandleKind::Text,
            &format!("image {image} changes"),
            text.join("\n").as_bytes(),
        )?;
        t.limited(rows.len() - shown, shown);
        notes.push(format!(
            "note: all {} rows are stored under {h}: slice handle={h}",
            rows.len()
        ));
    }
    let sum = |m: &BTreeMap<String, u64>| m.values().sum::<u64>();
    let (sa, sb) = (sum(&a), sum(&b));
    t.note(&format!(
        "{image}: {added} added, {removed} removed, {resized} resized; packages {sa} -> {sb} KiB ({:+})",
        sb as i64 - sa as i64
    ));
    let info = format!("{rel}/image-info.txt");
    let size = |rev: &str| read(rev, &info).and_then(|t| image_size(&t));
    if let (Some(x), Some(y)) = (size(old), size(new)) {
        t.note(&format!(
            "root file system: {x} -> {y} KiB ({:+}; IMAGESIZE)",
            y as i64 - x as i64
        ));
    }
    let when = |c: &str, at: &str| {
        let c: String = c.chars().take(12).collect();
        if at.is_empty() {
            c
        } else {
            format!("{c} ({at})")
        }
    };
    notes.push(format!(
        "note: from buildhistory ({}), {} against {}; the sizes are the build's, rounded to KiB, so a smaller change does not show",
        pkgdata_tool::shown(ctx, &top.join(&rel)),
        when(new, new_at),
        when(old, old_at)
    ));
    Ok(t)
}

/// The image's directory in the repository, relative to it:
/// `images/${MACHINE_ARCH}/${TCLIBC}/${IMAGE_BASENAME}` when those are certain and it
/// exists, else the only `images/*/*/<image>`.
fn image_history(ds: &DataStore, top: &Path, image: &str) -> Result<String> {
    if let (Some(m), Some(c), Some(i)) = (
        certain(ds, "MACHINE_ARCH"),
        certain(ds, "TCLIBC"),
        certain(ds, "IMAGE_BASENAME"),
    ) {
        let rel = format!("images/{m}/{c}/{i}");
        if top.join(&rel).is_dir() {
            return Ok(rel);
        }
    }
    let sub = |p: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(p)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let mut hits = Vec::new();
    for m in sub(&top.join("images")) {
        for c in sub(&top.join("images").join(&m)) {
            let rel = format!("images/{m}/{c}/{image}");
            if top.join(&rel).is_dir() {
                hits.push(rel);
            }
        }
    }
    match hits.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(Error::NotFound {
            what: format!("{image} in buildhistory ({}/images)", top.display()),
        }),
        many => Err(Error::Ambiguous {
            what: format!("{image} in buildhistory"),
            candidates: many.to_vec(),
        }),
    }
}

fn parse_sizes(text: &str) -> BTreeMap<String, u64> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let n = f.next()?.trim().parse().ok()?;
            Some((f.nth(1)?.trim().to_string(), n))
        })
        .collect()
}

fn image_size(info: &str) -> Option<u64> {
    info.lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == "IMAGESIZE")
        .and_then(|(_, v)| v.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_names_without_versions() {
        assert_eq!(
            dep_names("libfoo2 (>= 2.0) bar (= 1) bar baz"),
            ["libfoo2", "bar", "baz"]
        );
        assert!(dep_names("").is_empty());
    }

    #[test]
    fn recorded_files() {
        let m = parse_manifest("hello core2-64 1.1-r0\nlibfoo2 core2-64 2.0-r0\n\n");
        assert_eq!(m["libfoo2"], "2.0-r0");
        let s = parse_sizes("71\tKiB\tlibfoo2\n15\tKiB\thello\nbad line\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s["libfoo2"], 71);
        assert_eq!(image_size("DISTRO = x\nIMAGESIZE = 4096\n"), Some(4096));
    }

    #[test]
    fn references_of_a_value() {
        assert_eq!(references("a ${B} ${@f('x')} ${C_D}"), ["B", "C_D"]);
    }
}
