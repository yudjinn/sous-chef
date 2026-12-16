//! Kernel feature descriptions (`.scc`) and configuration fragments (`.cfg`).
//!
//! A Rust reading of what OE-core's `kern-tools` (`spp`, `scc`) make of the files
//! `kernel-yocto.bbclass` hands them: the list of fragments, in merge order, that they write
//! to `.kernel-meta/config.queue`. Checked against such a queue
//! (docs/bitbake-semantics.md, "Kernel configuration").
//!
//! An `.scc` file is a shell script run after `spp` has put every `include` in place, so an
//! `include` inside a false `if` still costs nothing: its commands are not run. The commands
//! that matter here are `include`, `kconf`, `define`, `branch` and `if`; patches and merges
//! are left alone. Anything else is reported in [`Queue::problems`], never skipped silently.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Includes nested deeper than this are a loop.
const MAX_DEPTH: usize = 40;

/// One setting in a fragment or a `.config`: `CONFIG_X=v`, or `# CONFIG_X is not set`
/// (value `n`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// With the `CONFIG_` prefix.
    pub option: String,
    pub value: String,
    pub line: u32,
    /// The text after `# OVERRIDE:`, if any.
    pub override_expr: Option<String>,
}

/// The settings of a file, in order. Lines `merge_config.sh` does not see are skipped, as it
/// does.
pub fn settings(text: &str) -> Vec<Setting> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = u32::try_from(i + 1).unwrap_or(u32::MAX);
        let l = raw.trim_end();
        if let Some(name) = l
            .strip_prefix("# ")
            .and_then(|r| r.strip_suffix(" is not set"))
            .filter(|n| is_option(n))
        {
            out.push(Setting {
                option: name.to_string(),
                value: "n".into(),
                line,
                override_expr: None,
            });
            continue;
        }
        let Some((name, value)) = l.split_once('=').filter(|(n, _)| is_option(n)) else {
            continue;
        };
        let override_expr = value
            .split_once("# OVERRIDE:")
            .map(|(_, e)| e.trim().to_string());
        // Kconfig reads a string to its closing quote; a comment after another value is not
        // part of it.
        let value = match value.strip_prefix('"').and_then(|r| r.rfind('"')) {
            Some(end) => &value[..end + 2],
            None => value.split(" #").next().unwrap_or(value).trim_end(),
        };
        out.push(Setting {
            option: name.to_string(),
            value: value.to_string(),
            line,
            override_expr,
        });
    }
    out
}

