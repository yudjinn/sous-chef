//! Tool `kconfig`: the configuration of the kernel (or of another Kconfig recipe: BusyBox,
//! U-Boot): which defconfig and fragments are merged and in what order, what sets an option,
//! and why an option did not end up in the built `.config`. See docs/mcp-tools.md and
//! bitbake-semantics.md ("Kernel configuration").
//!
//! Three sources, kept apart in the answer:
//!
//! - the evaluated recipe: `SRC_URI`, `KERNEL_FEATURES`, `KBUILD_DEFCONFIG`, `KMACHINE`. For a
//!   recipe with `kernel-yocto.bbclass` they are expanded as its tools do
//!   ([`crate::bitbake::kmeta`]); for one that calls `merge_config.sh` on `find_cfgs(d)`, the
//!   `.cfg` entries of `SRC_URI` in order;
//! - what a build left, if there was one: the unpacked kernel metadata repository (without it
//!   the features in it cannot be opened), the `.config`, the source tree's Kconfig files;
//! - nothing else. No configuration is computed: without a `.config` the tool says what is
//!   asked for, not what comes out.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Deserialize;

use super::image::{certain, origin};
use super::recipe::{SourceFile, source_files};
use super::{pkgdata, var};
use crate::bitbake::kconfig::{self, Values};
use crate::bitbake::kmeta::{self, Files, Includes, Setting};
use crate::error::{Error, Result};
use crate::eval::{self, DataStore, Target};
use crate::mcp::Ctx;
use crate::render::{self, Format, Table};
use crate::workspace::Workspace;

pub(super) const KERNEL: &str = "virtual/kernel";

/// Problems named before the rest are counted.
const MAX_PROBLEMS: usize = 6;

/// What to show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Show {
    /// The defconfig and the fragments, in merge order.
    #[default]
    Fragments,
    /// What sets `option`, its value in the built `.config`, and why they differ.
    Option,
    /// Every option whose value in the built `.config` is not the one asked for.
    Unmet,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct Args {
    /// E.g. `CONFIG_USB_ACM` (the prefix may be left out).
    pub option: Option<String>,
    /// Default: the kernel. Or another Kconfig recipe, e.g. `busybox`.
    pub recipe: Option<String>,
    /// Default `fragments`; `option` if `option` is given.
    pub show: Option<Show>,
    /// Default: `MACHINE` from local.conf.
    pub machine: Option<String>,
    /// Output budget in tokens (default 600).
    pub budget_tokens: Option<usize>,
    /// `text` (default) or `json`.
    pub format: Option<Format>,
}

pub async fn run(ctx: &Ctx, args: Args) -> Result<String> {
    let option = args.option.as_deref().map(option_name).transpose()?;
    let show = args.show.unwrap_or(if option.is_some() {
        Show::Option
    } else {
        Show::Fragments
    });
    let mut index = ctx.index.lock().await;
    let report = index.refresh(&ctx.workspace)?;
    let machine = args.machine.as_deref();
    let recipe = match args.recipe.as_deref().map(str::trim) {
        Some(r) if !r.is_empty() && r != KERNEL => r.to_string(),
        _ => kernel_recipe(&index, &ctx.workspace, machine)?,
    };
    let target = var::recipe_target(&index, Some(&recipe), machine, None)?;
    let ds = eval::evaluate(&index, &ctx.workspace, &target)?;
    drop(index);

    let c = Configuration::read(&ctx.workspace, &ds, &recipe)?;
    let mut t = match (show, &option) {
        (Show::Option, None) => {
            return Err(Error::Invalid {
                msg: "show=option needs option, e.g. CONFIG_USB_ACM".into(),
            });
        }
        (Show::Option, Some(o)) => c.option(ctx, o),
        (Show::Fragments, _) => c.list(ctx),
        (Show::Unmet, _) => c.unmet(ctx)?,
    };
    for n in &c.notes {
        t.note(n);
    }
    t.note(&format!(
        "note: {recipe} for MACHINE={}",
        ds.value("MACHINE").map(|v| v.text).unwrap_or_default()
    ));
    if let Some(line) = render::freshness_line(&report) {
        t.note(&line);
    }
    let budget = args
        .budget_tokens
        .unwrap_or(ctx.config.output.budget_tokens);
    Ok(t.render_as(args.format.unwrap_or_default(), budget))
}

