//! `show=preview`: what a build of the image would install, from the metadata as it is now.
//!
//! The image's variables give the packages asked for, the evaluated recipes what each needs.
//! What `do_package` adds (the packages of shared libraries, and what classes add) is taken
//! from the package data of a recipe that has been built. For one that has not, the library
//! packages of the recipes it builds against are listed as `perhaps`.
//!
//! Then what `lib/oe/rootfs.py` and the package managers do: `PACKAGE_EXCLUDE`,
//! `BAD_RECOMMENDATIONS`, `NO_RECOMMENDATIONS`, complementary packages, and the packages taken
//! out at the end. See docs/bitbake-semantics.md, "Images".

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};

use regex::Regex;

use super::{Args, LIMIT, Reason, because, certain, dep_names, manifest, origin, roots};
use crate::bitbake::logs;
use crate::bitbake::pkgdata::{self, Package, PkgData};
use crate::error::{Error, Result};
use crate::eval::supply::{self, By, Supply};
use crate::eval::{self, DataStore, Target};
use crate::handles::HandleKind;
use crate::index::Index;
use crate::mcp::Ctx;
use crate::mcp::tools::recipe;
use crate::render::Table;
use crate::types::Loc;
use crate::workspace::Workspace;

/// Names listed in one note.
const NAMES: usize = 12;

/// `oe-pkgdata-util glob` passes these by.
const NOT_COMPLEMENTED: &str =
    "-locale-|^locale-base-|-dev$|-doc$|-dbg$|-staticdev$|^kernel-module-";

/// A package that would be installed.
#[derive(Debug, Clone)]
pub(super) struct Planned {
    /// Its name in the recipe, and the recipe.
    package: String,
    pub pn: String,
    /// `None`: not built, so nothing recorded.
    data: Option<Package>,
    pub why: Reason,
    /// Not certain: a library a recipe that is not built may link to, or what that needs.
    pub perhaps: bool,
}

impl Planned {
    fn size(&self) -> Option<u64> {
        self.data.as_ref()?.get("PKGSIZE")?.trim().parse().ok()
    }
}

/// What a name in a dependency list is.
#[derive(Debug, Clone)]
enum Is {
    /// Runtime name, name in the recipe, recipe, package data; whether it is sure to exist.
    Package(String, String, String, Option<Package>, bool),
    /// The recipe was built and made no such package.
    NotMade(String),
    Nothing,
}

pub(super) struct Planner<'a> {
    place: Place<'a>,
    pub supply: Supply,
    pub config: DataStore,
    data: Option<PkgData<'a>>,
    stores: HashMap<String, Option<DataStore>>,
    known: HashMap<String, Is>,
    pub plan: BTreeMap<String, Planned>,
    /// Every reason, by package.
    reasons: BTreeMap<String, Vec<Reason>>,
    queue: VecDeque<String>,
    excluded: BTreeSet<String>,
    not_recommended: BTreeSet<String>,
    no_recommendations: bool,
    /// Only `RDEPENDS` count (complementary packages).
    hard_only: bool,
    /// Names nothing provides, with what needs them.
    pub nothing: BTreeMap<String, String>,
    not_made: BTreeMap<String, String>,
    left_out: BTreeMap<String, String>,
    /// Names several recipes provide, with the one taken.
    chosen: BTreeMap<String, String>,
    unknown_words: BTreeSet<String>,
    /// Why the image may ask for more.
    doubt: Option<String>,
}

/// The workspace a plan is made for, and the package data of the build directory.
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    pub ws: &'a Workspace,
    pub index: &'a Index,
    pub data: Option<&'a Path>,
    pub confine: &'a dyn Fn(&Path) -> Result<PathBuf>,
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
    let confine = |p: &Path| ctx.workspace.confine(p);
    let place = Place {
        ws: &ctx.workspace,
        index,
        data: dir.as_deref(),
        confine: &confine,
    };
    let mut p = plan(place, ds, &args.add, notes)?;
    let old = match manifest(ctx, ds, image) {
        Ok(m) => Some(m),
        Err(Error::NotFound { .. }) => None,
        Err(e) => return Err(e),
    };
    let t = match args
        .package
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => p.why(name, image, notes)?,
        None => p.table(ctx, old.as_ref(), image, full, notes)?,
    };
    if let Some(cause) = p.doubt.clone() {
        notes.push(format!(
            "note: the image may ask for other packages too: uncertain: {cause}"
        ));
    }
    p.remarks(notes);
    Ok(t)
}

