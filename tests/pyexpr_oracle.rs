//! The python subset of `eval::pyexpr` against the real helpers.
//!
//! `tests/fixtures/pyexpr/oracle.tsv` was written by `tests/fixtures/pyexpr/oracle.py`, which
//! runs every expression with BitBake 2.18's `lib/bb` and OE-core Wrynose's `meta/lib`
//! (`bb.utils`, `oe.utils`, `oe.types` imported from those trees, `eval(compile(code.strip(),
//! ..., "eval"))` with a `d` whose `getVar` returns the values given) for every pair of values
//! of `V` and `W` (`null` = unset), and records `str(result)` (a JSON string) or
//! `ERROR:<exception>`. The
//! other variables are fixed: `DISTRO_FEATURES = "a x11 opengl"`, `MLPREFIX = "lib32-"`,
//! `X_DEFAULTS = "c a b a"`, `X_OPTED_OUT = "b"`; the flag `V[f]` is `V`.
//!
//! The rule checked: whenever sous-chef evaluates an expression, the result is python's;
//! when python raises, sous-chef does not evaluate. Not evaluating where python succeeds is
//! allowed (outside the subset) and counted.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;

use sous_chef::eval::pydef::PyDef;
use sous_chef::eval::pyexpr::{self, Env, Stop};

/// The text of each `def` at the start of a line in `text`, to the next line that starts with
/// something else (as BitBake's parser ends a python function).
fn defs(text: &str) -> HashMap<String, String> {
    let re = regex::Regex::new(r"^def\s+(\w+)").unwrap();
    let mut out: HashMap<String, String> = HashMap::new();
    let mut now: Option<String> = None;
    for line in text.lines() {
        if let Some(m) = re.captures(line) {
            now = Some(m[1].to_string());
            out.insert(m[1].to_string(), String::new());
        } else if !line.starts_with([' ', '\t']) && !line.is_empty() {
            now = None;
        }
        if let Some(n) = &now {
            let t = out.get_mut(n).unwrap();
            t.push_str(line);
            t.push('\n');
        }
    }
    out
}

fn class_def(defs: &HashMap<String, String>, name: &str) -> Result<PyDef, Stop> {
    match defs.get(name) {
        Some(t) => PyDef::parse(name, t),
        None => Err(Stop::Unsupported(name.into())),
    }
}

struct Vars {
    vars: HashMap<String, String>,
    flags: HashMap<String, String>,
    defs: std::rc::Rc<HashMap<String, String>>,
}

impl Env for Vars {
    fn get_var(&mut self, name: &str) -> Result<Option<String>, Stop> {
        Ok(self.vars.get(name).cloned())
    }
    fn class_def(&mut self, name: &str) -> Result<PyDef, Stop> {
        class_def(&self.defs, name)
    }
    fn get_var_flag(&mut self, name: &str, flag: &str) -> Result<Option<String>, Stop> {
        Ok(self.flags.get(&format!("{name}[{flag}]")).cloned())
    }
    fn expand(&mut self, text: &str) -> Result<String, Stop> {
        // `${NAME}` replaced by its value, left when unset (the oracle's `d.expand`).
        let mut out = String::new();
        let mut rest = text;
        while let Some(p) = rest.find("${") {
            out.push_str(&rest[..p]);
            let after = &rest[p + 2..];
            match after.find('}') {
                Some(e) => {
                    let name = &after[..e];
                    match self.vars.get(name) {
                        Some(v) => out.push_str(v),
                        None => out.push_str(&rest[p..p + 3 + e]),
                    }
                    rest = &after[e + 1..];
                }
                None => {
                    out.push_str(&rest[p..]);
                    rest = "";
                }
            }
        }
        out.push_str(rest);
        Ok(out)
    }
}

