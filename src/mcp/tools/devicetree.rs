//! Tool `devicetree`: the device trees a machine builds, the files one is made of, and what
//! sets a node: every statement about it, with the layer file, the patch or the line of the
//! kernel source it is in. See docs/mcp-tools.md and bitbake-semantics.md ("Device trees").
//!
//! Which trees: `KERNEL_DEVICETREE` of the kernel (kernel-devicetree.bbclass), and the sources
//! of recipes with devicetree.bbclass. The sources are read where the build reads them (the
//! unpacked kernel), except files of `SRC_URI`: those are read in the layer, where they are
//! edited. They are compiled by `timber-core`, as `cpp` and `dtc` do. Nothing is built.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;
use timber_core::vfs::MemVfs;
use timber_core::{NodeId, Tree, dts, format, kbuild, overlay};

use super::image::{certain, origin};
use super::recipe::{SourceFile, source_files};
use super::{kconfig, pkgdata, var};
use crate::bitbake::devicetree::Sources;
use crate::bitbake::patches::{self, FilePatch};
use crate::error::{Error, Result};
use crate::eval::{self, DataStore, Target};
use crate::index::query;
use crate::mcp::Ctx;
use crate::render::{self, Format, Table};

/// Problems, children and the like named before the rest are counted.
const MAX_NAMED: usize = 8;

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct Args {
    /// What sets this node: a path, label, alias, or part of a name or `compatible`.
    pub node: Option<String>,
    /// One tree, e.g. `imx8mp-evk.dtb`; alone: the files it is made of.
    pub tree: Option<String>,
    /// Default: the kernel, and the recipe preferred for `virtual/dtb`.
    pub recipe: Option<String>,
    /// Default: `MACHINE` from local.conf.
    pub machine: Option<String>,
    /// Output budget in tokens (default 600).
    pub budget_tokens: Option<usize>,
    /// `text` (default) or `json`.
    pub format: Option<Format>,
}

pub async fn run(ctx: &Ctx, args: Args) -> Result<String> {
    let given = |a: &Option<String>| {
        a.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let (node, tree) = (given(&args.node), given(&args.tree));
    let machine = args.machine.as_deref();
    let mut index = ctx.index.lock().await;
    let report = index.refresh(&ctx.workspace)?;
    let mut notes = Vec::new();
    let recipes = match given(&args.recipe) {
        Some(r) if r != kconfig::KERNEL => vec![r],
        Some(_) => vec![kconfig::kernel_recipe(&index, &ctx.workspace, machine)?],
        None => {
            let mut all = vec![kconfig::kernel_recipe(&index, &ctx.workspace, machine)?];
            let config = eval::evaluate(
                &index,
                &ctx.workspace,
                &Target {
                    machine: machine.map(str::to_string),
                    ..Target::default()
                },
            )?;
            if let Some(r) = certain(&config, "PREFERRED_PROVIDER_virtual/dtb") {
                all.push(r);
            }
            let others: BTreeSet<String> = query::inheritors(&index, "devicetree", true)?
                .into_iter()
                .filter_map(|u| u.file.pn)
                .filter(|pn| !all.contains(pn))
                .collect();
            if !others.is_empty() {
                notes.push(format!(
                    "note: recipes with device trees of their own, not listed here: {}; recipe=<name> shows them",
                    some(others.iter())
                ));
            }
            all
        }
    };
    let mut stores = Vec::new();
    for r in &recipes {
        let target = var::recipe_target(&index, Some(r), machine, None)?;
        stores.push((r, eval::evaluate(&index, &ctx.workspace, &target)?));
    }
    drop(index);

    let mut groups = Vec::new();
    for (r, ds) in &stores {
        groups.push(Group::read(ctx, ds, r)?);
    }
    let mut t = match (&node, &tree) {
        (None, None) => list(&groups),
        (None, Some(tree)) => {
            let (g, b) = pick(&groups, tree)?;
            made_of(g, &b)?
        }
        (Some(node), Some(tree)) => {
            let (g, b) = pick(&groups, tree)?;
            show_node(&[(g, &b)], node)?
        }
        (Some(node), None) => {
            let all: Vec<(&Group, &Board)> = groups
                .iter()
                .flat_map(|g| g.boards.iter().map(move |b| (g, b)))
                .filter(|(_, b)| b.source.is_some())
                .collect();
            if all.is_empty() {
                return Err(Error::NotFound {
                    what: format!(
                        "a device tree to look in: {}",
                        groups
                            .iter()
                            .flat_map(|g| &g.notes)
                            .map(|n| n.split_once(": ").map_or(n.as_str(), |(_, n)| n))
                            .collect::<Vec<_>>()
                            .join("; ")
                    ),
                });
            }
            show_node(&all, node)?
        }
    };
    let mut said = BTreeSet::new();
    for n in groups.iter().flat_map(|g| &g.notes).chain(&notes) {
        if said.insert(n) {
            t.note(n);
        }
    }
    t.note(&format!(
        "note: {} for MACHINE={}",
        recipes.join(", "),
        stores
            .first()
            .and_then(|(_, ds)| ds.value("MACHINE"))
            .map(|v| v.text)
            .unwrap_or_default()
    ));
    if let Some(line) = render::freshness_line(&report) {
        t.note(&line);
    }
    let budget = args
        .budget_tokens
        .unwrap_or(ctx.config.output.budget_tokens);
    Ok(t.render_as(args.format.unwrap_or_default(), budget))
}

/// The first names, and how many more there are.
fn some<T: AsRef<str>>(names: impl Iterator<Item = T>) -> String {
    let all: Vec<T> = names.collect();
    let mut out = all
        .iter()
        .take(MAX_NAMED)
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(", ");
    if all.len() > MAX_NAMED {
        out.push_str(&format!(" and {} more", all.len() - MAX_NAMED));
    }
    out
}

/// Without the `${...}` that were not evaluated, and the words they are part of.
fn without_references(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("${") {
        let start = rest[..i].rfind(char::is_whitespace).map_or(0, |s| s + 1);
        out.push_str(&rest[..start]);
        let mut depth = 0usize;
        let end = rest[i..].find(|c| {
            depth = (depth + usize::from(c == '{')).saturating_sub(usize::from(c == '}'));
            c == '}' && depth == 0
        });
        rest = end.map_or("", |e| &rest[i + e + 1..]);
        rest = rest.find(char::is_whitespace).map_or("", |s| &rest[s..]);
    }
    out.push_str(rest);
    out
}

/// `a/b/../c` as `a/c`.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// A tree that is built.
#[derive(Clone)]
struct Board {
    /// As it is installed: `freescale/imx8mp-evk.dtb`.
    name: String,
    /// Where the build reads its source; `None` when there is none.
    source: Option<PathBuf>,
    /// Overlays the build applies to it.
    overlays: Vec<PathBuf>,
    /// Compiled with `-@`.
    symbols: bool,
    /// The statement that names it.
    loc: Option<String>,
}

struct Patch {
    name: String,
    files: Vec<FilePatch>,
}

/// A recipe's device trees and where their files come from.
struct Group<'a> {
    ctx: &'a Ctx,
    recipe: String,
    boards: Vec<Board>,
    /// The source directory, which the files of `SRC_URI` are unpacked or copied into.
    source: PathBuf,
    /// The kernel's directory of device tree sources.
    kernel_dts: Option<PathBuf>,
    /// A short name for a directory in pointers.
    short: Option<(&'static str, PathBuf)>,
    /// The device tree files of `SRC_URI`, by file name, and the statements naming them.
    layer: BTreeMap<String, (PathBuf, Option<String>)>,
    patches: Vec<Patch>,
    dirs: Vec<PathBuf>,
    defines: Vec<(String, String)>,
    notes: Vec<String>,
}

fn is_source(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "dts" | "dtsi" | "dtso" | "h"))
}