/// What a build of the image `ds` would install. `add`: packages to add to it.
pub(super) fn plan<'a>(
    place: Place<'a>,
    ds: &DataStore,
    add: &[String],
    notes: &mut Vec<String>,
) -> Result<Planner<'a>> {
    for a in add {
        logs::check_name("package", a.trim())?;
    }
    let words = |name: &str| -> BTreeSet<String> {
        ds.value(name)
            .map(|v| v.text.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default()
    };
    let mut p = Planner {
        place,
        supply: Supply::collect(place.index, place.ws, None)?,
        config: eval::evaluate(place.index, place.ws, &Target::default())?,
        data: place
            .data
            .map(|d| PkgData::new(d.to_path_buf(), place.confine)),
        stores: HashMap::new(),
        known: HashMap::new(),
        plan: BTreeMap::new(),
        reasons: BTreeMap::new(),
        queue: VecDeque::new(),
        excluded: words("PACKAGE_EXCLUDE"),
        not_recommended: words("BAD_RECOMMENDATIONS"),
        no_recommendations: certain(ds, "NO_RECOMMENDATIONS").as_deref() == Some("1"),
        hard_only: false,
        nothing: BTreeMap::new(),
        not_made: BTreeMap::new(),
        left_out: BTreeMap::new(),
        chosen: BTreeMap::new(),
        unknown_words: BTreeSet::new(),
        doubt: None,
    };
    let (mut asked, uncertain) = roots(ds);
    asked.extend(add.iter().map(|a| {
        (
            a.trim().to_string(),
            Reason::Asked {
                var: "trial".into(),
                loc: None,
                optional: false,
            },
        )
    }));
    let features: BTreeSet<String> = super::features(ds).into_iter().collect();
    let cleaned = p.run_postinsts(ds, &mut asked);
    for (name, why) in asked {
        p.want(&name, why, false);
    }
    p.follow();
    p.complement(ds, &features);
    if let Some((name, why)) = cleaned {
        p.first_boot(&name, why, notes);
    }
    p.read_only(ds, &features, notes);
    p.libraries(notes);
    if uncertain {
        p.doubt = doubt(place.ws, ds);
    }
    Ok(p)
}

