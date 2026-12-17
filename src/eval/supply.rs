//! What every recipe of a configuration provides: whether a name in `DEPENDS`, `RDEPENDS` or
//! `RRECOMMENDS` is provided by anything, before a build finds out.
//!
//! BitBake 2.18.0: `lib/bb/cache.py` `CoreRecipeInfo.add_cacheData` collects, from every recipe
//! that is not skipped and each of its `BBCLASSEXTEND` variants, `PN` and `PROVIDES` (build
//! names), `PACKAGES` and `RPROVIDES` (runtime names) and `PACKAGES_DYNAMIC` (patterns);
//! `lib/bb/taskdata.py` `add_provider_internal` and `add_rprovider` fail with "Nothing PROVIDES"
//! / "Nothing RPROVIDES" for a name none of them has, unless `ASSUME_PROVIDED` matches it
//! (`re_match_strings`). `lib/bb/providers.py` `getRuntimeProviders` tries the patterns last.
//!
//! [`Supply::collect`] evaluates them all, on several threads. What python decides is kept as
//! not known: such a name is [`Found::Unsure`], never [`Found::Nothing`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};

use regex::Regex;

use super::providers::{Providers, recipes_using};
use super::variant::{self, ClassExtend};
use super::{DataStore, Target, evaluate};
use crate::index::{Index, query, query::RecipeRow};
use crate::parse::words;
use crate::types::FileKind;
use crate::workspace::Workspace;
use crate::{Error, Result};

/// How a recipe note begins when the recipe is skipped for certain (`replay::skip_reasons`).
const SKIPPED: &str = "note: BitBake would skip this recipe: ";

/// Whether something provides a name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// By a recipe, or `ASSUME_PROVIDED` (the build host has it).
    Yes,
    /// Only by recipes with `LICENSE_FLAGS` that no word of `LICENSE_FLAGS_ACCEPTED` resembles:
    /// one of them. BitBake skips it unless the flags are accepted (`base.bbclass`).
    Restricted {
        recipe: String,
        flags: String,
    },
    /// Only by recipes BitBake skips: one of them, and why.
    Skipped {
        recipe: String,
        why: String,
    },
    /// Nothing seen provides it, but this recipe's list depends on python.
    Unsure {
        recipe: String,
    },
    Nothing,
}

/// The recipes (`PN`, sorted) that provide a name, and how that is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum By {
    /// They name it.
    Name(Vec<String>),
    /// A `PACKAGES_DYNAMIC` pattern matches: the package may not exist.
    Pattern(Vec<String>),
    /// What they provide depends on python.
    Perhaps(Vec<String>),
    Nothing,
}

#[derive(Debug, Default)]
struct Names {
    exact: HashMap<String, Vec<usize>>,
    patterns: Vec<(Regex, usize)>,
    /// Names python may add.
    maybe: HashMap<String, Vec<usize>>,
    /// Names a list that is not known completely may have: what a word with an unknown part
    /// matches, and for python any name with the recipe's `BPN` as a part, as packages and provided
    /// names are named. (tests/supply_live.rs: none of the 12,700 names OE-core and
    /// meta-openembedded depend on breaks that.)
    unsure: Vec<(Regex, usize)>,
}

#[derive(Debug)]
struct Recipe {
    pn: String,
    skip: Option<String>,
    license_flags: Option<String>,
    /// The words of `DEPENDS`.
    build: Vec<String>,
}

/// One name a recipe depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub name: String,
    /// What the recipe's class extension may make of it instead (the value is not certain).
    pub or: Option<String>,
    /// `RDEPENDS` or `RRECOMMENDS`, not `DEPENDS`.
    pub runtime: bool,
    /// The variable, and for a selected option its `PACKAGECONFIG` flag.
    pub var: String,
    pub option: Option<String>,
    /// The word as it stands in the value.
    pub written: String,
}

#[derive(Debug, Default)]
pub struct Supply {
    recipes: Vec<Recipe>,
    build: Names,
    run: Names,
    /// Which recipes need a name, by whether it is a runtime one.
    users: HashMap<(bool, String), Vec<usize>>,
    assumed: Vec<String>,
    /// Recipes and variants that could not be evaluated.
    pub failed: Vec<String>,
}