/// `USB_ACM` and `CONFIG_USB_ACM` as `CONFIG_USB_ACM`.
fn option_name(s: &str) -> Result<String> {
    let name = s.trim();
    let name = name.strip_prefix("CONFIG_").unwrap_or(name);
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(Error::Invalid {
            msg: format!("option {s:?} is not a Kconfig option name such as CONFIG_USB_ACM"),
        });
    }
    Ok(format!("CONFIG_{name}"))
}

/// The recipe `PREFERRED_PROVIDER_virtual/kernel` names for the machine.
pub(super) fn kernel_recipe(
    index: &crate::index::Index,
    ws: &Workspace,
    machine: Option<&str>,
) -> Result<String> {
    let target = Target {
        machine: machine.map(str::to_string),
        ..Target::default()
    };
    let config = eval::evaluate(index, ws, &target)?;
    certain(&config, "PREFERRED_PROVIDER_virtual/kernel").ok_or_else(|| Error::NotFound {
        what: "the kernel recipe (PREFERRED_PROVIDER_virtual/kernel is not set, or not certain): pass recipe".into(),
    })
}

/// Reads only inside the workspace.
struct Disk<'a>(&'a Workspace);

impl Files for Disk<'_> {
    fn read(&self, p: &Path) -> Option<String> {
        let real = self.0.confine(p).ok()?;
        Some(String::from_utf8_lossy(&fs::read(real).ok()?).into_owned())
    }
    fn is_file(&self, p: &Path) -> bool {
        self.0.confine(p).is_ok_and(|p| p.is_file())
    }
    fn is_dir(&self, p: &Path) -> bool {
        self.0.confine(p).is_ok_and(|p| p.is_dir())
    }
    fn scc_files(&self, dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                match e.file_type() {
                    Ok(t) if t.is_dir() => dirs.push(e.path()),
                    Ok(_) if e.path().extension().is_some_and(|x| x == "scc") => {
                        out.push(e.path());
                    }
                    _ => {}
                }
            }
        }
        out
    }
}

/// A defconfig or fragment that is merged, with what asks for it.
struct Merged {
    path: PathBuf,
    /// `hardware`, `non-hardware`, `defconfig`, or `ignored`.
    kind: String,
    /// `SRC_URI`, `KERNEL_FEATURES cfg/virtio.scc`, `KMACHINE qemux86-64`, ...
    from: String,
    /// The statement behind `from`.
    statement: Option<String>,
    settings: Vec<Setting>,
}

/// What one input of the merge is.
struct Input {
    name: String,
    from: String,
    statement: Option<String>,
}

struct Configuration {
    recipe: String,
    merged: Vec<Merged>,
    /// The built `.config`.
    built: Option<(PathBuf, BTreeMap<String, Setting>)>,
    /// `ARCH`: the directory of `arch/` whose Kconfig files count (`$(SRCARCH)`).
    arch: String,
    /// Directories with a short name in pointers: the unpacked metadata repositories.
    short: Vec<(String, PathBuf)>,
    source: Option<PathBuf>,
    notes: Vec<String>,
}