fn files_below(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let mut here: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    here.sort();
    for p in here {
        if p.is_symlink() {
            continue;
        }
        if p.is_dir() && depth > 0 {
            files_below(&p, depth - 1, out);
        } else if is_source(&p) {
            out.push(p);
        }
    }
}

impl<'a> Group<'a> {
    fn read(ctx: &'a Ctx, ds: &DataStore, recipe: &str) -> Result<Group<'a>> {
        let inherits = |name: &str| {
            ds.files()
                .iter()
                .any(|f| f.loc.path.file_name().is_some_and(|n| n == name))
        };
        let own = inherits("devicetree.bbclass");
        if !own && !inherits("kernel.bbclass") {
            return Err(Error::Invalid {
                msg: format!(
                    "{recipe} builds no device trees: it inherits neither kernel nor devicetree"
                ),
            });
        }
        let path = |v: &str| certain(ds, v).map(|p| lexical(Path::new(&p)));
        let source = path("S").ok_or_else(|| Error::NotFound {
            what: format!("the source directory of {recipe} (S is not certain)"),
        })?;
        let kernel = if own {
            path("STAGING_KERNEL_DIR")
        } else {
            Some(source.clone())
        };
        let arch = certain(ds, "ARCH").unwrap_or_default();
        let mut g = Group {
            ctx,
            recipe: recipe.to_string(),
            boards: Vec::new(),
            kernel_dts: kernel
                .as_ref()
                .map(|k| k.join("arch").join(&arch).join("boot/dts")),
            short: kernel.as_ref().map(|k| {
                let real = ctx.workspace.confine(k).unwrap_or_else(|_| k.clone());
                ("kernel", real)
            }),
            source,
            layer: BTreeMap::new(),
            patches: Vec::new(),
            dirs: Vec::new(),
            defines: Vec::new(),
            notes: Vec::new(),
        };
        let (sources, python) = source_files(&ctx.workspace, ds);
        if python {
            g.notes.push(format!("warning: SRC_URI of {recipe}, or its search path, depends on python that is not evaluated: a file or patch may be missing here"));
        }
        g.take_sources(&sources);
        if let Some(k) = &kernel
            && !g.is_dir(k)
        {
            let shown = pkgdata::shown(ctx, k);
            g.notes.push(if k.is_dir() {
                format!("warning: the kernel source {shown} is outside the layers and the build directory: it is not read")
            } else {
                format!("warning: the kernel source is not unpacked ({shown}; bitbake -c patch virtual/kernel does it): only files of the layers are read, and what they include from the kernel is missing")
            });
        }
        if own {
            g.own(ds);
        } else {
            g.kernel(ds);
        }
        Ok(g)
    }

    fn is_dir(&self, p: &Path) -> bool {
        self.ctx.workspace.confine(p).is_ok_and(|p| p.is_dir())
    }

    fn disk(&self, p: &Path) -> Option<(PathBuf, Vec<u8>)> {
        let real = self.ctx.workspace.confine(p).ok()?;
        let bytes = fs::read(&real).ok()?;
        Some((real, bytes))
    }

    fn take_sources(&mut self, sources: &[SourceFile]) {
        for s in sources {
            let Some(found) = &s.found else { continue };
            let loc = s.loc.as_ref().map(ToString::to_string);
            let mut patches = Vec::new();
            if s.patch {
                let strip = s.param("striplevel").and_then(|n| n.parse().ok());
                patches.push((found.clone(), strip.unwrap_or(1)));
            } else if s.is_dir {
                let mut all = Vec::new();
                files_below(found, 8, &mut all);
                for p in all {
                    if let Some(n) = p.file_name() {
                        self.layer
                            .entry(n.to_string_lossy().into_owned())
                            .or_insert((p.clone(), loc.clone()));
                    }
                }
            } else if is_source(found) {
                if let Some(n) = found.file_name() {
                    self.layer
                        .insert(n.to_string_lossy().into_owned(), (found.clone(), loc));
                }
            } else if found.extension().is_some_and(|e| e == "scc")
                && let Some((_, text)) = self.disk(found)
            {
                // `patch <file>`, next to the feature description.
                for l in String::from_utf8_lossy(&text).lines() {
                    if let Some(p) = l.trim().strip_prefix("patch ") {
                        patches.push((found.with_file_name(p.trim()), 1));
                    }
                }
            }
            for (p, strip) in patches {
                let Some((real, text)) = self.disk(&p) else {
                    continue;
                };
                let files: Vec<FilePatch> = patches::parse(&String::from_utf8_lossy(&text), strip)
                    .into_iter()
                    .filter(|f| is_source(&f.path))
                    .collect();
                if !files.is_empty() {
                    self.patches.push(Patch {
                        name: pkgdata::shown(self.ctx, &real),
                        files,
                    });
                }
            }
        }
    }

    /// What the build finds at `p`: a file of the layer if it is (to be) put there, a file on
    /// disk, or one that a patch creates.
    fn open(&self, p: &Path) -> Option<(PathBuf, Vec<u8>)> {
        let p = lexical(p);
        let name = p.file_name()?.to_string_lossy().into_owned();
        if p.starts_with(&self.source)
            && let Some((l, _)) = self.layer.get(&name)
            && let Some(found) = self.disk(l)
        {
            return Some(found);
        }
        if let Some(found) = self.disk(&p) {
            return Some(found);
        }
        let rel = p.strip_prefix(&self.source).ok()?;
        self.patches
            .iter()
            .flat_map(|x| &x.files)
            .find(|f| f.path == rel)
            .and_then(FilePatch::text)
            .map(|t| (p.clone(), t.into_bytes()))
    }

    /// `KERNEL_DEVICETREE`: `oe_runmake <name>` in the kernel's tree.
    fn kernel(&mut self, ds: &DataStore) {
        self.dirs = vec![self.source.join("scripts/dtc/include-prefixes")];
        let Some(root) = self.kernel_dts.clone() else {
            return;
        };
        let value = ds.value("KERNEL_DEVICETREE");
        let text = value.as_ref().map(|v| v.text.clone()).unwrap_or_default();
        if value.is_some_and(|v| v.unevaluated_python || !v.unresolved.is_empty())
            || !var::naming_functions(ds, "KERNEL_DEVICETREE").is_empty()
        {
            self.notes.push("warning: KERNEL_DEVICETREE depends on python that is not evaluated: a tree may be missing here, or listed and not built".into());
        }
        if text.trim().is_empty() {
            self.notes.push(format!(
                "note: KERNEL_DEVICETREE is not set: {} builds no device tree for this machine",
                self.recipe
            ));
        }
        let flags = certain(ds, "KERNEL_DTC_FLAGS").unwrap_or_default();
        let known = without_references(&text);
        for w in known.split_whitespace() {
            // normalize_dtb
            let name = if w.contains("/dts/") {
                let base = w.rsplit('/').next().unwrap_or(w);
                base.strip_suffix(".dts")
                    .map_or(base.to_string(), |b| format!("{b}.dtb"))
            } else {
                w.to_string()
            };
            let loc = origin(ds, "KERNEL_DEVICETREE", w).1;
            let board = self.kernel_board(&root, &name, flags.contains("-@"), loc);
            self.boards.push(board);
        }
    }

    /// The sources of `name` below the kernel's `root`.
    fn kernel_board(&self, root: &Path, name: &str, symbols: bool, loc: Option<String>) -> Board {
        let source_of = |dtb: &str| -> Option<PathBuf> {
            let (stem, ext) = dtb.rsplit_once('.')?;
            let tried: &[&str] = if ext == "dtbo" {
                &["dtso", "dts"]
            } else {
                &["dts"]
            };
            tried
                .iter()
                .map(|e| root.join(format!("{stem}.{e}")))
                .find(|p| self.open(p).is_some())
        };
        let mut board = Board {
            name: name.to_string(),
            source: source_of(name),
            overlays: Vec::new(),
            symbols,
            loc,
        };
        // `<name>-dtbs := base.dtb overlay.dtbo`, and `DTC_FLAGS_<name> := -@`.
        let dir = Path::new(name).parent().unwrap_or(Path::new(""));
        if let Some((_, text)) = self.disk(&root.join(dir).join("Makefile")) {
            let at = format!("arch/x/boot/dts/{}", dir.display());
            let files = MemVfs::new().with(&format!("{at}/Makefile"), text);
            let targets = kbuild::evaluate(&files, None, None).targets;
            let full = timber_core::vfs::normalize(&format!("arch/x/boot/dts/{name}"));
            let rel = |p: &String| p.strip_prefix("arch/x/boot/dts/").map(str::to_string);
            for t in &targets {
                board.symbols |= t.symbols_flag && t.dtb == full
                    || t.composite.as_ref().is_some_and(|c| c.contains(&full));
            }
            let parts = targets
                .iter()
                .find(|t| t.dtb == full)
                .and_then(|t| t.composite.as_ref());
            if let Some((base, overlays)) = parts.and_then(|p| p.split_first()) {
                board.source = rel(base).and_then(|b| source_of(&b));
                board.overlays = overlays
                    .iter()
                    .filter_map(|o| source_of(&rel(o)?))
                    .collect();
                board.symbols = true;
            }
        }
        board
    }

    /// devicetree.bbclass: `DT_FILES` in `DT_FILES_PATH`, or every source there.
    fn own(&mut self, ds: &DataStore) {
        let dir = certain(ds, "DT_FILES_PATH")
            .map(|p| lexical(Path::new(&p)))
            .unwrap_or_else(|| self.source.clone());
        for word in certain(ds, "DT_INCLUDE")
            .unwrap_or_default()
            .split_whitespace()
        {
            match word.strip_suffix("/*") {
                Some(d) if !d.contains('*') => {
                    let mut below: Vec<PathBuf> = fs::read_dir(d)
                        .into_iter()
                        .flatten()
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| self.is_dir(p))
                        .collect();
                    below.sort();
                    self.dirs.extend(below);
                }
                None if !word.contains(['*', '?', '[']) => self.dirs.push(word.into()),
                _ => self.notes.push(format!(
                    "warning: {word} of DT_INCLUDE is a pattern that is not followed"
                )),
            }
        }
        let flags = certain(ds, "DTC_PPFLAGS").unwrap_or_default();
        for d in flags
            .split_whitespace()
            .filter_map(|f| f.strip_prefix("-D"))
        {
            let (n, v) = d.split_once('=').unwrap_or((d, "1"));
            self.defines.push((n.to_string(), v.to_string()));
        }
        let symbols = ["DTC_BFLAGS", "DTC_FLAGS"]
            .iter()
            .any(|v| certain(ds, v).is_some_and(|f| f.contains("-@")));
        let listed = certain(ds, "DT_FILES").unwrap_or_default();
        let mut names: Vec<(String, Option<String>)> = listed
            .split_whitespace()
            .map(|w| {
                let name = w
                    .strip_suffix(".dtb")
                    .or_else(|| w.strip_suffix(".dtbo"))
                    .map_or(w.to_string(), |s| format!("{s}.dts"));
                (name, origin(ds, "DT_FILES", w).1)
            })
            .collect();
        if names.is_empty() {
            let mut all: BTreeMap<String, Option<String>> = self
                .layer
                .iter()
                .map(|(n, (_, loc))| (n.clone(), loc.clone()))
                .collect();
            if self.is_dir(&dir) {
                for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                    let n = e.file_name().to_string_lossy().into_owned();
                    // A file the recipe does not have any more stays there until it is unpacked.
                    if is_source(Path::new(&n)) && !self.layer.contains_key(&n) {
                        all.insert(n, None);
                    }
                }
            }
            names.extend(all);
        }
        for (name, loc) in names {
            let p = dir.join(&name);
            let text = self.open(&p).map(|(_, t)| t);
            // devicetree_source_is_overlay
            let overlay = text.as_ref().is_some_and(|t| {
                String::from_utf8_lossy(t)
                    .lines()
                    .any(|l| l.starts_with("/plugin/;"))
            });
            if !name.ends_with(".dts") && !overlay {
                continue;
            }
            let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
            let stem = stem.rsplit('/').next().unwrap_or(stem);
            self.boards.push(Board {
                name: format!("{stem}.{}", if overlay { "dtbo" } else { "dtb" }),
                source: text.is_some().then_some(p),
                overlays: Vec::new(),
                symbols: symbols || overlay,
                loc,
            });
        }
        if self.boards.is_empty() {
            self.notes.push(format!(
                "note: {} has no device tree source in {} that is known here (it may come with an unpacked source)",
                self.recipe,
                pkgdata::shown(self.ctx, &dir)
            ));
        }
    }

    /// A file as a pointer.
    fn shown(&self, p: &Path) -> String {
        if let Some((name, dir)) = &self.short
            && let Ok(rel) = p.strip_prefix(dir)
        {
            return format!("{name}:{}", rel.display());
        }
        pkgdata::shown(self.ctx, p)
    }

    fn in_kernel(&self, p: &Path) -> bool {
        self.short
            .as_ref()
            .is_some_and(|(_, dir)| p.starts_with(dir))
    }

    /// The patches that touch a file of the source, last first.
    fn patches_of(&self, p: &Path) -> Vec<(&Patch, &FilePatch)> {
        let real = self.ctx.workspace.confine(&self.source);
        let rel = p
            .strip_prefix(&self.source)
            .ok()
            .or_else(|| p.strip_prefix(real.as_ref().ok()?).ok());
        let Some(rel) = rel else { return Vec::new() };
        self.patches
            .iter()
            .rev()
            .flat_map(|x| x.files.iter().map(move |f| (x, f)))
            .filter(|(_, f)| f.path == rel)
            .collect()
    }

    /// The statement or patch that brings line `line` of a file, or `kernel`.
    fn from(&self, p: &Path, text: &str, line: u32) -> String {
        if let Some((_, loc)) = self.layer.values().find(|(l, _)| self.same_file(l, p)) {
            return match loc {
                Some(l) => format!("SRC_URI {l}"),
                None => "SRC_URI".into(),
            };
        }
        for (patch, f) in self.patches_of(p) {
            if f.lines_in(text)
                .is_some_and(|l| l.contains(&(line as usize)))
            {
                return format!("patch {}", patch.name);
            }
        }
        match &self.short {
            Some((name, dir)) if p.starts_with(dir) => (*name).to_string(),
            _ => "source".into(),
        }
    }

    fn same_file(&self, a: &Path, b: &Path) -> bool {
        a == b || self.ctx.workspace.confine(a).is_ok_and(|a| a == b)
    }

    fn compile(&self, board: &Board) -> Result<Compiled> {
        let Some(source) = &board.source else {
            return Err(Error::NotFound {
                what: format!(
                    "the source of {}: neither {} nor a layer has it",
                    board.name,
                    self.kernel_dts
                        .as_ref()
                        .map_or("the source".into(), |p| pkgdata::shown(self.ctx, p))
                ),
            });
        };
        let mut c = self.part(source, board.symbols);
        for o in &board.overlays {
            let part = self.part(o, true);
            c.apply(part);
        }
        // Files of the layer that the unpacked source has another version of.
        for (p, _) in c.files.values() {
            let Some(name) = p.file_name() else { continue };
            let Some((l, _)) = self.layer.get(&*name.to_string_lossy()) else {
                continue;
            };
            if !self.same_file(l, p) {
                continue;
            }
            let there = source
                .parent()
                .map(|d| d.join(name))
                .and_then(|p| self.disk(&p));
            if there.is_some_and(|(_, t)| fs::read(p).is_ok_and(|l| l != t)) {
                c.problems.push(format!("note: {} differs from the copy in the unpacked source (changed since, or changed by the recipe); the layer's is read", self.shown(p)));
            }
        }
        let mut read: Vec<&PathBuf> = c.files.values().map(|(p, _)| p).collect();
        read.sort();
        read.dedup();
        for p in read {
            let text = self.disk(p).map(|(_, t)| t);
            let Some(text) = text else { continue };
            let text = String::from_utf8_lossy(&text);
            for (patch, f) in self.patches_of(p) {
                if f.lines_in(&text).is_none() {
                    c.problems.push(format!(
                        "warning: nothing that {} writes to {} is there: the source was unpacked before the patch was added or changed, or another patch changed the same lines",
                        patch.name,
                        self.shown(p)
                    ));
                }
            }
        }
        Ok(c)
    }

    fn part(&self, source: &Path, symbols: bool) -> Compiled {
        let compile = |plugin: bool| {
            let open = |p: &Path| {
                let (real, mut text) = self.open(p)?;
                // On the first line, so that the others keep their numbers.
                if plugin && lexical(p) == lexical(source) {
                    text.splice(0..0, *b"/plugin/;");
                }
                Some((real, text))
            };
            let sources = Sources::new(&open);
            let defines: Vec<(&str, &str)> = self
                .defines
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect();
            let dirs: Vec<String> = self.dirs.iter().map(|d| Sources::name(d)).collect();
            let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
            let options = dts::Options {
                defines: &defines,
                symbols: symbols || plugin,
                include_dirs: Some(&dirs),
            };
            let c = dts::compile_with(&sources, &Sources::name(source), &options);
            let files: BTreeMap<String, (PathBuf, String)> = c
                .inputs
                .iter()
                .chain(&c.source_map.files)
                .filter_map(|n| Some((n.clone(), (sources.path(n)?, sources.text(n)?))))
                .collect();
            (c, files)
        };
        let (mut c, mut files) = compile(false);
        let missing = c
            .errors()
            .any(|d| d.message.starts_with("cannot find include file"));
        let mut problems: Vec<String> = Vec::new();
        for d in c.errors() {
            let at = files
                .get(&d.file)
                .map_or(d.file.clone(), |(p, _)| self.shown(p));
            let message = d.message.split("; open the folder").next().unwrap_or("");
            problems.push(format!("{at}:{} {message}", d.line));
        }
        if missing && !c.plugin {
            // Without what it includes, its `&label { }` have nothing to change. As an overlay
            // they are kept.
            problems.retain(|p| p.contains("cannot find include file"));
            problems.push("the nodes of the missing files are not known: &label stands for the node with that label, and what it is elsewhere is not shown".into());
            (c, files) = compile(true);
        }
        let dropped = problems.len().saturating_sub(MAX_NAMED);
        problems.truncate(MAX_NAMED);
        let mut problems: Vec<String> = problems
            .into_iter()
            .map(|p| format!("warning: {p}"))
            .collect();
        if dropped > 0 {
            problems.push(format!("warning: and {dropped} more problems"));
        }
        Compiled::new(c, files, problems)
    }
}