impl Planner<'_> {
    fn store(&mut self, pn: &str) -> Option<&DataStore> {
        if !self.stores.contains_key(pn) {
            let ds = recipe::resolve_selected_variant(self.place.index, self.place.ws, pn, None)
                .ok()
                .and_then(|(row, _, v)| {
                    let target = Target {
                        recipe: Some(recipe::eval_label(&row, v.as_ref())),
                        ..Target::default()
                    };
                    eval::evaluate(self.place.index, self.place.ws, &target).ok()
                });
            self.stores.insert(pn.to_string(), ds);
        }
        self.stores.get(pn)?.as_ref()
    }

    fn built(&self, pn: &str) -> bool {
        self.data
            .as_ref()
            .is_some_and(|d| d.recipe_packages(pn).is_some())
    }

    /// The recipe BitBake takes for a runtime name several provide (`filterProvidersRunTime`):
    /// `PREFERRED_RPROVIDER`, else a recipe that is the `PREFERRED_PROVIDER` of something it
    /// provides. After that its choice is by version and file; the recipe of that name is taken
    /// here, or the first.
    fn choose(&mut self, name: &str, pns: &[String]) -> Option<String> {
        let [first, rest @ ..] = pns else { return None };
        if rest.is_empty() {
            return Some(first.clone());
        }
        let preferred = |c: &DataStore, var: &str| {
            c.value(var)
                .map(|v| v.text.trim().to_string())
                .filter(|v| pns.contains(v))
        };
        if let Some(pn) = preferred(&self.config, &format!("PREFERRED_RPROVIDER_{name}")) {
            return Some(pn);
        }
        for pn in pns {
            let provides = self
                .store(pn)
                .and_then(|ds| ds.value("PROVIDES"))
                .map(|v| v.text)
                .unwrap_or_default();
            for word in provides.split_whitespace() {
                let var = format!("PREFERRED_PROVIDER_{word}");
                if let Some(pn) = preferred(&self.config, &var) {
                    return Some(pn);
                }
            }
        }
        let pn = pns.iter().find(|p| *p == name).unwrap_or(first).clone();
        if pn != name {
            self.chosen
                .insert(name.to_string(), format!("{pn} (of {})", pns.join(", ")));
        }
        Some(pn)
    }

    fn find(&mut self, name: &str) -> Is {
        if let Some(is) = self.known.get(name) {
            return is.clone();
        }
        let is = self.look_up(name);
        self.known.insert(name.to_string(), is.clone());
        is
    }

    fn look_up(&mut self, name: &str) -> Is {
        let by = self.supply.runtime_providers(name);
        // Not the tools' and the SDK's: their names are prefixed, which an uncertain list misses.
        let others = |pn: &String| for_the_target(pn) || !for_the_target(name);
        let (mut pns, exact, sure) = match &by {
            By::Name(p) => (p.clone(), true, true),
            By::Pattern(p) => (p.clone(), false, true),
            By::Perhaps(p) => (p.clone(), false, false),
            By::Nothing => (Vec::new(), false, false),
        };
        pns.retain(others);
        // The package of that name before those that only provide it, and nothing of a recipe
        // that is gone.
        let mut recorded: Vec<Package> = self
            .data
            .as_ref()
            .map(|d| d.lookup(name))
            .unwrap_or_default()
            .into_iter()
            .map(|(p, _)| p)
            .filter(|p| {
                p.get("PN")
                    .is_some_and(|pn| self.supply.has_recipe(pn.trim()))
            })
            .collect();
        recorded.sort_by_key(|p| {
            (
                p.runtime_name() != name && p.name != name,
                !self.plan.contains_key(p.runtime_name()),
            )
        });
        let own = |p: &Package| p.get("PN").unwrap_or("").trim().to_string();
        let made = |p: Package| {
            if p.packaged {
                Is::Package(
                    p.runtime_name().to_string(),
                    p.name.clone(),
                    own(&p),
                    Some(p),
                    true,
                )
            } else {
                Is::NotMade(own(&p))
            }
        };
        let of_built: Vec<String> = pns
            .iter()
            .filter(|pn| recorded.iter().any(|p| own(p) == **pn))
            .cloned()
            .collect();
        let chosen = if exact || of_built.is_empty() {
            self.choose(name, &pns)
        } else {
            self.choose(name, &of_built)
        };
        let Some(pn) = chosen else {
            // A runtime name only a build knows, such as `libz1`.
            return recorded.into_iter().next().map_or(Is::Nothing, made);
        };
        if let Some(i) = recorded.iter().position(|p| own(p) == pn) {
            return made(recorded.swap_remove(i));
        }
        if !exact && !recorded.is_empty() {
            return made(recorded.swap_remove(0));
        }
        if !exact && self.built(&pn) {
            return Is::NotMade(pn);
        }
        // A name the recipe provides is the package of another name.
        let package = self
            .store(&pn)
            .and_then(|ds| provider_package(ds, name))
            .unwrap_or_else(|| name.to_string());
        Is::Package(package.clone(), package, pn, None, exact && sure)
    }

    /// Takes `name` into the plan. `perhaps`: it is not sure to be needed.
    fn want(&mut self, name: &str, why: Reason, perhaps: bool) {
        let weak = match &why {
            Reason::Asked { optional, .. } => *optional,
            Reason::Needed { var, .. } => *var == "RRECOMMENDS",
        };
        let by = match &why {
            Reason::Asked { var, .. } => var.clone(),
            Reason::Needed { by, .. } => by.clone(),
        };
        match self.find(name) {
            // Not worth a word when the package that names it may not be there either.
            Is::Nothing | Is::NotMade(_) if perhaps => {}
            Is::Nothing => {
                self.nothing.entry(name.to_string()).or_insert(by);
            }
            // A recommendation that was not made is no error for a package manager.
            Is::NotMade(pn) => {
                if !weak {
                    self.not_made
                        .entry(name.to_string())
                        .or_insert(format!("{pn}, for {by}"));
                }
            }
            Is::Package(runtime, package, pn, data, sure) => {
                let named = |set: &BTreeSet<String>| set.contains(&runtime) || set.contains(name);
                if named(&self.excluded) || (weak && named(&self.not_recommended)) {
                    self.left_out.entry(runtime).or_insert(by);
                    return;
                }
                let list = self.reasons.entry(runtime.clone()).or_default();
                if !list.contains(&why) {
                    list.push(why.clone());
                }
                // Those that are sure are followed before the others.
                if !self.plan.contains_key(&runtime) {
                    self.queue.push_back(runtime.clone());
                    self.plan.insert(
                        runtime,
                        Planned {
                            package,
                            pn,
                            data,
                            why,
                            perhaps: perhaps || !sure,
                        },
                    );
                }
            }
        }
    }

    fn follow(&mut self) {
        while let Some(name) = self.queue.pop_front() {
            let Some(p) = self.plan.get(&name).cloned() else {
                continue;
            };
            for (var, dep) in self.needs(&p) {
                if var == "RRECOMMENDS" && (self.no_recommendations || self.hard_only) {
                    continue;
                }
                // A package may provide what it needs itself.
                if matches!(self.find(&dep), Is::Package(r, ..) if r == name) {
                    continue;
                }
                let why = Reason::Needed {
                    by: name.clone(),
                    var,
                    as_name: dep.clone(),
                };
                self.want(&dep, why, p.perhaps);
            }
        }
    }

    /// What a package needs: as its recipe says now, then what the last build recorded besides.
    fn needs(&mut self, p: &Planned) -> Vec<(&'static str, String)> {
        let var = |v: &str| {
            if v.starts_with("RRECOMMENDS") {
                "RRECOMMENDS"
            } else {
                "RDEPENDS"
            }
        };
        let mut out: Vec<(&'static str, String)> = Vec::new();
        let mut group = false;
        let mut unknown = false;
        if let Some(ds) = self.store(&p.pn) {
            out.extend(
                supply::package_needs(ds, &p.package)
                    .into_iter()
                    .map(|n| (var(&n.var), n.name)),
            );
            group = ds.inherits_class_certain("packagegroup") == Some(true);
            unknown = ["RDEPENDS", "RRECOMMENDS"].iter().any(|v| {
                ds.value(&format!("{v}:{}", p.package))
                    .is_some_and(|v| v.unevaluated_python || !v.unresolved.is_empty())
            });
        }
        if unknown && p.data.is_none() {
            self.unknown_words.insert(p.package.clone());
        }
        // A package group has no files, so nothing is added to it: its recipe says it all.
        if let Some(data) = p.data.as_ref().filter(|_| !group || unknown) {
            for v in ["RDEPENDS", "RRECOMMENDS"] {
                for dep in dep_names(data.get(v).unwrap_or("")) {
                    if !out.iter().any(|(_, d)| *d == dep) {
                        out.push((var(v), dep));
                    }
                }
            }
        }
        out
    }

    /// `_uninstall_unneeded` takes `run-postinsts` out again unless a script waits for the first
    /// boot: the package and why it was asked for, removed from `asked`. opkg and apt leave
    /// what it needs, dnf does not.
    fn run_postinsts(
        &self,
        ds: &DataStore,
        asked: &mut Vec<(String, Reason)>,
    ) -> Option<(String, Reason)> {
        let name = format!(
            "{}run-postinsts",
            certain(ds, "MLPREFIX").unwrap_or_default()
        );
        let boot: BTreeSet<String> = ds
            .value("ROOTFS_BOOTSTRAP_INSTALL")
            .map(|v| v.text.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        if !boot.contains(&name) {
            return None;
        }
        let i = asked.iter().position(|(n, _)| *n == name)?;
        Some(asked.remove(i))
    }

    fn first_boot(&mut self, name: &str, why: Reason, notes: &mut Vec<String>) {
        let waiting: Vec<String> = self
            .plan
            .clone()
            .into_iter()
            .filter(|(_, p)| !p.perhaps)
            .filter(|(_, p)| {
                let recorded = p.data.as_ref().and_then(|d| d.get("pkg_postinst"));
                match recorded {
                    Some(text) => text.contains("delay_to_first_boot"),
                    None if p.data.is_some() => false,
                    None => {
                        let f = format!("pkg_postinst_ontarget:{}", p.package);
                        self.store(&p.pn).is_some_and(|ds| ds.raw(&f).is_some())
                    }
                }
            })
            .map(|(n, _)| n)
            .collect();
        if waiting.is_empty() {
            if self.plan.contains_key(name) {
                return;
            }
            let dnf = self
                .config
                .value("PACKAGE_CLASSES")
                .is_some_and(|v| v.text.split_whitespace().next() == Some("package_rpm"));
            if !dnf {
                self.want(name, why, false);
                self.follow();
                self.plan.remove(name);
            }
            notes.push(format!(
                "note: {name} is left out: do_rootfs takes it out again when no script is left for the first boot"
            ));
        } else {
            self.want(name, why, false);
            self.follow();
            notes.push(format!(
                "note: {name} stays, for the scripts of {} at the first boot",
                list(&waiting)
            ));
        }
    }

    /// `install_complementary`: for each installed package the one a pattern such as `*-dev`
    /// makes of its name, of its name in the recipe, or of the recipe's.
    fn complement(&mut self, ds: &DataStore, features: &BTreeSet<String>) {
        let mut globs: Vec<(String, String, Option<String>)> = Vec::new();
        for f in features {
            let Some(v) = ds.flag("COMPLEMENTARY_GLOB", f) else {
                continue;
            };
            let loc = origin(ds, "IMAGE_FEATURES", f).1;
            for g in v.text.split_whitespace() {
                globs.push((g.to_string(), format!("feature {f}"), loc.clone()));
            }
        }
        let linguas = ds
            .value("IMAGE_LINGUAS")
            .map(|v| v.text)
            .unwrap_or_default();
        let mut languages = BTreeSet::new();
        for l in linguas.split_whitespace() {
            languages.insert(l.to_string());
            languages.extend(l.split('-').next().map(str::to_string));
        }
        let loc = ds
            .history("IMAGE_LINGUAS")
            .last()
            .map(|(op, _)| op.loc.to_string());
        for l in languages {
            globs.push((format!("*-locale-{l}"), "IMAGE_LINGUAS".into(), loc.clone()));
        }
        if globs.is_empty() {
            return;
        }
        let exclude = ds
            .value("PACKAGE_EXCLUDE_COMPLEMENTARY")
            .map(|v| v.text.split_whitespace().collect::<Vec<_>>().join("|"))
            .unwrap_or_default();
        let skip = if exclude.is_empty() {
            NOT_COMPLEMENTED.to_string()
        } else {
            format!("{NOT_COMPLEMENTED}|{exclude}")
        };
        let Ok(skip) = Regex::new(&skip) else { return };
        let matching: Vec<Regex> = globs
            .iter()
            .filter_map(|(g, ..)| pkgdata::glob_regex(g).ok())
            .collect();
        self.hard_only = true;
        for (name, p) in self.plan.clone() {
            if skip.is_match(&name) || matching.iter().any(|g| g.is_match(&name)) {
                continue;
            }
            for (glob, var, loc) in &globs {
                for base in [&name, &p.package, &p.pn] {
                    let wanted = glob.replace('*', base);
                    // Only one that is there: this is no request for it.
                    if let Is::Package(_, _, _, data, sure) = self.find(&wanted)
                        && (data.is_some() || sure)
                    {
                        let why = Reason::Asked {
                            var: var.clone(),
                            loc: loc.clone(),
                            optional: true,
                        };
                        self.want(&wanted, why, p.perhaps);
                        break;
                    }
                }
            }
        }
        self.follow();
        self.hard_only = false;
    }

    /// A read-only root file system loses what only an update or the first boot needs.
    fn read_only(&mut self, ds: &DataStore, features: &BTreeSet<String>, notes: &mut Vec<String>) {
        let has = |f: &str| features.contains(f);
        let read_only = has("read-only-rootfs") && !has("read-only-rootfs-delayed-postinsts");
        if !read_only && certain(ds, "FORCE_RO_REMOVE").as_deref() != Some("1") {
            return;
        }
        let unneeded = ds
            .value("ROOTFS_RO_UNNEEDED")
            .map(|v| v.text)
            .unwrap_or_default();
        let gone: Vec<String> = unneeded
            .split_whitespace()
            .filter(|n| self.plan.remove(*n).is_some())
            .map(str::to_string)
            .collect();
        if !gone.is_empty() {
            notes.push(format!(
                "note: taken out of the read-only root file system at the end: {}",
                list(&gone)
            ));
        }
    }

    /// The libraries a recipe that is not built may link to: the packages with shared libraries
    /// of the recipes in its `DEPENDS`.
    fn libraries(&mut self, notes: &mut Vec<String>) {
        let mut seen = BTreeSet::new();
        let mut all = Vec::new();
        loop {
            let open: Vec<(String, String)> = self
                .plan
                .iter()
                .filter(|(_, p)| p.data.is_none() && !seen.contains(&p.pn))
                .map(|(n, p)| (n.clone(), p.pn.clone()))
                .collect();
            if open.is_empty() {
                break;
            }
            for (name, pn) in open {
                if !seen.insert(pn.clone()) {
                    continue;
                }
                let Some(ds) = self.store(&pn) else { continue };
                if ds.inherits_class_certain("packagegroup") == Some(true) {
                    continue;
                }
                let words: Vec<String> = supply::needs(ds)
                    .into_iter()
                    .filter(|n| !n.runtime)
                    .map(|n| n.name)
                    .filter(|n| for_the_target(n))
                    .collect();
                all.push(pn.clone());
                for word in words {
                    let by = match self.supply.build_providers(&word) {
                        By::Name(p) | By::Pattern(p) | By::Perhaps(p) => p,
                        By::Nothing => continue,
                    };
                    let from = self
                        .config
                        .value(&format!("PREFERRED_PROVIDER_{word}"))
                        .map(|v| v.text.trim().to_string())
                        .filter(|p| by.contains(p))
                        .or_else(|| by.iter().find(|p| **p == word).or(by.first()).cloned());
                    let Some(from) = from else { continue };
                    let recorded = self.data.as_ref().and_then(|d| {
                        Some(
                            d.recipe_packages(&from)?
                                .into_iter()
                                .filter(|p| d.has_libraries(p) && !beside(p))
                                .collect::<Vec<_>>(),
                        )
                    });
                    // Not built either: its main package stands for its libraries.
                    let packages = recorded.unwrap_or_else(|| vec![from.clone()]);
                    for package in packages {
                        let why = Reason::Needed {
                            by: name.clone(),
                            var: "DEPENDS",
                            as_name: word.clone(),
                        };
                        if matches!(self.find(&package), Is::Package(..)) {
                            self.want(&package, why, true);
                        }
                    }
                }
            }
            self.follow();
        }
        if !all.is_empty() {
            notes.push(format!(
                "note: not built yet, so their size and the libraries they link to are not known: {}; `perhaps` are the libraries of the recipes they build against",
                list(&all)
            ));
        }
    }

    fn table(
        &mut self,
        ctx: &Ctx,
        old: Option<&super::Manifest>,
        image: &str,
        full: bool,
        notes: &mut Vec<String>,
    ) -> Result<Table> {
        let mut t = Table::new(&["change", "package", "bytes", "recipe", "because"]);
        let mut rows: Vec<(u8, u64, [String; 5])> = Vec::new();
        let (mut bytes, mut count, mut unknown, mut same) = (0u64, 0usize, 0usize, 0usize);
        for (name, p) in self.plan.clone() {
            if !p.perhaps {
                count += 1;
                match p.size() {
                    Some(n) => bytes += n,
                    None => unknown += 1,
                }
            }
            let was = old.and_then(|m| m.packages.get(&name));
            let recorded = p
                .data
                .as_ref()
                .and_then(|d| d.get("PV"))
                .map(str::to_string);
            let now = self.store(&p.pn).and_then(|ds| certain(ds, "PV"));
            let newer = match (recorded, now) {
                (Some(a), Some(b)) if a != b => Some(format!("version {a} is now {b}")),
                _ => None,
            };
            let (rank, change) = match (old, was, p.perhaps, &newer) {
                (_, None, true, _) => (2, "perhaps"),
                (Some(_), Some(_), _, Some(_)) => (1, "update"),
                (Some(_), Some(_), _, None) => {
                    same += 1;
                    continue;
                }
                (Some(_), None, false, _) => (0, "add"),
                _ => (0, "in"),
            };
            rows.push((
                rank,
                p.size().unwrap_or(0),
                [
                    change.into(),
                    name,
                    p.size().map_or_else(|| "-".into(), |n| n.to_string()),
                    p.pn.clone(),
                    newer.unwrap_or_else(|| because(&p.why)),
                ],
            ));
        }
        let mut before = 0u64;
        let mut unnamed = Vec::new();
        if let Some(m) = old {
            let data: Vec<(String, Option<Package>)> = m
                .packages
                .keys()
                .map(|n| {
                    let found = self.data.as_ref().and_then(|d| {
                        d.lookup(n)
                            .into_iter()
                            .map(|(p, _)| p)
                            .find(|p| p.runtime_name() == n)
                    });
                    (n.clone(), found)
                })
                .collect();
            for (name, p) in data {
                let size = p
                    .as_ref()
                    .and_then(|p| p.get("PKGSIZE")?.trim().parse::<u64>().ok());
                before += size.unwrap_or(0);
                if self.plan.contains_key(&name) {
                    continue;
                }
                // A library has another name in the recipe than on the target (`libc6` is
                // `glibc`), which only its package data tells.
                if p.is_none() {
                    unnamed.push(name);
                    continue;
                }
                rows.push((
                    1,
                    size.unwrap_or(0),
                    [
                        "remove".into(),
                        name,
                        size.map_or_else(|| "-".into(), |n| n.to_string()),
                        p.as_ref()
                            .and_then(|p| p.get("PN"))
                            .unwrap_or("-")
                            .to_string(),
                        "nothing found that needs it".into(),
                    ],
                ));
            }
        }
        rows.sort_by(|a, b| {
            (a.0, std::cmp::Reverse(a.1), &a.2[1]).cmp(&(b.0, std::cmp::Reverse(b.1), &b.2[1]))
        });
        let shown = if full { rows.len() } else { LIMIT };
        for (_, _, r) in rows.iter().take(shown) {
            t.row(&[&r[0], &r[1], &r[2], &r[3], &r[4]]);
        }
        if rows.len() > shown {
            let text: Vec<String> = rows.iter().map(|r| r.2.join("\t")).collect();
            let h = ctx.handles.put(
                HandleKind::Text,
                &format!("preview of {image}"),
                text.join("\n").as_bytes(),
            )?;
            t.limited(rows.len() - shown, shown);
            notes.push(format!(
                "note: all {} rows are stored under {h}: slice handle={h}",
                rows.len()
            ));
        }
        let more = if unknown > 0 {
            format!(", without {unknown} of unknown size")
        } else {
            String::new()
        };
        t.note(&match old {
            Some(m) => format!(
                "{image}: {count} packages, {bytes} bytes{more}; the last image has {}, {before} bytes ({})",
                m.packages.len(),
                m.shown
            ),
            None => format!(
                "{image}: {count} packages, {bytes} bytes{more}; there is no image to compare with"
            ),
        });
        if old.is_some() && same > 0 {
            t.note(&format!("{same} packages stay as they are"));
        }
        if !unnamed.is_empty() {
            t.note(&format!(
                "note: in the last image, but without package data that says which recipe made them, so not compared: {}",
                list(&unnamed)
            ));
        }
        Ok(t)
    }

    fn why(&mut self, name: &str, image: &str, notes: &mut Vec<String>) -> Result<Table> {
        logs::check_name("package", name)?;
        let runtime = match self.find(name) {
            Is::Package(r, ..) if self.plan.contains_key(&r) => r,
            _ => {
                return Err(Error::NotFound {
                    what: format!(
                        "{name} in the preview of {image}: nothing found that would install it"
                    ),
                });
            }
        };
        if runtime != name {
            notes.push(format!("note: {name} is installed as {runtime}"));
        }
        let mut t = Table::new(&["step", "package", "because", "loc"]);
        let mut chain: Vec<(String, Reason)> = Vec::new();
        let mut at = runtime.clone();
        while let Some(p) = self.plan.get(&at) {
            // A package taken out at the end may be a step; the chain ends there.
            if chain.iter().any(|(n, _)| *n == at) {
                break;
            }
            chain.push((at.clone(), p.why.clone()));
            match &p.why {
                Reason::Needed { by, .. } => at = by.clone(),
                Reason::Asked { .. } => break,
            }
        }
        for (i, (p, r)) in chain.iter().rev().enumerate() {
            let loc = self.loc(r);
            t.row(&[&(i + 1).to_string(), p, &because(r), &loc]);
        }
        let first = chain.first().map(|(_, r)| r.clone());
        let others: Vec<Reason> = self
            .reasons
            .get(&runtime)
            .into_iter()
            .flatten()
            .filter(|r| Some(*r) != first.as_ref())
            .cloned()
            .collect();
        for r in others.iter().take(super::MAX_ALSO) {
            let loc = self.loc(r);
            t.row(&["also", &runtime, &because(r), &loc]);
        }
        if others.len() > super::MAX_ALSO {
            notes.push(format!(
                "note: +{} more packages or variables ask for {runtime}",
                others.len() - super::MAX_ALSO
            ));
        }
        if self.plan.get(&runtime).is_some_and(|p| p.perhaps) {
            notes.push(format!(
                "note: perhaps: whether {runtime} is installed shows when what needs it is built"
            ));
        }
        Ok(t)
    }

    fn loc(&mut self, r: &Reason) -> String {
        let (by, var, name) = match r {
            Reason::Asked { loc, .. } => return loc.clone().unwrap_or_else(|| "-".into()),
            Reason::Needed { by, var, as_name } => (by, *var, as_name),
        };
        let Some(p) = self.plan.get(by).cloned() else {
            return "-".into();
        };
        let Some(ds) = self.store(&p.pn) else {
            return "-".into();
        };
        let need = if var == "DEPENDS" {
            supply::needs(ds)
        } else {
            supply::package_needs(ds, &p.package)
        };
        let Some(n) = need.iter().find(|n| n.name == *name) else {
            return "added by do_package".into();
        };
        if let Some(o) = &n.option {
            return ds
                .flag_history("PACKAGECONFIG", o)
                .last()
                .map_or_else(|| "-".into(), |(op, _)| op.loc.to_string());
        }
        origin(ds, &n.var, &n.written)
            .1
            .unwrap_or_else(|| "-".into())
    }

    fn remarks(&self, notes: &mut Vec<String>) {
        let pairs = |m: &BTreeMap<String, String>| {
            let all: Vec<String> = m.iter().map(|(a, b)| format!("{a} ({b})")).collect();
            list(&all)
        };
        if !self.nothing.is_empty() {
            notes.insert(
                0,
                format!(
                    "warning: nothing provides {}: the build would stop",
                    pairs(&self.nothing)
                ),
            );
        }
        if !self.not_made.is_empty() {
            notes.insert(
                0,
                format!(
                    "warning: the last build of the recipe made no such package, or an empty one: {}",
                    pairs(&self.not_made)
                ),
            );
        }
        if !self.left_out.is_empty() {
            notes.push(format!(
                "note: kept out by PACKAGE_EXCLUDE or BAD_RECOMMENDATIONS: {}",
                pairs(&self.left_out)
            ));
        }
        if !self.chosen.is_empty() {
            notes.push(format!(
                "note: several recipes provide these and no PREFERRED_RPROVIDER chooses: {}",
                pairs(&self.chosen)
            ));
        }
        if !self.unknown_words.is_empty() {
            let all: Vec<String> = self.unknown_words.iter().cloned().collect();
            notes.push(format!(
                "note: the dependencies of these depend on python that is not evaluated: {}",
                list(&all)
            ));
        }
        if self.plan.values().any(|p| p.data.is_some()) {
            notes.push("note: sizes and the dependencies do_package adds (shared libraries) are those of the last build of each recipe".into());
        }
    }
}

/// Why what the image asks for is not certain, the python of `image.bbclass` that
/// [`super::features`] stands for left out.
fn doubt(ws: &Workspace, ds: &DataStore) -> Option<String> {
    let known: Vec<String> = ds
        .replay()
        .anonymous
        .iter()
        .filter(|a| a.loc.path.ends_with("image.bbclass"))
        .filter(|a| source(ws, &a.loc).is_some_and(|s| s.contains("IMAGE_FEATURES_REPLACES_")))
        .map(|a| format!("anonymous python at {} may write IMAGE_FEATURES", a.loc))
        .collect();
    let read: &[&str] = if super::uses_features(ds) {
        &["IMAGE_INSTALL", "IMAGE_FEATURES"]
    } else {
        &["PACKAGE_INSTALL"]
    };
    read.iter()
        .flat_map(|v| ds.flag_causes(v))
        .find(|c| !known.contains(c))
}

/// The lines a location names.
fn source(ws: &Workspace, loc: &Loc) -> Option<String> {
    let path = ws.confine(&ws.abs_path(loc)?).ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let (start, end) = (loc.lines.start as usize, loc.lines.end as usize);
    let lines: Vec<&str> = text
        .lines()
        .skip(start.saturating_sub(1))
        .take((end + 1).saturating_sub(start))
        .collect();
    Some(lines.join("\n"))
}

/// The package of a recipe that has `name` in its `RPROVIDES`.
fn provider_package(ds: &DataStore, name: &str) -> Option<String> {
    let packages = ds.value("PACKAGES")?.text;
    let packages: Vec<&str> = packages.split_whitespace().collect();
    if packages.contains(&name) {
        return None;
    }
    packages
        .into_iter()
        .find(|p| {
            ds.value(&format!("RPROVIDES:{p}"))
                .is_some_and(|v| dep_names(&v.text).iter().any(|w| w == name))
        })
        .map(str::to_string)
}

/// A package that goes with another one and that no library dependency leads to.
fn beside(package: &str) -> bool {
    ["-dev", "-staticdev", "-dbg", "-src", "-doc", "-ptest"]
        .iter()
        .any(|end| package.ends_with(end))
}

/// A word of `DEPENDS` that is a recipe for the target, not a tool or the toolchain.
pub(super) fn for_the_target(name: &str) -> bool {
    !(name.starts_with("virtual/")
        || name.starts_with("nativesdk-")
        || name.ends_with("-native")
        || name.contains("-cross"))
}

pub(super) fn list(all: &[String]) -> String {
    let mut out = all
        .iter()
        .take(NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if all.len() > NAMES {
        out.push_str(&format!(", +{} more", all.len() - NAMES));
    }
    out
}