impl Configuration {
    fn read(ws: &Workspace, ds: &DataStore, recipe: &str) -> Result<Configuration> {
        let disk = Disk(ws);
        let class = |name: &str| {
            ds.files()
                .iter()
                .find(|f| f.loc.path.file_name().is_some_and(|n| n == name))
        };
        let path = |v: &str| certain(ds, v).map(PathBuf::from);
        let kernel = class("kernel.bbclass").is_some();
        let source = path("S").filter(|s| disk.is_dir(s));
        let mut c = Configuration {
            recipe: recipe.to_string(),
            merged: Vec::new(),
            built: None,
            arch: certain(ds, "ARCH").unwrap_or_default(),
            short: Vec::new(),
            source,
            notes: Vec::new(),
        };
        let (sources, python) = source_files(ws, ds);
        if python {
            c.notes.push("warning: SRC_URI or its search path depends on python that is not evaluated: a fragment may be missing here".into());
        }
        for v in [
            "SRC_URI",
            "KERNEL_FEATURES",
            "KMACHINE",
            "KBUILD_DEFCONFIG",
            "UBOOT_MACHINE",
        ] {
            // uboot-config.bbclass writes UBOOT_MACHINE only from UBOOT_CONFIG.
            if v == "UBOOT_MACHINE"
                && ds
                    .value("UBOOT_CONFIG")
                    .is_none_or(|v| v.text.trim().is_empty())
            {
                continue;
            }
            if ds.value(v).is_some() && !var::naming_functions(ds, v).is_empty() {
                c.notes.push(format!("warning: anonymous python changes {v} and is not run: files it adds or removes are not seen here (var {v} names it)"));
            }
        }
        if let Some(yocto) = class("kernel-yocto.bbclass") {
            let text = ws
                .abs_path(&yocto.loc)
                .and_then(|p| disk.read(&p))
                .unwrap_or_default();
            let order =
                "${includes} $sccs_defconfig $bsp_definition $sccs $patches $KERNEL_FEATURES_FINAL";
            if !text.contains(order) {
                c.notes.push(format!(
                    "warning: {}:{} does not merge in the order this tool knows (defconfig, BSP, SRC_URI, KERNEL_FEATURES): the order here may be wrong",
                    yocto.loc.layer,
                    yocto.loc.path.display()
                ));
            }
            c.yocto(&disk, ds, &sources);
            // do_kernel_configme writes it after the merge.
            if let Some(v) = certain(ds, "LINUX_VERSION_EXTENSION")
                && let Some(at) = text
                    .lines()
                    .position(|l| l.contains("CONFIG_LOCALVERSION="))
                && let Some(path) = ws.abs_path(&yocto.loc)
            {
                c.merged.push(Merged {
                    path,
                    kind: "appended".into(),
                    from: "LINUX_VERSION_EXTENSION".into(),
                    statement: origin(ds, "LINUX_VERSION_EXTENSION", &v).1,
                    settings: vec![Setting {
                        option: "CONFIG_LOCALVERSION".into(),
                        value: format!("\"{v}\""),
                        line: u32::try_from(at + 1).unwrap_or(u32::MAX),
                        override_expr: None,
                    }],
                });
            }
        } else if kernel || class("cml1.bbclass").is_some() {
            let merges = c.merges_fragments(ws, ds, &disk);
            c.plain(&disk, ds, &sources, kernel, merges);
        } else {
            return Err(Error::Invalid {
                msg: format!(
                    "{recipe} has no Kconfig configuration: it inherits neither kernel nor cml1"
                ),
            });
        }
        c.find_built(&disk, ds, kernel);
        Ok(c)
    }

    /// Whether a function of the recipe merges the `.cfg` entries of `SRC_URI`:
    /// `find_cfgs(d)` (cml1.bbclass) or `merge_config.sh` is used in a file it reads.
    fn merges_fragments(&self, ws: &Workspace, ds: &DataStore, disk: &Disk) -> bool {
        let files: BTreeSet<PathBuf> = ds
            .files()
            .iter()
            .filter(|f| f.kind != crate::types::FileKind::Conf)
            .filter_map(|f| ws.abs_path(&f.loc))
            .collect();
        files.iter().filter_map(|p| disk.read(p)).any(|t| {
            t.lines().any(|l| {
                let l = l.trim_start();
                !l.starts_with('#')
                    && !l.starts_with("def ")
                    && (l.contains("find_cfgs(") || l.contains("merge_config.sh"))
            })
        })
    }