/// Where a statement is: the compiler's name of the file, the line, the column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct At {
    file: String,
    line: u32,
    col: u32,
}

/// A compiled tree, overlays applied.
struct Compiled {
    tree: Tree,
    plugin: bool,
    nodes: BTreeMap<NodeId, Vec<At>>,
    properties: BTreeMap<(NodeId, String), Vec<At>>,
    /// What was taken out: `/node`, or `/node:property`.
    deleted: Vec<(String, At)>,
    /// What was read, in order.
    inputs: Vec<String>,
    files: BTreeMap<String, (PathBuf, String)>,
    problems: Vec<String>,
}

/// Nodes `dtc` adds.
fn generated(name: &str) -> bool {
    matches!(name, "__symbols__" | "__fixups__" | "__local_fixups__")
}

impl Compiled {
    fn new(
        c: dts::Compiled,
        files: BTreeMap<String, (PathBuf, String)>,
        problems: Vec<String>,
    ) -> Compiled {
        let m = &c.source_map;
        let at = |l: &timber_core::source_map::SourceLoc| At {
            file: m.file(l).to_string(),
            line: l.line,
            col: l.col,
        };
        let mut nodes = BTreeMap::new();
        let mut properties = BTreeMap::new();
        for (id, n) in m.nodes.iter().enumerate() {
            nodes.insert(id, n.node.iter().map(at).collect());
            for (name, locs) in &n.props {
                properties.insert((id, name.clone()), locs.iter().map(at).collect());
            }
        }
        let deleted = m.deleted.iter().map(|(p, l)| (p.clone(), at(l))).collect();
        Compiled {
            plugin: c.plugin,
            nodes,
            properties,
            deleted,
            inputs: c.inputs,
            files,
            problems,
            tree: c.tree,
        }
    }