fn is_option(s: &str) -> bool {
    s.strip_prefix("CONFIG_")
        .is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

/// The last setting of each option, as a file read by Kconfig leaves it.
pub fn final_settings(text: &str) -> BTreeMap<String, Setting> {
    settings(text)
        .into_iter()
        .map(|s| (s.option.clone(), s))
        .collect()
}

/// Files as the tools see them. Every access goes through this, so the caller decides what
/// may be read.
pub trait Files {
    fn read(&self, path: &Path) -> Option<String>;
    fn is_file(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;
    /// Every `.scc` file below `dir`.
    fn scc_files(&self, dir: &Path) -> Vec<PathBuf>;
}

/// The `-I` search path.
#[derive(Debug, Clone, Default)]
pub struct Includes {
    /// The directory where the build has it (its length decides the order) and where it can
    /// be read.
    dirs: Vec<(PathBuf, PathBuf)>,
}

impl Includes {
    /// Adds a directory that exists; `built` is its path in the build, `disk` where it is.
    pub fn add(&mut self, files: &dyn Files, built: &Path, disk: &Path) {
        if files.is_dir(disk) && !self.dirs.iter().any(|(b, _)| b == built) {
            self.dirs.push((built.to_path_buf(), disk.to_path_buf()));
        }
    }

    /// `spp` sorts the path by length, longest first (`sort -nr` on `<length> <path>`).
    pub fn sort(&mut self) {
        let key = |p: &Path| {
            let s = p.to_string_lossy().into_owned();
            (s.chars().count(), s)
        };
        self.dirs.sort_by_key(|(b, _)| std::cmp::Reverse(key(b)));
    }

    /// The directories to read, in search order.
    pub fn disk(&self) -> impl Iterator<Item = &Path> {
        self.dirs.iter().map(|(_, d)| d.as_path())
    }

    /// `search_include_paths` of `spp`: `name` on the path, with the extension it has (none:
    /// `.scc`), as a file, or as a directory holding a file of that name.
    pub fn find(&self, files: &dyn Files, name: &str, extra: Option<&Path>) -> Option<PathBuf> {
        if name.starts_with('/') {
            let p = PathBuf::from(name);
            return files.is_file(&p).then_some(p);
        }
        let ext = [".patch", ".cfg", ".config", ".scc"]
            .into_iter()
            .find(|e| name.ends_with(e))
            .unwrap_or(if name.ends_with("defconfig") {
                ""
            } else {
                ".scc"
            });
        let target = name.strip_suffix(ext).unwrap_or(name);
        let base = target.rsplit('/').next().unwrap_or(target);
        self.disk().chain(extra).find_map(|dir| {
            [
                format!("{target}{ext}"),
                target.to_string(),
                format!("{target}/{target}{ext}"),
                format!("{target}/{target}"),
                format!("{target}/{base}{ext}"),
            ]
            .into_iter()
            .map(|c| dir.join(c))
            .find(|p| files.is_file(p))
            .map(|p| normal(&p))
        })
    }

    /// The path of `file` below the first (longest) include directory that holds it: what
    /// the tools name its copy after.
    fn relative(&self, file: &Path) -> PathBuf {
        self.disk()
            .find_map(|d| file.strip_prefix(d).ok())
            .unwrap_or_else(|| file.strip_prefix("/").unwrap_or(file))
            .to_path_buf()
    }
}

/// `path` without `.` and `..`, as `readlink -f` gives the tools a file they searched for.
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// `spp --find -DKMACHINE=<machine> -DKTYPE=<ktype>`: the `.scc` file that defines both.
/// The second value is how many files do (more than one: the tool's choice depends on the
/// sort order of their paths).
pub fn bsp_definition(
    files: &dyn Files,
    includes: &Includes,
    machine: &str,
    ktype: &str,
) -> Option<(PathBuf, usize)> {
    let defines = |text: &str, word: &str| {
        text.lines().any(|l| {
            l.trim_start().starts_with("define")
                && l.trim_start()["define".len()..].trim_end().ends_with(word)
        })
    };
    let mut all: Vec<PathBuf> = includes.disk().flat_map(|d| files.scc_files(d)).collect();
    all.sort();
    all.dedup();
    let both: Vec<PathBuf> = all
        .into_iter()
        .filter(|p| {
            files
                .read(p)
                .is_some_and(|t| defines(&t, machine) && (machine == ktype || defines(&t, ktype)))
        })
        .collect();
    // `cut -f2 -d' '` of the list: the second of several, the only one of one.
    let n = both.len();
    both.into_iter().take(2).next_back().map(|p| (p, n))
}

/// One fragment of the merge queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    pub path: PathBuf,
    /// `hardware`, `non-hardware`, ... as `kconf` says.
    pub kind: String,
    /// Index into the inputs: which of them brought it.
    pub input: usize,
    /// The `.scc` files that lead to it, the input's own first.
    pub via: Vec<PathBuf>,
    /// `configs/<branch>/<path>`: its line in `config.queue`.
    pub queued: String,
}

/// What the inputs expand to.
#[derive(Debug, Clone, Default)]
pub struct Queue {
    pub fragments: Vec<Fragment>,
    /// What was not found or not understood, one sentence each.
    pub problems: Vec<String>,
}

/// `scc <inputs>`: every input in turn, `.scc` files expanded.
pub fn expand(files: &dyn Files, includes: &Includes, inputs: &[String]) -> Queue {
    let mut run = Run {
        files,
        includes,
        vars: HashMap::new(),
        branch: String::new(),
        out: Queue::default(),
        input: 0,
        via: Vec::new(),
    };
    for (i, input) in inputs.iter().enumerate() {
        run.input = i;
        run.process(input, None, false, true);
    }
    let mut copies: HashMap<&str, &Path> = HashMap::new();
    let mut clashes = Vec::new();
    for f in &run.out.fragments {
        if let Some(other) = copies.insert(&f.queued, &f.path)
            && other != f.path
        {
            clashes.push(format!(
                "{} and {} are both copied to {}: the second replaces the first, whose settings are lost",
                other.display(),
                f.path.display(),
                f.queued
            ));
        }
    }
    run.out.problems.extend(clashes);
    run.out
}

struct Run<'a> {
    files: &'a dyn Files,
    includes: &'a Includes,
    vars: HashMap<String, String>,
    branch: String,
    out: Queue,
    input: usize,
    via: Vec<PathBuf>,
}