    /// A recipe with `kernel-yocto.bbclass`: `do_kernel_metadata` and `do_kernel_configme`.
    fn yocto(&mut self, disk: &Disk, ds: &DataStore, sources: &[SourceFile]) {
        let unpack = certain(ds, "UNPACKDIR")
            .or_else(|| certain(ds, "WORKDIR"))
            .map(PathBuf::from);
        let mut includes = Includes::default();
        let mut absent = Vec::new();
        for s in sources.iter().filter(|s| s.param("type") == Some("kmeta")) {
            let dest = match (s.param("destsuffix"), s.scheme.as_str()) {
                (Some(d), _) => d.to_string(),
                (None, "file") => s.path.clone(),
                _ => continue,
            };
            let Some(built) = unpack.as_ref().map(|u| u.join(&dest)) else {
                continue;
            };
            let on_disk = s.found.clone().unwrap_or_else(|| built.clone());
            if !disk.is_dir(&on_disk) {
                absent.push(render::snippet(s.word.split(';').next().unwrap_or(&s.word)));
                continue;
            }
            let (built, on_disk) = if disk.is_dir(&on_disk.join("kernel-meta")) {
                (built.join("kernel-meta"), on_disk.join("kernel-meta"))
            } else {
                (built, on_disk)
            };
            includes.add(disk, &built, &on_disk);
            if s.found.is_none() {
                self.short.push((dest.replace('/', "-"), on_disk));
            }
        }
        if !absent.is_empty() && self.take_queue(disk) {
            return;
        }

        let found: Vec<(&SourceFile, &PathBuf)> = sources
            .iter()
            .filter(|s| !s.is_dir)
            .filter_map(|s| Some((s, s.found.as_ref()?)))
            .collect();
        let of_source = |s: &SourceFile, p: &Path| Input {
            name: p.display().to_string(),
            from: "SRC_URI".into(),
            statement: s.loc.as_ref().map(ToString::to_string),
        };
        for (s, p) in &found {
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if (s.patch || matches!(ext, "scc" | "cfg"))
                && let Some(dir) = p.parent()
            {
                includes.add(disk, dir, dir);
                let meta = dir.join("kernel-meta");
                includes.add(disk, &meta, &meta);
            }
        }
        let arch = certain(ds, "ARCH").unwrap_or_default();
        let configs = self
            .source
            .as_ref()
            .map(|s| s.join("arch").join(&arch).join("configs"));
        if let Some(s) = &self.source {
            for d in [configs.clone(), Some(s.join("kernel/configs"))]
                .into_iter()
                .flatten()
            {
                includes.add(disk, &d, &d);
            }
        }
        includes.sort();

        let mut inputs: Vec<Input> = Vec::new();
        // The defconfig: the source tree's when KBUILD_DEFCONFIG names one, else SRC_URI's.
        let is_config = |p: &Path| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            name.ends_with(".scc") || name.ends_with(".cfg") || name.contains("defconfig")
        };
        let config: Vec<&(&SourceFile, &PathBuf)> = found
            .iter()
            .filter(|(s, p)| !s.patch && is_config(p))
            .collect();
        let (defconfigs, rest): (Vec<_>, Vec<_>) = config
            .into_iter()
            .partition(|(_, p)| p.to_string_lossy().contains("defconfig"));
        if let Some(name) = certain(ds, "KBUILD_DEFCONFIG") {
            let statement = origin(ds, "KBUILD_DEFCONFIG", &name).1;
            match configs.map(|d| d.join(&name)) {
                Some(p) if disk.is_file(&p) => inputs.push(Input {
                    name: p.display().to_string(),
                    from: format!("KBUILD_DEFCONFIG {name}"),
                    statement,
                }),
                Some(p) => self.notes.push(format!(
                    "warning: KBUILD_DEFCONFIG {name} is not in the source tree ({}): do_kernel_metadata stops there",
                    p.display()
                )),
                None => self.notes.push(format!(
                    "warning: KBUILD_DEFCONFIG {name} is a file of the kernel source, which is not unpacked: its options are not listed"
                )),
            }
            if !defconfigs.is_empty() {
                self.notes.push(
                    "warning: the defconfig of SRC_URI is dropped, because KBUILD_DEFCONFIG is set"
                        .into(),
                );
            }
        } else {
            inputs.extend(defconfigs.iter().map(|(s, p)| of_source(s, p)));
        }
        // The BSP definition for KMACHINE and LINUX_KERNEL_TYPE.
        let machine = certain(ds, "KMACHINE").unwrap_or_default();
        let ktype = certain(ds, "LINUX_KERNEL_TYPE").unwrap_or_default();
        match kmeta::bsp_definition(disk, &includes, &machine, &ktype) {
            Some((p, n)) => {
                if n > 1 {
                    self.notes.push(format!("warning: {n} files define {machine}/{ktype}; the build takes one of them by its place in a sorted list, here {}", p.display()));
                }
                inputs.push(Input {
                    name: p.display().to_string(),
                    from: format!("KMACHINE {machine}"),
                    statement: origin(ds, "KMACHINE", &machine).1,
                });
            }
            None if absent.is_empty() && inputs.is_empty() => self.notes.push(format!(
                "warning: no .scc file defines KMACHINE {machine} with KTYPE {ktype} and there is no defconfig: do_kernel_metadata stops there"
            )),
            None => {}
        }
        inputs.extend(rest.iter().map(|(s, p)| of_source(s, p)));
        let mut closed = Vec::new();
        for f in ds
            .value("KERNEL_FEATURES")
            .map(|v| v.text)
            .unwrap_or_default()
            .split_whitespace()
        {
            let file = match f {
                "rust" => "features/kernel-rust/kernel-rust.scc",
                f => f,
            };
            let bare = file.split(':').next().unwrap_or(file);
            if includes.find(disk, bare, None).is_none() {
                closed.push(f.to_string());
                continue;
            }
            inputs.push(Input {
                name: file.to_string(),
                from: format!("KERNEL_FEATURES {f}"),
                statement: origin(ds, "KERNEL_FEATURES", f).1,
            });
        }
        if !absent.is_empty() {
            self.notes.push(format!(
                "warning: the kernel metadata repository {} is not unpacked (bitbake -c unpack {}): the BSP definition and {} KERNEL_FEATURES in it are not opened, and what they set is not listed: {}",
                absent.join(", "),
                self.recipe,
                closed.len(),
                closed.join(" ")
            ));
        } else if !closed.is_empty() {
            let stops = certain(ds, "KERNEL_DANGLING_FEATURES_WARN_ONLY").is_none();
            self.notes.push(format!(
                "warning: KERNEL_FEATURES not found on the search path{}: {}",
                if stops {
                    " (do_kernel_metadata stops there)"
                } else {
                    " and dropped"
                },
                closed.join(" ")
            ));
        }