    fn apply(&mut self, o: Compiled) {
        self.problems.extend(o.problems);
        match overlay::apply(&self.tree, &o.tree) {
            Ok(done) => {
                self.tree = done.tree;
                for (node, property, from) in done.touched {
                    match property {
                        None => self
                            .nodes
                            .entry(node)
                            .or_default()
                            .extend(o.nodes.get(&from).into_iter().flatten().cloned()),
                        Some(p) => {
                            let locs = o.properties.get(&(from, p.clone()));
                            self.properties
                                .entry((node, p))
                                .or_default()
                                .extend(locs.into_iter().flatten().cloned());
                        }
                    }
                }
            }
            Err(e) => self.problems.push(format!(
                "warning: the overlay {} cannot be applied: {e}",
                o.inputs.first().map_or("", String::as_str)
            )),
        }
        for i in o.inputs {
            if !self.inputs.contains(&i) {
                self.inputs.push(i);
            }
        }
        self.files.extend(o.files);
    }

    /// The path; in an overlay from the node it changes on: `&i2c1/sensor@48`.
    fn path(&self, id: NodeId) -> String {
        let path = self.tree.path(id);
        let Some((fragment, rest)) = path
            .strip_prefix("/fragment@")
            .and_then(|p| p.split_once("/__overlay__"))
        else {
            return path;
        };
        let name = format!("/fragment@{fragment}");
        let Some(f) = self.tree.find(&name) else {
            return path;
        };
        if let Some(target) = self.tree.prop_str(f, "target-path") {
            return format!("&{{{target}}}{rest}");
        }
        let fixups = self.tree.child_by_name(Tree::ROOT, "__fixups__");
        let label = fixups.and_then(|x| {
            let uses = format!("{name}:target:0");
            self.tree
                .node(x)
                .props
                .iter()
                .find(|p| self.tree.prop_strings(x, &p.name).contains(&uses.as_str()))
        });
        match label {
            Some(l) => format!("&{}{rest}", l.name),
            None => path,
        }
    }