impl Run<'_> {
    /// `process_file` of `spp` and the execution of its result. `run`: whether the commands
    /// are executed (false inside an `if` that does not hold).
    fn process(&mut self, name: &str, from: Option<&Path>, nocfg: bool, run: bool) {
        let (name, specifier) = match name.split_once(':') {
            Some((n, s)) => (n, s),
            None => (name, ""),
        };
        let here = from.and_then(Path::parent);
        if name.ends_with(".patch") || name.ends_with(".diff") {
            return;
        }
        let Some(path) = self.includes.find(self.files, name, here) else {
            if run {
                let by = from
                    .map(|f| format!(", included from {}", f.display()))
                    .unwrap_or_default();
                self.out.problems.push(format!("{name} is not found{by}"));
            }
            return;
        };
        let is_fragment =
            [".cfg", ".config"].iter().any(|e| name.ends_with(e)) || name.ends_with("defconfig");
        if is_fragment {
            let kind = if specifier == "required" {
                "hardware"
            } else {
                "non-hardware"
            };
            if run {
                self.fragment(path, kind);
            }
            return;
        }
        if self.via.len() >= MAX_DEPTH {
            self.out
                .problems
                .push(format!("{} includes itself", path.display()));
            return;
        }
        let Some(text) = self.files.read(&path) else {
            self.out
                .problems
                .push(format!("{} cannot be read", path.display()));
            return;
        };
        self.via.push(path.clone());
        self.script(&text, &path, nocfg, run);
        self.via.pop();
    }

    fn fragment(&mut self, path: PathBuf, kind: &str) {
        let mut queued = PathBuf::from("configs");
        queued.push(&self.branch);
        queued.push(self.includes.relative(&path));
        self.out.fragments.push(Fragment {
            queued: queued.display().to_string(),
            path,
            kind: kind.to_string(),
            input: self.input,
            via: self.via.clone(),
        });
    }

    fn script(&mut self, text: &str, path: &Path, nocfg: bool, run: bool) {
        // One entry per open `if`: whether this branch runs, and whether one has already.
        let mut ifs: Vec<(bool, bool)> = Vec::new();
        // `read` without -r joins a line ending in a backslash with the next.
        let text = text.replace("\\\n", "");
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let active = run && ifs.iter().all(|(on, _)| *on);
            let words: Vec<&str> = line.split_whitespace().collect();
            // `spp` looks only at how a line begins: `kconfig` is a `kconf` too.
            let command = ["include", "kconf", "patch"]
                .into_iter()
                .find(|c| words[0].starts_with(c))
                .unwrap_or(words[0]);
            match command {
                "if" | "elif" => {
                    let cond = line[words[0].len()..]
                        .trim()
                        .trim_end_matches("then")
                        .trim();
                    let cond = cond.trim_end_matches(';').trim();
                    let value = self.condition(cond);
                    if value.is_none() && active {
                        self.out.problems.push(format!(
                            "{}: the condition `{cond}` is not understood; taken as true",
                            path.display()
                        ));
                    }
                    let value = value.unwrap_or(true);
                    if words[0] == "if" {
                        ifs.push((value, value));
                    } else if let Some((on, done)) = ifs.last_mut() {
                        *on = value && !*done;
                        *done |= value;
                    }
                }
                "then" => {}
                "else" => {
                    if let Some((on, done)) = ifs.last_mut() {
                        *on = !*done;
                    }
                }
                "fi" => {
                    ifs.pop();
                }
                "include" => {
                    if let Some(name) = words.get(1) {
                        let inhibit = nocfg || words[2..].contains(&"nocfg");
                        self.process(name, Some(path), inhibit, active);
                    }
                }
                "kconf" => self.kconf(&words, path, nocfg, active),
                "force" if words.get(1) == Some(&"kconf") => {
                    self.kconf(&words[1..], path, false, active);
                }
                "as_module" if words.get(1) == Some(&"kconf") && active => {
                    self.out.problems.push(format!(
                        "{}: `as_module` is not modelled; the fragment is listed with the values it is written with",
                        path.display()
                    ));
                    self.kconf(&words[1..], path, nocfg, active);
                }
                "define" if active => {
                    if let Some(name) = words.get(1) {
                        let rest = line
                            .split_once(name)
                            .map(|(_, r)| r.trim())
                            .unwrap_or_default();
                        let value = self.substitute(first_word(rest));
                        self.vars.insert(name.to_string(), value);
                    }
                }
                "branch" if active => {
                    if let Some(name) = words.get(1) {
                        if !self.branch.is_empty() {
                            self.branch.push('/');
                        }
                        let name = self.substitute(name);
                        self.branch.push_str(&name);
                    }
                }
                "define" | "branch" | "as_module" | "patch" | "merge" | "mark" | "git" | "tag"
                | "set_kernel_version" => {}
                other if active => self.out.problems.push(format!(
                    "{}: `{other}` is not understood and left out",
                    path.display()
                )),
                _ => {}
            }
        }
    }

    /// `kconf <kind> <fragment>`.
    fn kconf(&mut self, words: &[&str], path: &Path, nocfg: bool, active: bool) {
        let (Some(kind), Some(name)) = (words.get(1), words.get(2)) else {
            return;
        };
        if nocfg || !active {
            return;
        }
        let beside = path.parent().map(|d| d.join(name));
        let found = beside
            .filter(|p| self.files.is_file(p))
            .or_else(|| self.includes.find(self.files, name, None));
        match found {
            Some(p) => self.fragment(p, kind),
            None => self.out.problems.push(format!(
                "{name} is not found, included from {}",
                path.display()
            )),
        }
    }

    /// The value of a shell condition made of `[ a = b ]` tests joined by `||` and `&&`
    /// (left to right, as the shell does). `None`: something else.
    fn condition(&self, text: &str) -> Option<bool> {
        let mut value: Option<bool> = None;
        let mut or = false;
        let mut rest = text.trim();
        loop {
            let inner = rest.strip_prefix('[')?;
            let end = inner.find(']')?;
            let words: Vec<String> = inner[..end]
                .split_whitespace()
                .map(|w| self.substitute(w.trim_matches('"')))
                .collect();
            let test = match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                [a, "=" | "==", b] => a == b,
                [a, "!=", b] => a != b,
                ["-n", a] => !a.is_empty(),
                ["-z", a] => a.is_empty(),
                _ => return None,
            };
            value = Some(match value {
                None => test,
                Some(v) if or => v || test,
                Some(v) => v && test,
            });
            rest = inner[end + 1..].trim();
            if rest.is_empty() {
                return value;
            }
            or = rest.starts_with("||");
            rest = rest
                .strip_prefix("||")
                .or_else(|| rest.strip_prefix("&&"))?
                .trim();
        }
    }

    /// `$NAME` and `${NAME}` replaced; one that is not defined is empty, as in the shell.
    fn substitute(&self, text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(i) = rest.find('$') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            let (name, tail) = match after.strip_prefix('{').and_then(|a| a.split_once('}')) {
                Some((n, t)) => (n, t),
                None => {
                    let n = after
                        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .unwrap_or(after.len());
                    after.split_at(n)
                }
            };
            out.push_str(self.vars.get(name).map_or("", String::as_str));
            rest = tail;
        }
        out.push_str(rest);
        out
    }
}