fn json_opt(s: &str) -> Option<String> {
    if s == "null" {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(s).unwrap();
    Some(v.as_str().unwrap().to_string())
}

#[test]
fn subset_agrees_with_bitbake_and_oe_core() {
    let text = include_str!("fixtures/pyexpr/oracle.tsv");
    let mut lines = text.lines();
    let vs: Vec<Option<String>> = lines
        .next()
        .unwrap()
        .split('\t')
        .skip(1)
        .map(json_opt)
        .collect();
    let ws: Vec<Option<String>> = lines
        .next()
        .unwrap()
        .split('\t')
        .skip(1)
        .map(json_opt)
        .collect();
    assert_eq!(vs.len(), ws.len());
    let class_defs = std::rc::Rc::new(defs(include_str!("fixtures/pyexpr/defs.py")));
    let (mut agreed, mut skipped, mut python_ok, mut errors_left) = (0, 0, 0, 0);
    let mut wrong = Vec::new();
    let mut never: Vec<&str> = Vec::new();
    for line in lines {
        let mut cols = line.split('\t');
        let code = cols.next().unwrap();
        let results: Vec<&str> = cols.collect();
        assert_eq!(results.len(), vs.len(), "{code}");
        let mut evaluated_any = false;
        for ((v, w), expected) in vs.iter().zip(&ws).zip(&results) {
            let mut vars: HashMap<String, String> = [
                ("DISTRO_FEATURES", "a x11 opengl"),
                ("MLPREFIX", "lib32-"),
                ("X_DEFAULTS", "c a b a"),
                ("X_OPTED_OUT", "b"),
            ]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
            let mut flags = HashMap::new();
            if let Some(v) = v {
                vars.insert("V".into(), v.clone());
                flags.insert("V[f]".to_string(), v.clone());
            }
            if let Some(w) = w {
                vars.insert("W".into(), w.clone());
            }
            let mut env = Vars {
                vars,
                flags,
                defs: class_defs.clone(),
            };
            let got = pyexpr::parse(code)
                .and_then(|e| pyexpr::eval(&e, &mut env))
                .and_then(|v| pyexpr::to_text(&v));
            let python_error = expected.starts_with("ERROR:");
            let expected = if python_error {
                expected.to_string()
            } else {
                json_opt(expected).unwrap()
            };
            match (&got, python_error) {
                (Ok(g), false) if *g == expected => {
                    agreed += 1;
                    python_ok += 1;
                    evaluated_any = true;
                }
                (Ok(g), _) => wrong.push(format!(
                    "{code} V={v:?} W={w:?}: python {expected:?}, sous-chef {g:?}"
                )),
                (Err(_), false) => {
                    skipped += 1;
                    python_ok += 1;
                }
                (Err(_), true) => errors_left += 1,
            }
        }
        if !evaluated_any {
            never.push(code);
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    eprintln!(
        "agreed {agreed}, not evaluated where python succeeds {skipped} (of {python_ok}), python errors left unevaluated {errors_left}"
    );
    eprintln!("never evaluated: {never:?}");
    // Most of the oracle is in the subset; the rest are the cases it must refuse.
    assert!(agreed * 100 >= python_ok * 85, "{agreed} of {python_ok}");
}

/// The `${@...}` expressions of the live workspace's layers (OE-core, meta-arm, meta-kiss*):
/// how many are in the parsed subset, by the allowlisted functions they call. Ignored
/// (needs `SOUS_CHEF_LIVE`); reads files only.
#[test]
#[ignore = "needs the live environment: set SOUS_CHEF_LIVE and run with --ignored"]
fn live_corpus() {
    let Some(live) = std::env::var_os("SOUS_CHEF_LIVE") else {
        return;
    };
    let root = std::path::Path::new(&live).join("yocto-kiss");
    let re = regex::Regex::new(r"\$\{@(?:\{.*?\}|.)+?\}").unwrap();
    let mut total = 0usize;
    let mut parsed = 0usize;
    let mut by: std::collections::BTreeMap<&'static str, usize> = Default::default();
    let mut stack: Vec<std::path::PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n == "openembedded-core" || n == "meta-arm" || n.starts_with("meta-kiss")
            })
        })
        .collect();
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n != ".git") {
                    stack.push(p);
                }
                continue;
            }
            let ext = p.extension().and_then(|x| x.to_str()).unwrap_or("");
            if !matches!(ext, "bb" | "bbappend" | "bbclass" | "inc" | "conf") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&p) else {
                continue;
            };
            let joined = text.replace("\\\n", "");
            for line in joined.lines().filter(|l| !l.trim_start().starts_with('#')) {
                for m in re.find_iter(line) {
                    total += 1;
                    let code = &m.as_str()[3..m.as_str().len() - 1];
                    if let Ok(e) = pyexpr::parse(code) {
                        parsed += 1;
                        for f in e.funcs() {
                            *by.entry(f.name()).or_default() += 1;
                        }
                    }
                }
            }
        }
    }
    eprintln!("expressions {total}, in the parsed subset {parsed}");
    for (f, n) in &by {
        eprintln!("{n:6} {f}");
    }
    assert!(parsed * 2 > total, "{parsed} of {total}");
}