    fn hidden(&self, id: NodeId) -> bool {
        self.tree
            .ancestors(id)
            .iter()
            .any(|a| generated(&self.tree.node(*a).name))
    }

    /// The nodes `wanted` names, and whether it names them fully.
    fn find(&self, wanted: &str) -> (bool, Vec<NodeId>) {
        let label = wanted.trim_start_matches('&');
        let all = || (0..self.tree.len()).filter(|id| !self.hidden(*id));
        let target = format!("&{label}");
        let exact: Vec<NodeId> = all()
            .filter(|id| {
                self.tree.node(*id).labels.iter().any(|l| l == label)
                    || (self.plugin && self.path(*id) == target)
                    || self.path(*id) == wanted
            })
            .collect();
        if !exact.is_empty() {
            return (true, exact);
        }
        if !wanted.starts_with('&')
            && let Some(id) = self.tree.find(wanted)
        {
            return (true, vec![id]);
        }
        if wanted.starts_with(['/', '&']) {
            return (false, Vec::new());
        }
        let part = wanted.to_lowercase();
        let has = |s: &str| s.to_lowercase().contains(&part);
        let some = all()
            .filter(|id| {
                let n = self.tree.node(*id);
                has(&n.name)
                    || n.labels.iter().any(|l| has(l))
                    || self
                        .tree
                        .prop_strings(*id, "compatible")
                        .iter()
                        .any(|c| has(c))
            })
            .collect();
        (false, some)
    }