/// What one recipe or variant gives and needs.
pub struct Gives {
    pn: String,
    bpn: String,
    skip: Option<String>,
    license_flags: Option<String>,
    needs: Vec<Need>,
    build: List,
    run: List,
    dynamic: List,
}

/// The words of one or more lists.
#[derive(Debug, Default)]
struct List {
    known: Vec<String>,
    /// Words python may add.
    maybe: Vec<String>,
    /// Words with a part that is not known.
    partial: Vec<String>,
    /// Python may add others.
    open: bool,
}

impl List {
    /// The words of `name`; `split` takes the value apart.
    fn read(&mut self, ds: &DataStore, name: &str, split: fn(&str) -> Vec<String>) {
        let by_python = ds
            .replay()
            .python_vars
            .contains(super::datastore::base_of(name));
        let Some(v) = ds.value(name) else {
            self.open |= by_python;
            return;
        };
        let certain = !v.unevaluated_python && v.unresolved.is_empty() && !by_python;
        // The filter of a class extension is applied to certain values only.
        let filter = if certain { None } else { ds.var_filter(name) };
        let map = |w: String| match filter {
            Some(f) => f.map_word(&w),
            None => Some(w),
        };
        let variant = ds.replay().variant.as_ref().filter(|_| !certain);
        let renamed = |w: &str| variant.and_then(|v| renamed(v, w));
        let mut explained = false;
        for w in split(&v.text) {
            if !words::is_unevaluated(&w) {
                self.maybe.extend(renamed(&w));
                self.known.extend(map(w));
            } else if words::is_reference(&w) {
                let (names, all) = may_be(ds, &w);
                self.maybe.extend(names.iter().filter_map(|w| renamed(w)));
                self.maybe.extend(names.into_iter().filter_map(map));
                self.open |= !all;
                explained = true;
            } else {
                self.partial.push(w);
                explained = true;
            }
        }
        self.open |= by_python || !(certain || explained);
    }
}

/// The words a `${...}` may give: the strings in it and the values of the variables it names,
/// to the third level. Whether these are all it may give: so for a `bb.utils.contains`, whose
/// result is one of its arguments.
fn may_be(ds: &DataStore, reference: &str) -> (Vec<String>, bool) {
    fn add(ds: &DataStore, text: &str, level: u8, out: &mut Vec<String>) -> bool {
        let mut all = text.starts_with("${@bb.utils.contains");
        for quoted in text.split(['\'', '"']).skip(1).step_by(2) {
            let value = ds.value(quoted.trim()).map(|v| v.text);
            for w in words::words(value.as_deref().unwrap_or(quoted)) {
                if !words::is_unevaluated(w) {
                    out.push(w.to_string());
                } else if words::is_reference(w) && level < 3 {
                    all &= add(ds, w, level + 1, out);
                } else {
                    all = false;
                }
            }
        }
        all
    }
    let mut out = Vec::new();
    let all = add(ds, reference, 1, &mut out);
    (out, all)
}

impl Supply {
    /// Evaluates every recipe for `machine` and its variants. The index must be fresh.
    pub fn collect(index: &Index, ws: &Workspace, machine: Option<&str>) -> Result<Supply> {
        Supply::of(index, ws, machine, &query::all_recipes(index)?)
    }

    /// Only the recipes that are likely to provide `needs`: [`Found::Yes`] is certain, anything
    /// else is not an answer.
    pub fn near(
        index: &Index,
        ws: &Workspace,
        machine: Option<&str>,
        needs: &[&Need],
    ) -> Result<Supply> {
        let mut files: Vec<RecipeRow> = Vec::new();
        let mut add = |rows: Vec<RecipeRow>| {
            for r in rows {
                if !files.iter().any(|f| f.file.id == r.file.id) {
                    files.push(r);
                }
            }
        };
        let names: BTreeSet<(bool, &str)> = needs
            .iter()
            .flat_map(|n| {
                std::iter::once(&n.name)
                    .chain(&n.or)
                    .map(|name| (n.runtime, name.as_str()))
            })
            .collect();
        for (runtime, name) in names {
            let mut bases = vec![name.to_string()];
            bases.extend(variant::name_forms(name).into_iter().map(|(b, _)| b));
            if !runtime {
                bases.extend(variant::provides_forms(name).into_iter().map(|(b, _)| b));
            }
            for base in bases {
                if runtime {
                    // `curl-dev` is most often a package of curl.
                    let ends = base.match_indices('-').map(|(i, _)| i);
                    for end in ends.chain([base.len()]) {
                        add(query::find_recipes(index, &base[..end])?);
                    }
                } else {
                    for f in query::files_providing(index, &base)? {
                        // A class or an include names it for many recipes: the full
                        // collection then.
                        if matches!(f.kind, FileKind::Recipe | FileKind::Append) {
                            add(recipes_using(index, &f)?);
                        }
                    }
                }
            }
        }
        Supply::of(index, ws, machine, &files)
    }