/// The first shell word: to the closing quote, or to the next space.
fn first_word(s: &str) -> &str {
    match s.strip_prefix('"') {
        Some(r) => r.split('"').next().unwrap_or(r),
        None => s.split_whitespace().next().unwrap_or(""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(BTreeMap<PathBuf, &'static str>);

    impl Files for Mem {
        fn read(&self, p: &Path) -> Option<String> {
            self.0.get(p).map(|s| s.to_string())
        }
        fn is_file(&self, p: &Path) -> bool {
            self.0.contains_key(p)
        }
        fn is_dir(&self, p: &Path) -> bool {
            self.0.keys().any(|k| k.starts_with(p) && k != p)
        }
        fn scc_files(&self, dir: &Path) -> Vec<PathBuf> {
            self.0
                .keys()
                .filter(|k| k.starts_with(dir) && k.extension().is_some_and(|e| e == "scc"))
                .cloned()
                .collect()
        }
    }

    fn setup(list: &[(&str, &'static str)]) -> (Mem, Includes) {
        let m = Mem(list.iter().map(|(p, t)| (PathBuf::from(p), *t)).collect());
        let mut i = Includes::default();
        i.add(&m, Path::new("/k"), Path::new("/k"));
        i.sort();
        (m, i)
    }

    fn names(q: &Queue) -> Vec<String> {
        q.fragments
            .iter()
            .map(|f| f.path.display().to_string())
            .collect()
    }

    #[test]
    fn values_and_unset_lines() {
        let s = settings(
            "CONFIG_A=y\n# CONFIG_B is not set\n#CONFIG_C=y\nCONFIG_D=\"a # b\"\n\
             CONFIG_E=y # OVERRIDE:$MODULE_OR_Y\nnoise=1\n",
        );
        let got: Vec<(&str, &str, u32)> = s
            .iter()
            .map(|s| (s.option.as_str(), s.value.as_str(), s.line))
            .collect();
        assert_eq!(
            got,
            [
                ("CONFIG_A", "y", 1),
                ("CONFIG_B", "n", 2),
                ("CONFIG_D", "\"a # b\"", 4),
                ("CONFIG_E", "y", 5)
            ]
        );
        assert_eq!(s[3].override_expr.as_deref(), Some("$MODULE_OR_Y"));
    }

    #[test]
    fn includes_conditions_and_nocfg() {
        let (m, i) = setup(&[
            (
                "/k/bsp/b.scc",
                "define KMACHINE box\ndefine KTYPE standard\ndefine KARCH arm\n\
                 include f/a.scc\ninclude f/x.scc nocfg\nkconf hardware b.cfg\n",
            ),
            ("/k/bsp/b.cfg", ""),
            (
                "/k/f/a.scc",
                "branch std\nkconf non-hardware a.cfg\n\
                 if [ \"$KARCH\" = \"x86\" ] || [ \"$KARCH\" = \"i386\" ]; then\n  kconf hardware x86.cfg\n\
                 else\n  kconf hardware arm.cfg\nfi\n",
            ),
            ("/k/f/a.cfg", ""),
            ("/k/f/arm.cfg", ""),
            (
                "/k/f/x.scc",
                "kconf non-hardware x.cfg\nforce kconf non-hardware y.cfg\n",
            ),
            ("/k/f/y.cfg", ""),
        ]);
        assert_eq!(
            bsp_definition(&m, &i, "box", "standard"),
            Some((PathBuf::from("/k/bsp/b.scc"), 1))
        );
        assert_eq!(bsp_definition(&m, &i, "box", "tiny"), None);
        let q = expand(&m, &i, &["bsp/b.scc".into()]);
        assert_eq!(
            names(&q),
            ["/k/f/a.cfg", "/k/f/arm.cfg", "/k/f/y.cfg", "/k/bsp/b.cfg"]
        );
        assert_eq!(q.fragments[0].queued, "configs/std/f/a.cfg");
        assert!(q.problems.is_empty(), "{:?}", q.problems);
    }

    #[test]
    fn what_is_not_understood_is_said() {
        let (m, i) = setup(&[
            (
                "/k/a.scc",
                "frobnicate x\ninclude gone.scc\nif test -f y; then\nkconf hardware a.cfg\nfi\n",
            ),
            ("/k/a.cfg", ""),
        ]);
        let q = expand(&m, &i, &["a.scc".into()]);
        assert_eq!(names(&q), ["/k/a.cfg"]);
        assert_eq!(q.problems.len(), 3, "{:?}", q.problems);
    }

    #[test]
    fn an_include_loop_ends() {
        let (m, i) = setup(&[("/k/a.scc", "include a.scc\n")]);
        assert_eq!(expand(&m, &i, &["a.scc".into()]).problems.len(), 1);
    }
}