        let names: Vec<String> = inputs.iter().map(|i| i.name.clone()).collect();
        let queue = kmeta::expand(disk, &includes, &names);
        for p in queue.problems.iter().take(MAX_PROBLEMS) {
            self.notes.push(format!("warning: {p}"));
        }
        if queue.problems.len() > MAX_PROBLEMS {
            self.notes.push(format!(
                "warning: and {} more such problems",
                queue.problems.len() - MAX_PROBLEMS
            ));
        }
        self.compare_queue(disk, &queue);
        let modules = ds
            .value("KMETA_CONFIG_FEATURES")
            .is_some_and(|v| v.text.contains("prefer-modules"));
        for f in queue.fragments {
            let input = &inputs[f.input];
            let mut settings = kmeta::settings(&disk.read(&f.path).unwrap_or_default());
            if let Some(e) = settings
                .iter()
                .filter_map(|s| s.override_expr.as_deref())
                .find(|e| *e != "$MODULE_OR_Y")
            {
                self.notes.push(format!(
                    "warning: {}: `# OVERRIDE:{e}` is not modelled; the values are those written",
                    f.path.display()
                ));
            }
            if modules {
                for s in &mut settings {
                    if s.override_expr.as_deref() == Some("$MODULE_OR_Y") {
                        s.value = format!("m{}", s.value.get(1..).unwrap_or(""));
                    }
                }
            }
            self.merged.push(Merged {
                kind: f.kind,
                from: input.from.clone(),
                statement: input.statement.clone(),
                settings,
                path: f.path,
            });
        }
    }

    /// The fragments as the last build queued them, for when the metadata repository is gone
    /// (`rm_work`) but the source tree is not. False when there is no queue.
    fn take_queue(&mut self, disk: &Disk) -> bool {
        let Some(meta) = self.source.as_ref().map(|s| s.join(".kernel-meta")) else {
            return false;
        };
        let Some(queue) = disk.read(&meta.join("config.queue")) else {
            return false;
        };
        self.short.push(("last-build".into(), meta.clone()));
        for l in queue.lines() {
            let (file, kind) = l.split_once(" # ").unwrap_or((l, "-"));
            let path = meta.join(file.trim());
            self.merged.push(Merged {
                kind: kind.trim().to_string(),
                from: "the last build".into(),
                statement: None,
                settings: kmeta::settings(&disk.read(&path).unwrap_or_default()),
                path,
            });
        }
        self.notes.push("warning: the kernel metadata repository is not in the work directory any more (rm_work): the list is the one the last build used, and changes made since are not in it".into());
        true
    }

    /// Says when the fragments are not those of the last build.
    fn compare_queue(&mut self, disk: &Disk, queue: &kmeta::Queue) {
        let Some(built) = self
            .source
            .as_ref()
            .and_then(|s| disk.read(&s.join(".kernel-meta/config.queue")))
        else {
            return;
        };
        let clean = |s: &str| s.replace("/./", "/");
        let then: Vec<String> = built
            .lines()
            .map(|l| clean(l.split(" #").next().unwrap_or(l).trim()))
            .collect();
        let now: Vec<String> = queue.fragments.iter().map(|f| clean(&f.queued)).collect();
        if then == now {
            return;
        }
        let list = |a: &[String], b: &[String]| {
            let only: Vec<&str> = a
                .iter()
                .filter(|x| !b.contains(x))
                .map(|x| x.rsplit('/').next().unwrap_or(x))
                .collect();
            let shown = only.iter().take(5).copied().collect::<Vec<_>>().join(", ");
            match only.len() {
                0 => "none".to_string(),
                n if n > 5 => format!("{shown} and {} more", n - 5),
                _ => shown,
            }
        };
        self.notes.push(format!(
            "note: the last build merged another list (its .config does not show this one yet): new since: {}; gone since: {}{}",
            list(&now, &then),
            list(&then, &now),
            if now.iter().collect::<BTreeSet<_>>() == then.iter().collect::<BTreeSet<_>>() {
                "; only the order differs"
            } else {
                ""
            }
        ));
    }

    /// A recipe without kernel-yocto: a defconfig, and the `.cfg` files of `SRC_URI` if
    /// something merges them.
    fn plain(
        &mut self,
        disk: &Disk,
        ds: &DataStore,
        sources: &[SourceFile],
        kernel: bool,
        merges: bool,
    ) {
        let mut configs: Vec<(PathBuf, String, Option<String>)> = Vec::new();
        // Machines set UBOOT_MACHINE for every recipe; it counts where U-Boot is configured.
        let uboot = ds.files().iter().any(|f| {
            f.loc
                .path
                .file_name()
                .is_some_and(|n| n == "uboot-config.bbclass")
        });
        let base = ds
            .value("UBOOT_MACHINE")
            .filter(|v| uboot && v.unresolved.is_empty() && !v.text.contains("${"))
            .map(|v| v.text);
        for name in base.iter().flat_map(|v| v.split_whitespace()) {
            let statement = origin(ds, "UBOOT_MACHINE", name).1;
            match self.source.as_ref().map(|s| s.join("configs").join(name)) {
                Some(p) if disk.is_file(&p) => {
                    configs.push((p, format!("UBOOT_MACHINE {name}"), statement));
                }
                _ => self.notes.push(format!(
                    "note: the base configuration {name} (UBOOT_MACHINE) is a file of the source, which is not unpacked: its options are not listed"
                )),
            }
        }
        if uboot && certain(ds, "UBOOT_FRAGMENTS").is_some() {
            self.notes.push("note: UBOOT_FRAGMENTS (files of the source tree) are merged too, before SRC_URI's, and not listed".into());
        }
        let found = || {
            sources
                .iter()
                .filter(|s| !s.is_dir)
                .filter_map(|s| Some((s, s.found.as_ref()?)))
        };
        for (s, p) in found().filter(|(_, p)| p.file_name().is_some_and(|n| n == "defconfig")) {
            configs.push((
                p.clone(),
                "SRC_URI".into(),
                s.loc.as_ref().map(ToString::to_string),
            ));
        }
        let mut ignored = Vec::new();
        let mut push = |path: PathBuf, kind: &str, from: String, statement: Option<String>| {
            self.merged.push(Merged {
                settings: kmeta::settings(&disk.read(&path).unwrap_or_default()),
                path,
                kind: kind.into(),
                from,
                statement,
            });
        };
        let none = configs.is_empty() && base.is_none();
        for (p, from, statement) in configs {
            push(p, "defconfig", from, statement);
        }
        for (s, p) in found().filter(|(_, p)| p.extension().is_some_and(|e| e == "cfg")) {
            let kind = if merges { "fragment" } else { "ignored" };
            if !merges {
                ignored.push(s.path.clone());
            }
            push(
                p.clone(),
                kind,
                "SRC_URI".into(),
                s.loc.as_ref().map(ToString::to_string),
            );
        }
        if !ignored.is_empty() {
            self.notes.push(format!(
                "warning: nothing merges {}: no function of {} uses merge_config.sh or find_cfgs. {}",
                ignored.join(", "),
                self.recipe,
                if kernel {
                    "kernel.bbclass takes only the defconfig; fragments need `inherit kernel-yocto` (or a do_configure that merges them)"
                } else {
                    "Merge them in do_configure: merge_config.sh -m .config ${@' '.join(find_cfgs(d))}"
                }
            ));
        }
        if none {
            self.notes.push(format!("note: {} has no defconfig in SRC_URI: its own functions choose the base configuration, which is not listed", self.recipe));
        }
        self.notes.push(format!("note: the functions of {} may change the configuration besides (recipe show=outline lists them)", self.recipe));
    }

    /// The `.config` of the last build: in `B`, else in the shared kernel artifacts, which
    /// `rm_work` keeps.
    fn find_built(&mut self, disk: &Disk, ds: &DataStore, kernel: bool) {
        let mut tried = Vec::new();
        for v in ["B", "STAGING_KERNEL_BUILDDIR"] {
            if v != "B" && !kernel {
                continue;
            }
            if let Some(d) = certain(ds, v) {
                tried.push(PathBuf::from(d).join(".config"));
            }
        }
        for p in tried {
            if let Some(text) = disk.read(&p) {
                self.built = Some((p, kmeta::final_settings(&text)));
                break;
            }
        }
        let Some((p, _)) = &self.built else {
            return;
        };
        let at = |p: &Path| disk.0.confine(p).ok()?.metadata().ok()?.modified().ok();
        let newer: Vec<String> = self
            .merged
            .iter()
            .filter(|m| {
                !m.path.starts_with(
                    disk.0
                        .build_dir
                        .as_deref()
                        .unwrap_or(Path::new("/nonexistent")),
                )
            })
            .filter(|m| at(&m.path) > at(p))
            .filter_map(|m| Some(m.path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        if !newer.is_empty() {
            self.notes.push(format!(
                "note: written after the .config: {} (its .config may not have what they say now)",
                newer.join(", ")
            ));
        }
    }

    /// The Kconfig files of the unpacked source.
    fn symbols(&self, ctx: &Ctx) -> Option<kconfig::Symbols> {
        let source = self.source.as_ref()?;
        let disk = Disk(&ctx.workspace);
        let root = ["Kconfig", "Config.in"]
            .into_iter()
            .find(|r| disk.is_file(&source.join(r)))?;
        Some(kconfig::read_tree(root, &self.arch, &|p| {
            disk.read(&source.join(p))
        }))
    }

    fn values(&self) -> Values {
        self.built
            .iter()
            .flat_map(|(_, m)| m)
            .map(|(k, s)| {
                (
                    k.strip_prefix("CONFIG_").unwrap_or(k).to_string(),
                    s.value.clone(),
                )
            })
            .collect()
    }

    /// A path as a pointer: short for the metadata repository.
    fn shown(&self, ctx: &Ctx, p: &Path) -> String {
        for (name, dir) in &self.short {
            if let Ok(rel) = p.strip_prefix(dir) {
                return format!("{name}:{}", rel.display());
            }
        }
        pkgdata::shown(ctx, p)
    }

    /// The note that explains the short names used in `t`'s pointers.
    fn short_note(&self, ctx: &Ctx, t: &mut Table) {
        for (name, dir) in &self.short {
            t.note(&format!("note: {name}: is {}", pkgdata::shown(ctx, dir)));
        }
    }

    fn list(&self, ctx: &Ctx) -> Table {
        let mut t = Table::new(&["order", "file", "kind", "options", "from", "loc"]);
        let mut order = 0;
        for m in &self.merged {
            let n = if m.kind == "ignored" {
                "-".to_string()
            } else {
                order += 1;
                order.to_string()
            };
            t.row(&[
                &n,
                &self.shown(ctx, &m.path),
                &m.kind,
                &m.settings.len().to_string(),
                &m.from,
                m.statement.as_deref().unwrap_or("-"),
            ]);
        }
        if order > 0 {
            t.note("note: merged in this order: a later file wins. loc is the statement that brings the file in");
        }
        self.short_note(ctx, &mut t);
        if let Some((p, _)) = &self.built {
            t.note(&format!(
                "note: the built configuration is {}; show=unmet lists what did not end up in it",
                pkgdata::shown(ctx, p)
            ));
        }
        t
    }

    /// Where each option is set last.
    fn requested(&self) -> BTreeMap<&str, (&Merged, &Setting)> {
        self.merged
            .iter()
            .filter(|m| m.kind != "ignored")
            .flat_map(|m| m.settings.iter().map(move |s| (s.option.as_str(), (m, s))))
            .collect()
    }

    fn option(&self, ctx: &Ctx, option: &str) -> Table {
        let name = option.strip_prefix("CONFIG_").unwrap_or(option);
        let mut t = Table::new(&["status", "value", "set in", "from", "loc"]);
        let hits: Vec<(&Merged, &Setting)> = self
            .merged
            .iter()
            .flat_map(|m| m.settings.iter().map(move |s| (m, s)))
            .filter(|(_, s)| s.option == option)
            .collect();
        let last = hits.iter().rposition(|(m, _)| m.kind != "ignored");
        for (i, (m, s)) in hits.iter().enumerate() {
            let status = if m.kind == "ignored" {
                "ignored"
            } else if Some(i) == last {
                "applied"
            } else if last.is_some_and(|l| hits[l].1.value == s.value) {
                "repeated"
            } else {
                "overridden"
            };
            t.row(&[
                status,
                &s.value,
                &format!("{}:{}", self.shown(ctx, &m.path), s.line),
                &m.from,
                m.statement.as_deref().unwrap_or("-"),
            ]);
        }
        let wanted = last.map(|i| hits[i].1.value.as_str());
        match wanted {
            Some(v) => t.note(&format!("asked for: {option}={v}")),
            None => t.note(&format!("asked for: no file listed here sets {option}")),
        }
        let symbols = self.symbols(ctx);
        let values = self.values();
        if let Some((p, built)) = &self.built {
            let text = match built.get(option) {
                Some(s) => format!(
                    "built: {option}={} ({}:{})",
                    s.value,
                    pkgdata::shown(ctx, p),
                    s.line
                ),
                None => format!("built: {option} is not in {}", pkgdata::shown(ctx, p)),
            };
            t.note(&text);
        } else {
            t.note(
                "built: no .config of a build is found, so whether it takes effect is not known",
            );
        }
        let mut settable = true;
        if let Some(s) = &symbols {
            for d in s.definitions.get(name).into_iter().flatten().take(3) {
                let kind = if d.kind.is_empty() { "symbol" } else { &d.kind };
                t.note(&format!(
                    "defined: {}:{} {kind}{}{}",
                    d.file.display(),
                    d.line,
                    if d.prompt { "" } else { ", no prompt" },
                    if d.depends.is_empty() {
                        String::new()
                    } else {
                        format!(", depends on {}", d.depends.join(" && "))
                    }
                ));
            }
            let defs = s.definitions.get(name);
            settable = defs.is_some_and(|d| d.iter().any(|d| d.prompt));
            let actual = values.get(name).map_or("n", String::as_str);
            let reason = |v: &str| kconfig::why_not(s, &values, name, v);
            match wanted {
                // Said without a build too: no build can have it.
                _ if defs.is_none() => {
                    if let Some(r) = reason("y") {
                        t.note(&format!("why: {r}"));
                    }
                }
                _ if self.built.is_none() => {}
                Some(w) if w != actual => {
                    settable = false;
                    t.note(&match reason(w) {
                        Some(r) => format!("why: {r}"),
                        None => "why: not found: its dependencies hold in this .config (it may be older than the fragments, or changed by a function of the recipe)".into(),
                    });
                }
                None if actual == "n" => t.note(&match reason("y") {
                    Some(r) => format!("to set it: {r}"),
                    None => "to set it: a fragment is enough, what it depends on is set".into(),
                }),
                _ => {}
            }
        } else {
            t.note("note: the source is not unpacked, so whether the option exists and what it depends on is not checked");
        }
        if settable {
            t.note(&format!(
                "change it: scaffold kind=bbappend name={} options={{\"files\":[{{\"name\":\"<name>.cfg\",\"content\":\"{option}=<value>\\n\"}}]}}",
                self.recipe
            ));
        }
        self.short_note(ctx, &mut t);
        t
    }

    fn unmet(&self, ctx: &Ctx) -> Result<Table> {
        let Some((p, built)) = &self.built else {
            return Err(Error::NotFound {
                what: format!(
                    "a .config of {}: build it first (bitbake -c configure {}; sous-chef does not)",
                    self.recipe, self.recipe
                ),
            });
        };
        let symbols = self.symbols(ctx);
        let values = self.values();
        let mut t = Table::new(&["option", "asked", "built", "why", "set in"]);
        let requested = self.requested();
        for (option, (m, s)) in &requested {
            let actual = built.get(*option).map_or("n", |b| b.value.as_str());
            if actual == s.value {
                continue;
            }
            let name = option.strip_prefix("CONFIG_").unwrap_or(option);
            let why = symbols
                .as_ref()
                .and_then(|y| kconfig::why_not(y, &values, name, &s.value));
            t.row(&[
                option,
                &s.value,
                actual,
                why.as_deref().unwrap_or("not found"),
                &format!("{}:{}", self.shown(ctx, &m.path), s.line),
            ]);
        }
        t.note(&format!(
            "note: {} of {} options asked for differ in {}",
            t.len(),
            requested.len(),
            pkgdata::shown(ctx, p)
        ));
        if symbols.is_none() {
            t.note("note: the source is not unpacked, so no reason can be given");
        }
        self.short_note(ctx, &mut t);
        Ok(t)
    }
}