/// Every class function (`def` with a `d`) of the layers under `SOUS_CHEF_DEFS`, called with
/// many values of what it reads: what the interpreter answered is written to
/// `SOUS_CHEF_DEFS_OUT` as JSON, for `tests/fixtures/pyexpr/defs_check.py` to run with python.
#[test]
#[ignore = "needs layers: set SOUS_CHEF_DEFS and SOUS_CHEF_DEFS_OUT and run with --ignored"]
fn live_defs() {
    let (Some(root), Some(out)) = (
        std::env::var_os("SOUS_CHEF_DEFS"),
        std::env::var_os("SOUS_CHEF_DEFS_OUT"),
    ) else {
        return;
    };
    const VALUES: &[Option<&str>] = &[
        Some(""),
        None,
        Some("a"),
        Some("aarch64"),
        Some("x86_64"),
        Some("arm"),
        Some("linux"),
        Some("linux-gnueabi"),
        Some("python3-foo_bar.baz"),
        Some("libfoo-perl"),
        Some("1.22.3"),
        Some("5"),
        Some("1"),
        Some("0"),
        Some("cortexa53 crypto  vfpv4 neon"),
        Some("a b a"),
        Some("/usr/lib/../x//y"),
        Some("GPL-2.0-only & MIT | (BSD)"),
        Some("ccache gcc"),
        Some("x86-64-v3"),
        Some("lib32-foo-native"),
    ];
    struct Recorder {
        seed: u64,
        reads: std::collections::BTreeMap<String, Option<String>>,
        classes: std::collections::BTreeMap<String, bool>,
        defs: std::rc::Rc<HashMap<String, String>>,
        used: std::collections::BTreeSet<String>,
    }
    impl Recorder {
        fn pick(&self, name: &str) -> usize {
            let h = name
                .bytes()
                .fold(self.seed.wrapping_mul(0x9E37_79B9), |h, b| {
                    (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01B3)
                });
            (h >> 24) as usize
        }
        fn read(&mut self, name: &str) -> Option<String> {
            let v = VALUES[self.pick(name) % VALUES.len()].map(str::to_string);
            self.reads.insert(name.to_string(), v.clone());
            v
        }
    }
    impl Env for Recorder {
        fn get_var(&mut self, name: &str) -> Result<Option<String>, Stop> {
            Ok(self.read(name))
        }
        fn get_var_flag(&mut self, name: &str, flag: &str) -> Result<Option<String>, Stop> {
            Ok(self.read(&format!("{name}[{flag}]")))
        }
        fn expand(&mut self, text: &str) -> Result<String, Stop> {
            let re = regex::Regex::new(r"\$\{([^}]+)\}").unwrap();
            Ok(re
                .replace_all(text, |c: &regex::Captures<'_>| {
                    self.read(&c[1]).unwrap_or_else(|| c[0].to_string())
                })
                .into_owned())
        }
        fn inherits_class(&mut self, klass: &str) -> Result<bool, Stop> {
            let v = self.pick(klass).is_multiple_of(2);
            self.classes.insert(klass.to_string(), v);
            Ok(v)
        }
        fn class_def(&mut self, name: &str) -> Result<PyDef, Stop> {
            let d = class_def(&self.defs, name)?;
            self.used.insert(name.to_string());
            Ok(d)
        }
    }
    let mut files = Vec::new();
    let mut stack = vec![std::path::PathBuf::from(root)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() && !p.is_symlink() {
                if !p.ends_with(".git") {
                    stack.push(p);
                }
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| matches!(x, "bb" | "bbappend" | "bbclass" | "inc"))
            {
                files.push(p);
            }
        }
    }
    files.sort();
    let mut all = HashMap::new();
    let mut per_file = Vec::new();
    for f in files {
        let d = defs(&std::fs::read_to_string(&f).unwrap_or_default());
        all.extend(d.clone());
        per_file.push((f, d));
    }
    let (mut total, mut parsed, mut some) = (0, 0, 0);
    let mut rows = Vec::new();
    for (file, d) in &per_file {
        let mut here = all.clone();
        here.extend(d.clone());
        let here = std::rc::Rc::new(here);
        for (name, text) in d {
            let head = text.lines().next().unwrap();
            let Some(params) = head.split_once('(').and_then(|x| x.1.split_once(')')) else {
                continue;
            };
            let params: Vec<&str> = params
                .0
                .split(',')
                .map(|p| p.split('=').next().unwrap().trim())
                .filter(|p| !p.is_empty())
                .collect();
            total += 1;
            parsed += usize::from(PyDef::parse(name, text).is_ok());
            let mut any = false;
            for seed in 0..400u64 {
                let mut r = Recorder {
                    seed,
                    reads: Default::default(),
                    classes: Default::default(),
                    defs: here.clone(),
                    used: Default::default(),
                };
                let args: Vec<String> = params
                    .iter()
                    .map(|p| {
                        if *p == "d" {
                            return "d".to_string();
                        }
                        match VALUES[r.pick(p) % VALUES.len()] {
                            Some(v) if seed % 5 == 4 => format!("'{v}'.split()"),
                            Some(v) => format!("'{v}'"),
                            None => "None".into(),
                        }
                    })
                    .collect();
                let code = format!("{name}({})", args.join(", "));
                let Ok(v) = pyexpr::parse(&code)
                    .and_then(|e| pyexpr::eval(&e, &mut r))
                    .and_then(|v| pyexpr::to_text(&v))
                else {
                    continue;
                };
                any = true;
                let used: HashMap<&String, &String> =
                    r.used.iter().map(|n| (n, &here[n])).collect();
                rows.push(serde_json::json!({
                    "file": file, "code": code, "value": v, "reads": r.reads,
                    "classes": r.classes, "defs": used,
                }));
            }
            some += usize::from(any);
        }
    }
    eprintln!(
        "{total} functions, {parsed} parsed, {some} evaluated for some values, {} results",
        rows.len()
    );
    std::fs::write(out, serde_json::to_string(&rows).unwrap()).unwrap();
}