    /// The text of a statement: what follows `name =`. `None` if the line does not have it,
    /// because a macro wrote it.
    fn value(&self, at: &At, name: &str) -> Option<String> {
        let text = &self.files.get(&at.file)?.1;
        let line = text
            .split_inclusive('\n')
            .take((at.line as usize).checked_sub(1)?)
            .map(str::len)
            .sum::<usize>();
        let rest = text.get(line..)?;
        let this = rest.lines().next()?;
        let word = |c: char| c.is_ascii_alphanumeric() || ",._+*#?@-".contains(c);
        // Where the compiler says, unless a macro earlier in the line moved it.
        let start = (at.col as usize).saturating_sub(1);
        let mut places = std::iter::once(start).chain(this.match_indices(name).map(|(i, _)| i));
        let after = places.find_map(|i| {
            let r = rest.get(i..)?.strip_prefix(name)?;
            let whole = !rest.get(..i)?.ends_with(word) && !r.starts_with(word);
            let r = r.trim_start();
            (whole && r.starts_with(['=', ';'])).then_some(r)
        })?;
        Some(statement(after.strip_prefix('=').unwrap_or(after)))
    }

    fn line(&self, at: &At) -> Option<&str> {
        let text = &self.files.get(&at.file)?.1;
        text.lines().nth((at.line as usize).checked_sub(1)?)
    }
}

/// Up to the `;`, without comments, on one line.
fn statement(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    let mut space = false;
    while let Some(c) = rest.chars().next() {
        let len = match c {
            ';' => break,
            '"' => {
                let mut escaped = false;
                let end = rest[1..].find(|c| {
                    let end = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    end
                });
                end.map_or(rest.len(), |e| e + 2)
            }
            _ if rest.starts_with("/*") => {
                rest = rest.split_once("*/").map_or("", |(_, r)| r);
                space = true;
                continue;
            }
            _ if rest.starts_with("//") => {
                rest = rest.split_once('\n').map_or("", |(_, r)| r);
                space = true;
                continue;
            }
            c if c.is_whitespace() => {
                rest = rest.trim_start();
                space = true;
                continue;
            }
            c => c.len_utf8(),
        };
        if std::mem::take(&mut space) && !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    out
}

/// The tree `wanted` names: one that is built, or any source of the kernel.
fn pick<'g, 'a>(groups: &'g [Group<'a>], wanted: &str) -> Result<(&'g Group<'a>, Board)> {
    let stem = |s: &str| {
        let s = s
            .rsplit_once('.')
            .map_or(s, |(a, e)| if e.starts_with("dt") { a } else { s });
        s.to_string()
    };
    let want = stem(wanted);
    let all: Vec<(&Group, &Board)> = groups
        .iter()
        .flat_map(|g| g.boards.iter().map(move |b| (g, b)))
        .collect();
    let hit = |whole: bool| {
        all.iter().find(|(_, b)| {
            let have = stem(&b.name);
            (b.name == wanted || have == want)
                || !whole && have.rsplit('/').next() == Some(want.as_str())
        })
    };
    if let Some((g, b)) = hit(true).or_else(|| hit(false)) {
        return Ok((g, (*b).clone()));
    }
    for g in groups {
        let Some(root) = &g.kernel_dts else { continue };
        let ext = if wanted.ends_with(".dtbo") || wanted.ends_with(".dtso") {
            "dtbo"
        } else {
            "dtb"
        };
        let mut board = g.kernel_board(root, &format!("{want}.{ext}"), false, None);
        if board.source.is_some() {
            board.name.push_str(" (not built)");
            return Ok((g, board));
        }
    }
    Err(Error::NotFound {
        what: format!(
            "the tree {wanted}: built are {}",
            if all.is_empty() {
                "none".into()
            } else {
                some(all.iter().map(|(_, b)| &b.name))
            }
        ),
    })
}

/// The note that explains the short name in `t`'s pointers.
fn short_note(g: &Group, t: &mut Table) {
    if let Some((name, dir)) = &g.short {
        t.note(&format!("note: {name}: is {}", pkgdata::shown(g.ctx, dir)));
    }
}