    fn of(
        index: &Index,
        ws: &Workspace,
        machine: Option<&str>,
        files: &[RecipeRow],
    ) -> Result<Supply> {
        // Fills the configuration cache the threads share.
        let p = Providers::new(index, ws, machine, None)?;
        let words_of = |name: &str| -> Vec<String> {
            p.config()
                .value(name)
                .map(|v| v.text.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default()
        };
        let accepted = words_of("LICENSE_FLAGS_ACCEPTED");
        let mut out = Supply {
            assumed: words_of("ASSUME_PROVIDED"),
            ..Supply::default()
        };
        let path = index.path();
        let next = AtomicUsize::new(0);
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .clamp(1, 16)
            .min(files.len().max(1));
        let parts: Vec<Result<(Vec<Gives>, Vec<String>)>> = std::thread::scope(|s| {
            let workers: Vec<_> = (0..threads)
                .map(|_| {
                    s.spawn(|| {
                        let index = Index::open_read_only(path, std::time::Duration::from_secs(5))?;
                        let (mut gives, mut failed) = (Vec::new(), Vec::new());
                        while let Some(f) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                            let name = format!("{}:{}", f.file.layer, f.file.path.display());
                            one(&index, ws, machine, &name, &mut gives, &mut failed);
                        }
                        Ok((gives, failed))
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
        for part in parts {
            let (gives, failed) = part?;
            out.failed.extend(failed);
            for mut g in gives {
                g.license_flags = g.license_flags.filter(|flags| {
                    !flags.split_whitespace().any(|f| {
                        accepted
                            .iter()
                            .any(|a| a.starts_with(f) || f.starts_with(a.as_str()))
                    })
                });
                out.add(g);
            }
        }
        Ok(out)
    }

    fn add(&mut self, g: Gives) {
        let at = self.recipes.len();
        self.recipes.push(Recipe {
            pn: g.pn,
            skip: g.skip,
            license_flags: g.license_flags,
            build: g
                .needs
                .iter()
                .filter(|n| !n.runtime)
                .map(|n| n.name.clone())
                .collect(),
        });
        for n in g.needs.into_iter().filter(|n| n.or.is_none()) {
            self.users.entry((n.runtime, n.name)).or_default().push(at);
        }
        let related = Regex::new(&format!(
            "(?:^|[^a-z0-9])(?:lib)?{}(?:$|[^a-z])",
            regex::escape(&g.bpn)
        ))
        .ok();
        for (names, list) in [(&mut self.build, g.build), (&mut self.run, g.run)] {
            for w in list.known {
                names.exact.entry(w).or_default().push(at);
            }
            for w in list.maybe {
                names.maybe.entry(w).or_default().push(at);
            }
            names
                .unsure
                .extend(list.partial.iter().filter_map(|w| Some((wild(w)?, at))));
            if list.open {
                names.unsure.extend(related.clone().map(|r| (r, at)));
            }
        }
        for w in g.dynamic.known {
            // `pat_key.replace(r'+', r"\+")`, then `re.match`.
            match Regex::new(&format!("^(?:{})", w.replace('+', r"\+"))) {
                Ok(r) => self.run.patterns.push((r, at)),
                // Not a pattern Rust has (a lookahead): known up to its first special character.
                Err(_) => {
                    let literal: String = w
                        .trim_start_matches('^')
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
                        .collect();
                    let r = Regex::new(&format!("^{}", regex::escape(&literal)));
                    self.run.unsure.extend(r.ok().map(|r| (r, at)));
                }
            }
        }
        if g.dynamic.open || !(g.dynamic.maybe.is_empty() && g.dynamic.partial.is_empty()) {
            self.run.unsure.extend(related.map(|r| (r, at)));
        }
    }

    /// Whether something provides `need`, by either name.
    pub fn need(&self, need: &Need) -> Found {
        let one = |n: &str| {
            if need.runtime {
                self.run(n)
            } else {
                self.build(n)
            }
        };
        let found = one(&need.name);
        match need.or.as_deref().map(one) {
            Some(or) if rank(&or) < rank(&found) => or,
            _ => found,
        }
    }

    /// The recipes that need `name` and that BitBake does not skip, sorted.
    pub fn users(&self, runtime: bool, name: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .users
            .get(&(runtime, name.to_string()))
            .into_iter()
            .flatten()
            .filter_map(|i| self.recipes.get(*i))
            .filter(|r| r.skip.is_none() && r.license_flags.is_none())
            .map(|r| r.pn.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The recipes that provide a package or runtime name, as `getRuntimeProviders` finds them:
    /// `PACKAGES` and `RPROVIDES` first, else `PACKAGES_DYNAMIC`.
    ///
    /// For a name of the target, none of the tools' and the SDK's recipes: their names have a
    /// prefix or a suffix, which a list that depends on python misses.
    pub fn runtime_providers(&self, name: &str) -> By {
        let keep = |by: Vec<String>| -> Vec<String> {
            by.into_iter()
                .filter(|pn| for_the_target(pn) || !for_the_target(name))
                .collect()
        };
        match self.by(&self.run, name) {
            By::Name(p) if !keep(p.clone()).is_empty() => By::Name(keep(p)),
            By::Pattern(p) if !keep(p.clone()).is_empty() => By::Pattern(keep(p)),
            By::Nothing => By::Nothing,
            // What names it for certain is not of the target: another may still be it.
            _ => {
                let perhaps = keep(self.perhaps(&self.run, name));
                if perhaps.is_empty() {
                    By::Nothing
                } else {
                    By::Perhaps(perhaps)
                }
            }
        }
    }

    /// The recipes that provide a word of `DEPENDS`.
    pub fn build_providers(&self, name: &str) -> By {
        self.by(&self.build, name)
    }

    fn by(&self, names: &Names, name: &str) -> By {
        let pns = |at| self.pns(at);
        let exact = pns(names.exact.get(name).cloned().unwrap_or_default());
        if !exact.is_empty() {
            return By::Name(exact);
        }
        let dynamic = pns(matching(&names.patterns, name));
        if !dynamic.is_empty() {
            return By::Pattern(dynamic);
        }
        let maybe = self.perhaps(names, name);
        if maybe.is_empty() {
            By::Nothing
        } else {
            By::Perhaps(maybe)
        }
    }

    /// The recipes that may provide `name` by python.
    fn perhaps(&self, names: &Names, name: &str) -> Vec<String> {
        let mut at = names.maybe.get(name).cloned().unwrap_or_default();
        at.extend(matching(&names.unsure, name));
        self.pns(at)
    }

    /// The names of the recipes BitBake does not skip, sorted.
    fn pns(&self, at: Vec<usize>) -> Vec<String> {
        let mut out: Vec<String> = at
            .into_iter()
            .filter_map(|i| self.recipes.get(i))
            .filter(|r| r.skip.is_none() && r.license_flags.is_none())
            .map(|r| r.pn.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The recipes a build of `start` needs built, itself included: through `DEPENDS`, with the
    /// recipe `choose` takes when several provide a name. Then the names nothing provides, with
    /// a recipe that asks for each.
    pub fn build_closure(
        &self,
        start: impl IntoIterator<Item = String>,
        choose: impl Fn(&str, &[String]) -> Option<String>,
    ) -> (BTreeSet<String>, BTreeMap<String, String>) {
        let mut missing = BTreeMap::new();
        let mut needs: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for r in self.recipes.iter().filter(|r| r.skip.is_none()) {
            needs
                .entry(&r.pn)
                .or_default()
                .extend(r.build.iter().map(String::as_str));
        }
        let mut out = BTreeSet::new();
        let mut queue: Vec<String> = start.into_iter().collect();
        while let Some(pn) = queue.pop() {
            if !out.insert(pn.clone()) {
                continue;
            }
            for name in needs.get(pn.as_str()).into_iter().flatten() {
                let by = match self.build_providers(name) {
                    By::Name(p) | By::Pattern(p) => p,
                    By::Perhaps(_) => continue,
                    By::Nothing => {
                        missing
                            .entry(name.to_string())
                            .or_insert_with(|| pn.clone());
                        continue;
                    }
                };
                queue.extend(choose(name, &by).filter(|p| !out.contains(p)));
            }
        }
        (out, missing)
    }

    /// Whether a recipe of this name is there and not skipped.
    pub fn has_recipe(&self, pn: &str) -> bool {
        self.recipes
            .iter()
            .any(|r| r.pn == pn && r.skip.is_none() && r.license_flags.is_none())
    }

    /// The names recipes need that `pattern` (`PACKAGES_DYNAMIC`) matches.
    pub fn needed_like(&self, pattern: &str) -> Vec<String> {
        let Ok(r) = Regex::new(&format!("^(?:{})", pattern.replace('+', r"\+"))) else {
            return Vec::new();
        };
        self.users
            .keys()
            .filter(|(runtime, name)| *runtime && r.is_match(name))
            .map(|(_, name)| name.clone())
            .collect()
    }

    /// A word of `DEPENDS`.
    pub fn build(&self, name: &str) -> Found {
        self.find(&self.build, name)
    }

    /// A word of `RDEPENDS` or `RRECOMMENDS`.
    pub fn run(&self, name: &str) -> Found {
        self.find(&self.run, name)
    }

    fn find(&self, names: &Names, name: &str) -> Found {
        if self.assumed.iter().any(|a| assumed(a, name)) {
            return Found::Yes;
        }
        let exact = names.exact.get(name).into_iter().flatten().copied();
        let matching = |list: &[(Regex, usize)]| -> Vec<usize> {
            list.iter()
                .filter(|(r, _)| r.is_match(name))
                .map(|(_, at)| *at)
                .collect()
        };
        let mut by: Vec<&Recipe> = exact.filter_map(|i| self.recipes.get(i)).collect();
        if !by.iter().any(|r| r.skip.is_none()) {
            by.extend(
                matching(&names.patterns)
                    .into_iter()
                    .filter_map(|i| self.recipes.get(i)),
            );
        }
        if by
            .iter()
            .any(|r| r.skip.is_none() && r.license_flags.is_none())
        {
            return Found::Yes;
        }
        let maybe = names.maybe.get(name).into_iter().flatten().copied();
        let unsure = maybe
            .chain(matching(&names.unsure))
            .filter_map(|i| self.recipes.get(i))
            .find(|r| r.skip.is_none());
        if let Some(r) = unsure {
            return Found::Unsure {
                recipe: r.pn.clone(),
            };
        }
        if let Some((r, flags)) = by
            .iter()
            .filter(|r| r.skip.is_none())
            .find_map(|r| Some((r, r.license_flags.as_ref()?)))
        {
            return Found::Restricted {
                recipe: r.pn.clone(),
                flags: flags.clone(),
            };
        }
        match by.into_iter().find_map(|r| Some((r, r.skip.as_ref()?))) {
            Some((r, why)) => Found::Skipped {
                recipe: r.pn.clone(),
                why: why.clone(),
            },
            None => Found::Nothing,
        }
    }
}

/// The best answer first.
fn rank(f: &Found) -> u8 {
    match f {
        Found::Yes => 0,
        Found::Restricted { .. } => 1,
        Found::Unsure { .. } => 2,
        Found::Skipped { .. } => 3,
        Found::Nothing => 4,
    }
}

/// One entry of `ASSUME_PROVIDED` (`re_match_strings`).
fn assumed(entry: &str, name: &str) -> bool {
    if entry.starts_with('^') || entry.ends_with('$') {
        Regex::new(&format!("^(?:{entry})")).is_ok_and(|r| r.is_match(name))
    } else {
        entry == name
    }
}

/// A word with each `${...}` standing for anything.
fn wild(word: &str) -> Option<Regex> {
    let mut out = String::from("^");
    let mut rest = word.trim_start_matches('^');
    while let Some(i) = rest.find("${") {
        out.push_str(&regex::escape(&rest[..i]));
        out.push_str(".*");
        let mut depth = 0usize;
        let end = rest[i..].char_indices().find_map(|(j, c)| {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i + j + 1);
                    }
                }
                _ => {}
            }
            None
        });
        rest = end.map_or("", |e| &rest[e..]);
    }
    out.push_str(&regex::escape(rest));
    out.push('$');
    Regex::new(&out).ok()
}

/// The reason BitBake skips the recipe for, when that is certain.
pub fn skip_reason(ds: &DataStore) -> Option<String> {
    ds.replay()
        .target_notes
        .iter()
        .find_map(|n| n.strip_prefix(SKIPPED))
        .map(|n| {
            n.split(" (decided from static values")
                .next()
                .unwrap_or(n)
                .replace("; decided from static values)", ")")
        })
}

fn one(
    index: &Index,
    ws: &Workspace,
    machine: Option<&str>,
    file: &str,
    gives: &mut Vec<Gives>,
    failed: &mut Vec<String>,
) {
    let target = |recipe: String| Target {
        recipe: Some(recipe),
        machine: machine.map(str::to_string),
        ..Target::default()
    };
    let Ok(ds) = evaluate(index, ws, &target(file.to_string())) else {
        failed.push(file.to_string());
        return;
    };
    gives.push(of(&ds));
    let extend = ds
        .value("BBCLASSEXTEND")
        .map(|v| v.text)
        .unwrap_or_default();
    for word in words::known_words(&extend) {
        let name = format!("{}{file}", ClassExtend::new(word).virtual_prefix());
        match evaluate(index, ws, &target(name.clone())) {
            Ok(ds) => gives.push(of(&ds)),
            // `devupstream` gives the recipe's own names again, from another source.
            Err(_) if word.starts_with("devupstream:") => {}
            Err(_) => failed.push(name),
        }
    }
}

/// The words of `DEPENDS`, of `RDEPENDS` and `RRECOMMENDS` of the recipe's packages, and what
/// the selected `PACKAGECONFIG` options add to them (`base.bbclass`, anonymous python that is not
/// run). Words that are not known are left out.
pub fn needs(ds: &DataStore) -> Vec<Need> {
    let packages = ds.value("PACKAGES").map(|v| v.text).unwrap_or_default();
    let packages = words::known_words(&packages);
    needs_of(ds, &packages, true, true)
}

/// What one package of the recipe needs at run time.
pub fn package_needs(ds: &DataStore, package: &str) -> Vec<Need> {
    let main = ds.value("PN").is_some_and(|v| v.text == package);
    let mut out = needs_of(ds, &[package], main, false);
    out.retain(|n| n.runtime);
    out
}

/// `options`: also what the selected `PACKAGECONFIG` options need (`RDEPENDS:${PN}`).
fn needs_of(ds: &DataStore, packages: &[&str], options: bool, build: bool) -> Vec<Need> {
    let mut out: Vec<Need> = Vec::new();
    let mut add = |var: &str, option: Option<&str>, text: &str, certain: bool| {
        let filter = if certain { None } else { ds.var_filter(var) };
        let variant = ds.replay().variant.as_ref();
        for w in words::dep_words(text) {
            if words::is_unevaluated(&w) {
                continue;
            }
            let name = match filter {
                Some(f) => match f.map_word(&w) {
                    Some(n) => n,
                    None => continue,
                },
                None => w.clone(),
            };
            let or = variant
                .filter(|_| !certain && filter.is_none())
                .and_then(|v| renamed(v, &w));
            let runtime = !var.starts_with("DEPENDS");
            if !out.iter().any(|n| n.name == name && n.runtime == runtime) {
                out.push(Need {
                    name,
                    or,
                    runtime,
                    var: var.to_string(),
                    option: option.map(str::to_string),
                    written: w,
                });
            }
        }
    };
    let names = ["DEPENDS", "RDEPENDS", "RRECOMMENDS"]
        .into_iter()
        .filter(|n| build || *n != "DEPENDS")
        .map(str::to_string)
        .chain(
            packages
                .iter()
                .flat_map(|p| [format!("RDEPENDS:{p}"), format!("RRECOMMENDS:{p}")]),
        );
    // First, so that a name is reported at its option.
    let selected = ds
        .value("PACKAGECONFIG")
        .filter(|_| options)
        .map(|v| v.text)
        .unwrap_or_default();
    for option in words::known_words(&selected) {
        let Some(v) = ds.flag("PACKAGECONFIG", option) else {
            continue;
        };
        let fields = words::comma_fields(&v.text);
        // `<with>,<without>,<DEPENDS>,<RDEPENDS>,<RRECOMMENDS>,<conflicts>`
        for (i, var) in [(2, "DEPENDS"), (3, "RDEPENDS"), (4, "RRECOMMENDS")] {
            if let Some(f) = fields.get(i) {
                add(var, Some(option), f, false);
            }
        }
    }
    for name in names {
        if let Some(v) = ds.value(&name) {
            let certain = !v.unevaluated_python && v.unresolved.is_empty();
            add(&name, None, &v.text, certain);
        }
    }
    out
}

/// The recipes whose pattern matches `name`.
fn matching(list: &[(Regex, usize)], name: &str) -> Vec<usize> {
    list.iter()
        .filter(|(r, _)| r.is_match(name))
        .map(|(_, at)| *at)
        .collect()
}

/// Whether a recipe, package or dependency is for the target, not a tool or the toolchain.
pub fn for_the_target(name: &str) -> bool {
    !(name.starts_with("virtual/")
        || name.starts_with("nativesdk-")
        || name.ends_with("-native")
        // A package of such a recipe: `m4-native-dev`.
        || name.contains("-native-")
        || name.contains("-cross")
        || name.starts_with("cross-"))
}

/// What a class extension makes of a name: `libssp` in nativesdk-gcc-runtime is
/// `nativesdk-libssp`.
fn renamed(ext: &ClassExtend, word: &str) -> Option<String> {
    match word.strip_prefix("virtual/") {
        Some(rest) => Some(format!("virtual/{}", ext.variant_name(rest)?)),
        None => ext.variant_name(word),
    }
}

/// What an evaluated recipe gives, for comparing two versions of it.
pub fn gives(ds: &DataStore) -> Gives {
    of(ds)
}

impl Gives {
    /// The names (`true`: runtime) and `PACKAGES_DYNAMIC` patterns `self` gives and `after` does
    /// not. A recipe that is skipped gives nothing. What python may still add is not listed.
    pub fn lost(&self, after: Option<&Gives>) -> (Vec<(bool, String)>, Vec<String>) {
        if self.skip.is_some() {
            return (Vec::new(), Vec::new());
        }
        let after = after.filter(|a| a.skip.is_none());
        let gone = |before: &List, after: Option<&List>| -> Vec<String> {
            before
                .known
                .iter()
                .filter(|w| {
                    after.is_none_or(|a| !a.open && !a.known.contains(w) && !a.maybe.contains(w))
                })
                .cloned()
                .collect()
        };
        let mut names: Vec<(bool, String)> = Vec::new();
        for (runtime, list) in [
            (false, gone(&self.build, after.map(|a| &a.build))),
            (true, gone(&self.run, after.map(|a| &a.run))),
        ] {
            names.extend(list.into_iter().map(|n| (runtime, n)));
        }
        (names, gone(&self.dynamic, after.map(|a| &a.dynamic)))
    }
}

fn of(ds: &DataStore) -> Gives {
    let text = |name: &str| ds.value(name).map(|v| v.text).unwrap_or_default();
    let plain = |t: &str| words::words(t).into_iter().map(str::to_string).collect();
    let pn = text("PN");
    let mut build = List::default();
    build.read(ds, "PROVIDES", plain);
    if words::is_unevaluated(&pn) {
        build.partial.push(pn.clone());
    } else {
        build.known.push(pn.clone());
    }
    let mut run = List::default();
    run.read(ds, "PACKAGES", plain);
    run.read(ds, "RPROVIDES", words::dep_words);
    // Set under the names as written, which a class filter changes when PACKAGES is read.
    let packages = words::words(&text("PACKAGES"))
        .into_iter()
        .map(str::to_string)
        .chain(run.known.clone())
        .collect::<BTreeSet<_>>();
    for p in packages {
        run.read(ds, &format!("RPROVIDES:{p}"), words::dep_words);
    }
    // Python that writes `RPROVIDES:<package>` for a package it works out, as mesa.inc does:
    // the value may not be there at all, and the names are among the function's strings.
    for a in &ds.replay().anonymous {
        if a.returns_early.is_none() {
            run.maybe.extend(a.provided_words.iter().cloned());
        }
    }
    let mut dynamic = List::default();
    dynamic.read(ds, "PACKAGES_DYNAMIC", plain);
    Gives {
        bpn: text("BPN"),
        skip: skip_reason(ds),
        license_flags: ds
            .value("LICENSE_FLAGS")
            .map(|v| v.text.trim().to_string())
            .filter(|t| !t.is_empty()),
        needs: needs(ds),
        pn,
        build,
        run,
        dynamic,
    }
}