fn list(groups: &[Group]) -> Table {
    let mut t = Table::new(&["tree", "recipe", "source", "from", "loc"]);
    let mut kernel = None;
    for g in groups {
        for b in &g.boards {
            let mut shown = Vec::new();
            let mut from = String::from("not found");
            for (i, p) in b.source.iter().chain(&b.overlays).enumerate() {
                let Some((real, text)) = g.open(p) else {
                    continue;
                };
                shown.push(g.shown(&real));
                if g.in_kernel(&real) {
                    kernel = Some(g);
                }
                if i == 0 {
                    let text = String::from_utf8_lossy(&text);
                    from = g.from(&real, &text, 1);
                    // It may be the kernel's and changed, or created, by a patch.
                    if !from.starts_with("SRC_URI") {
                        let by = g.patches_of(&real);
                        if let Some((p, f)) = by.last() {
                            from = format!("patch {}", p.name);
                            if !f.new {
                                from = format!("kernel, changed by {}", p.name);
                            }
                        }
                    }
                }
            }
            t.row(&[
                &b.name,
                &g.recipe,
                if shown.is_empty() {
                    "-".to_string()
                } else {
                    shown.join(" + ")
                }
                .as_str(),
                &from,
                b.loc.as_deref().unwrap_or("-"),
            ]);
        }
    }
    if let Some(g) = kernel {
        short_note(g, &mut t);
    }
    if !t.is_empty() {
        t.note("note: tree=<tree> lists the files a tree is made of; node=<node> shows what sets a node");
    }
    t
}

/// The files of one tree.
fn made_of(g: &Group, b: &Board) -> Result<Table> {
    let c = g.compile(b)?;
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for at in c.nodes.values().chain(c.properties.values()).flatten() {
        *counts.entry(at.file.as_str()).or_default() += 1;
    }
    for (_, at) in &c.deleted {
        *counts.entry(at.file.as_str()).or_default() += 1;
    }
    let mut t = Table::new(&["file", "statements", "from"]);
    let mut headers = 0;
    for name in &c.inputs {
        let Some((p, text)) = c.files.get(name) else {
            continue;
        };
        let count = counts.get(name.as_str()).copied().unwrap_or(0);
        let mut from = g.from(p, text, 0);
        let patched: Vec<&str> = g
            .patches_of(p)
            .iter()
            .rev()
            .map(|(p, _)| p.name.as_str())
            .collect();
        if count == 0 && patched.is_empty() && !from.starts_with("SRC_URI") {
            headers += 1;
            continue;
        }
        if !patched.is_empty() {
            from = format!("{from}, changed by {}", patched.join(", "));
        }
        t.row(&[&g.shown(p), &count.to_string(), &from]);
    }
    if headers > 0 {
        t.note(&format!(
            "note: {headers} more files of the kernel only define names (dt-bindings)"
        ));
    }
    let nodes = (0..c.tree.len()).filter(|id| !c.hidden(*id)).count();
    t.note(&format!("note: {} has {nodes} nodes", b.name));
    for p in &c.problems {
        t.note(p);
    }
    if c.files.values().any(|(p, _)| g.in_kernel(p)) {
        short_note(g, &mut t);
    }
    Ok(t)
}

fn show_node(boards: &[(&Group, &Board)], wanted: &str) -> Result<Table> {
    // In the first tree that has it; a full name before a part of one.
    let mut hits = Vec::new();
    let mut problems = Vec::new();
    for (g, b) in boards {
        let c = g.compile(b)?;
        let (exact, ids) = c.find(wanted);
        if ids.is_empty() {
            let gone: Vec<At> = c
                .deleted
                .iter()
                .filter(|(p, _)| {
                    let name = p.rsplit('/').next().unwrap_or(p);
                    !p.contains(':')
                        && (p == wanted
                            || wanted.starts_with(&format!("{p}/"))
                            || name == wanted
                            || name.split('@').next() == Some(wanted))
                })
                .map(|(_, at)| at.clone())
                .collect();
            if !gone.is_empty() {
                hits.push((2, *g, *b, c, gone, Vec::new()));
                continue;
            }
            problems.extend(c.problems);
            continue;
        }
        hits.push((u8::from(!exact), *g, *b, c, Vec::new(), ids));
    }
    hits.sort_by_key(|h| h.0);
    let Some((rank, ..)) = hits.first() else {
        problems.dedup();
        let about = problems
            .first()
            .map(|p| format!(" ({p})"))
            .unwrap_or_default();
        return Err(Error::NotFound {
            what: format!(
                "a node {wanted} in {}{about}",
                some(boards.iter().map(|(_, b)| &b.name))
            ),
        });
    };
    let rank = *rank;
    let others: Vec<String> = hits
        .iter()
        .skip(1)
        .filter(|h| h.0 == rank)
        .map(|h| h.2.name.clone())
        .collect();
    let (_, g, b, c, gone, ids) = hits.swap_remove(0);
    let place = |at: &At| -> (String, String) {
        match c.files.get(&at.file) {
            Some((p, text)) => (
                format!("{}:{}", g.shown(p), at.line),
                g.from(p, text, at.line),
            ),
            None => (format!("{}:{}", at.file, at.line), "-".into()),
        }
    };
    let mut t;
    if rank == 2 {
        t = Table::new(&["status", "statement", "in", "from"]);
        for at in &gone {
            let (loc, from) = place(at);
            t.row(&[
                "deleted",
                c.line(at).map(str::trim).unwrap_or("-"),
                &loc,
                &from,
            ]);
        }
    } else if rank == 1 && ids.len() > 1 {
        t = Table::new(&["node", "labels", "compatible", "status", "defined in"]);
        for id in &ids {
            let n = c.tree.node(*id);
            let first = c.nodes.get(id).and_then(|l| l.first());
            t.row(&[
                &c.path(*id),
                &or_dash(n.labels.join(", ")),
                &or_dash(c.tree.prop_strings(*id, "compatible").join(", ")),
                c.tree.prop_str(*id, "status").unwrap_or("-"),
                &first.map_or("-".into(), |at| place(at).0),
            ]);
        }
        t.note(&format!(
            "note: {} nodes have {wanted} in their name, a label or compatible; give one by its path or label",
            ids.len()
        ));
    } else {
        t = Table::new(&["status", "property", "value", "set in", "from"]);
        for id in &ids {
            one_node(&c, *id, &place, &mut t);
        }
    }
    t.note(&format!(
        "note: in {}{}",
        b.name,
        if others.is_empty() {
            String::new()
        } else {
            format!(
                "; also in {}, where it may differ: tree=<tree> chooses",
                some(others.iter())
            )
        }
    ));
    for p in &c.problems {
        t.note(p);
    }
    if c.files.values().any(|(p, _)| g.in_kernel(p)) {
        short_note(g, &mut t);
    }
    Ok(t)
}

fn or_dash(s: String) -> String {
    if s.is_empty() { "-".into() } else { s }
}

fn one_node(c: &Compiled, id: NodeId, place: &dyn Fn(&At) -> (String, String), t: &mut Table) {
    let n = c.tree.node(id);
    for p in &n.props {
        let none = Vec::new();
        let sets = c.properties.get(&(id, p.name.clone())).unwrap_or(&none);
        // dtc numbers the nodes itself.
        if sets.is_empty() {
            continue;
        }
        let last = sets.len() - 1;
        let compiled = || format::format_prop_text(&c.tree, id, p);
        for (i, at) in sets.iter().enumerate() {
            let value = c.value(at, &p.name);
            let (loc, from) = place(at);
            t.row(&[
                if i == last { "applied" } else { "overridden" },
                &p.name,
                &match value {
                    Some(v) if v.is_empty() => "(set, no value)".into(),
                    Some(v) => render::snippet(&v),
                    None if i == last => render::snippet(&compiled()),
                    None => "(written by a macro)".into(),
                },
                &loc,
                &from,
            ]);
        }
    }
    let path = c.path(id);
    let full = c.tree.path(id);
    for (p, at) in &c.deleted {
        // `node:property`; names have no colon.
        let Some((node, name)) = p.rsplit_once(':') else {
            continue;
        };
        if !c.plugin
            && node.trim_end_matches('/') == full.trim_end_matches('/')
            && !n.has_prop(name)
        {
            let (loc, from) = place(at);
            t.row(&["deleted", name, "-", &loc, &from]);
        }
    }
    t.note(&format!(
        "node: {path}{}",
        if n.labels.is_empty() {
            String::new()
        } else {
            format!(", labels {}", n.labels.join(", "))
        }
    ));
    let places: Vec<String> = c
        .nodes
        .get(&id)
        .into_iter()
        .flatten()
        .map(|at| place(at).0)
        .collect();
    if !places.is_empty() {
        t.note(&format!("written in: {}", some(places.iter())));
    }
    let children: Vec<&str> = n
        .children
        .iter()
        .map(|k| c.tree.node(*k).name.as_str())
        .filter(|k| !generated(k))
        .collect();
    if !children.is_empty() {
        t.note(&format!("children: {}", some(children.iter())));
    }
    let used: Vec<String> = format::reverse_references(&c.tree)
        .get(id)
        .into_iter()
        .flatten()
        .filter(|(from, _)| !c.hidden(*from))
        .map(|(from, p)| format!("{} {p}", c.path(*from)))
        .collect();
    if !used.is_empty() {
        t.note(&format!("used by: {}", some(used.iter())));
    }
    for a in c.tree.ancestors(id) {
        if !c.tree.is_enabled(a) {
            let status = c.tree.prop_str(a, "status").unwrap_or_default();
            t.note(&if a == id {
                format!("note: its status is \"{status}\": no driver uses it")
            } else {
                format!(
                    "note: {} above it has the status \"{status}\": no driver uses what is in it",
                    c.path(a)
                )
            });
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn unevaluated_words_are_left_out() {
        assert_eq!(
            without_references("a.dtb x/${@' '.join(f(d, {1: 2}))}.dtb b.dtb ${Y}").trim(),
            "a.dtb  b.dtb"
        );
    }

    #[test]
    fn statements_on_one_line() {
        assert_eq!(
            statement(" <1 /* a; */\n\t 2>, // b;\n \"c;  \\\"d\"; e = <3>;"),
            "<1 2>, \"c;  \\\"d\""
        );
        assert_eq!(statement("; x"), "");
    }

    /// The values shown are those of the tree: each one, compiled alone, for every device tree
    /// of a kernel (values with names or references in them cannot be compiled alone).
    #[test]
    #[ignore = "needs an unpacked kernel: SOUS_CHEF_KERNEL"]
    fn values_shown_are_those_compiled() {
        let kernel = PathBuf::from(std::env::var("SOUS_CHEF_KERNEL").unwrap());
        let mut all = Vec::new();
        for arch in fs::read_dir(kernel.join("arch")).unwrap().flatten() {
            files_below(&arch.path().join("boot/dts"), 8, &mut all);
        }
        all.retain(|p| p.extension().is_some_and(|e| e != "h" && e != "dtsi"));
        let prefixes = Sources::name(&kernel.join("scripts/dtc/include-prefixes"));
        let options = dts::Options {
            include_dirs: Some(&[&prefixes]),
            ..dts::Options::default()
        };
        let (mut same, mut named, mut by_macro, mut wrong) = (0, 0, 0, 0);
        for p in &all {
            let open = |p: &Path| Some((p.to_path_buf(), fs::read(p).ok()?));
            let sources = Sources::new(&open);
            let c = dts::compile_with(&sources, &Sources::name(p), &options);
            let files = c
                .source_map
                .files
                .iter()
                .map(|n| {
                    (
                        n.clone(),
                        (sources.path(n).unwrap(), sources.text(n).unwrap()),
                    )
                })
                .collect();
            let c = Compiled::new(c, files, Vec::new());
            for ((id, name), sets) in &c.properties {
                let Some(have) = c.tree.prop(*id, name) else {
                    continue;
                };
                let Some(v) = sets.last().and_then(|at| c.value(at, name)) else {
                    by_macro += 1;
                    continue;
                };
                let text = if v.is_empty() {
                    String::new()
                } else {
                    format!("= {v}")
                };
                let alone = dts::compile_str("a.dts", &format!("/dts-v1/;\n/ {{ p {text}; }};\n"));
                if alone.has_errors() || v.contains('&') {
                    named += 1;
                } else if alone.tree.prop(0, "p") == Some(have) {
                    same += 1;
                } else {
                    wrong += 1;
                    println!("{}: {} {name}: {v}", p.display(), c.path(*id));
                }
            }
        }
        println!("{same} the same, {wrong} wrong, {named} with names, {by_macro} by a macro");
        assert!(same > 0 && wrong == 0);
    }
}
