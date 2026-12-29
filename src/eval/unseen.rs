//! Which *values* a python function that is not run may set under a name its text does not
//! give.
//!
//! The replay lists every variable an anonymous function writes by a literal name, and flags
//! its value. What stays is what a text search does not show: `d.setVar(name, ...)`, and
//! what a function does that is handed `d`. [`Analysis::function`] follows `d` through the
//! body: into the `def` functions of the metadata, into the layers' own python modules
//! (`lib/oe/qa.py`), and into the few BitBake functions whose effect is known ([`BITBAKE`]).
//! The result is every write that may reach a value and is not a literal one of the function
//! itself.
//!
//! A write to a **flag** is left out: `d.setVarFlag(task, 'postfuncs', ...)` changes no
//! value (BitBake `data_smart.py` keeps a value and the flags of a name apart; the flags
//! that are parts of a value, `_defaultval` and `:append`, are written only by a literal
//! flag name, which is looked for). So is a write to a copy (`bb.data.createCopy(d)`).
//!
//! The direction of every doubt is the same: a use of `d` that is not one of the forms below
//! (`d` stored in a name or an object, given to a function that is not found, `exec`) makes
//! the function one that may set any value.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex};

use regex::Regex;

/// Values a function may set without its text naming them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct Unseen {
    /// Every such name starts with this text; `None`: any name.
    pub prefix: Option<String>,
    /// The code that does it, for the reader.
    pub why: String,
}

/// BitBake functions that take the datastore and set no value of the metadata: they read it,
/// or write task flags and names BitBake keeps for itself (`__BBTASKS`). BitBake 2.0, 2.8 and
/// 2.18, `lib/bb/{utils,data,build,parse}.py`.
const BITBAKE: &[&str] = &[
    "bb.utils.contains",
    "bb.utils.contains_any",
    "bb.utils.filter",
    "bb.data.inherits_class",
    "bb.data.createCopy",
    "bb.data.expand",
    "bb.build.addtask",
    "bb.build.deltask",
    "bb.build.tasksbetween",
    "bb.build.preceedtask",
    "bb.build.listtasks",
    "bb.parse.mark_dependency",
];

/// Setting up the fetchers of some URLs: the `gomodgit` fetcher sets `SRCREV_<name>`
/// (`fetch2/gomod.py`); no other sets a value before it fetches.
const FETCH: &[&str] = &["bb.fetch2.Fetch", "bb.fetch.Fetch"];

const READS: &[&str] = &[
    "getVar",
    "getVarFlag",
    "getVarFlags",
    "expand",
    "expandWithRefs",
    "hasOverrides",
    "keys",
    "createCopy",
];
const VALUE_WRITES: &[&str] = &[
    "setVar",
    "setVarFilter",
    "appendVar",
    "prependVar",
    "delVar",
    "renameVar",
];
const FLAG_WRITES: &[&str] = &[
    "setVarFlag",
    "setVarFlags",
    "appendVarFlag",
    "prependVarFlag",
    "delVarFlag",
    "delVarFlags",
];

/// How deep calls are followed.
const MAX_DEPTH: usize = 12;

/// A name a statement writes, as far as the text gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Name {
    /// These names.
    Known(Vec<String>),
    /// Names starting with this text.
    Prefix(String),
    /// The function's own parameter of this index.
    Param(usize),
    Any,
}

#[derive(Debug, Clone)]
struct Call {
    callee: String,
    /// As written; what they name is worked out only for a callee that writes one of them.
    args: Vec<String>,
    /// Some argument is `*args`, `**kw` or `key=value`: positions are not reliable.
    loose: bool,
    /// The position of `d`.
    at: usize,
}

/// What one function's text does, before its calls are followed.
#[derive(Debug, Clone, Default)]
struct Local {
    params: Vec<String>,
    writes: Vec<(Name, String)>,
    calls: Vec<Call>,
    /// `from oe.cve_check import extend_cve_status`: local name to `(module, name)`.
    imports: BTreeMap<String, (String, String)>,
    /// It runs the functions a variable names ([`SITEINFO`]).
    hook: bool,
    text: String,
    /// The text without strings and comments ([`mask`]).
    code: String,
}

/// What a function does to the values of the datastore it is given.
#[derive(Debug, Clone, Default)]
struct Effects {
    params: Vec<String>,
    /// Names written by a literal in the function or in one it calls.
    names: BTreeSet<String>,
    unseen: BTreeSet<Unseen>,
    /// Writes to the name a parameter gives.
    by_param: BTreeMap<usize, String>,
}

/// Where the text of a function comes from.
pub(crate) trait Source {
    /// The metadata's `def <name>` in force.
    fn metadata_def(&self, name: &str) -> Option<String>;
    /// The text of `lib/<module>.py` in each layer that has it.
    fn modules(&self, module: &str) -> Vec<Arc<str>>;
    /// The words of a variable; `None` when its value is not certain.
    fn words(&self, var: &str) -> Option<Vec<String>>;
}

/// OE-core's `siteinfo_data_for_machine` (`siteinfo.bbclass`, the same text in Kirkstone,
/// Scarthgap and Wrynose) runs the functions `SITEINFO_EXTRA_DATAFUNCS` names, for a BSP
/// layer to add its own machine data: the only `eval` that is followed. Its lines, the
/// variable, and the position of `d` in the calls.
const SITEINFO: (&[&str], &str, usize) = (
    &[
        r#"extra_siteinfo = (d.getVar("SITEINFO_EXTRA_DATAFUNCS") or "").split()"#,
        "for m in extra_siteinfo:",
        r#"call = m + "(archinfo, osinfo, targetinfo, d)""#,
        r#"locs = { "archinfo" : archinfo, "osinfo" : osinfo, "targetinfo" : targetinfo, "d" : d}"#,
        "archinfo, osinfo, targetinfo = bb.utils.better_eval(call, locs)",
    ],
    "SITEINFO_EXTRA_DATAFUNCS",
    3,
);

/// Where the lines of [`SITEINFO`] start and end in `text`, when they are there one after
/// the other.
fn siteinfo_hook(text: &str) -> Option<std::ops::Range<usize>> {
    let first = text.find(SITEINFO.0[0])?;
    let mut end = first;
    for (want, line) in SITEINFO.0.iter().zip(text[first..].split_inclusive('\n')) {
        if line.trim() != *want {
            return None;
        }
        end += line.len();
    }
    Some(first..end)
}

/// The functions analysed so far, for one evaluation.
pub(crate) struct Analysis<'a> {
    source: &'a dyn Source,
    done: HashMap<(Option<String>, String), Arc<Effects>>,
    active: Vec<(Option<String>, String)>,
}

impl<'a> Analysis<'a> {
    pub(crate) fn new(source: &'a dyn Source) -> Analysis<'a> {
        Analysis {
            source,
            done: HashMap::new(),
            active: Vec::new(),
        }
    }

    /// The names the anonymous function `text` and the functions it calls set by a literal,
    /// and the values it may set besides.
    pub(crate) fn function(&mut self, text: &str) -> (BTreeSet<String>, Vec<Unseen>) {
        let e = self.effects(text, None);
        let mut out = e.unseen;
        for i in e.by_param.values() {
            out.insert(any(i));
        }
        // One entry that reaches any name says it all.
        if let Some(a) = out.iter().find(|u| u.prefix.is_none()).cloned() {
            return (e.names, vec![a]);
        }
        (e.names, out.into_iter().collect())
    }

    fn effects(&mut self, text: &str, module: Option<(&str, &str)>) -> Effects {
        let local = local_cached(text);
        let mut e = Effects {
            params: local.params.clone(),
            ..Effects::default()
        };
        for (name, why) in &local.writes {
            add(&mut e, name, why);
        }
        for c in &local.calls {
            self.call(&mut e, c, &local, module);
        }
        if local.hook {
            let (_, var, at) = SITEINFO;
            match self.source.words(var) {
                None => {
                    e.unseen.insert(any(&format!("the functions {var} names")));
                }
                Some(names) => {
                    for callee in names {
                        let c = Call {
                            callee,
                            args: Vec::new(),
                            loose: true,
                            at,
                        };
                        // They are functions of the metadata, wherever the caller is.
                        self.call(&mut e, &c, &Local::default(), None);
                    }
                }
            }
        }
        e
    }

    fn call(&mut self, e: &mut Effects, c: &Call, local: &Local, module: Option<(&str, &str)>) {
        let name = c.callee.as_str();
        if FETCH.contains(&name) {
            e.unseen.insert(Unseen {
                prefix: Some("SRCREV_".into()),
                why: format!("{name}(d)"),
            });
            return;
        }
        let imported = local.imports.get(name).cloned().or_else(|| {
            // A module's own `from x import y`, at its top.
            let (_, text) = module?;
            imports(text).get(name).cloned()
        });
        let found: Vec<Arc<Effects>> = if let Some((m, f)) = imported {
            self.library(&m, &f)
        } else if let Some((m, f)) = name.rsplit_once('.') {
            self.library(m, f)
        } else if let Some((m, text)) = module {
            self.resolve(
                (Some(m.to_string()), name.to_string()),
                || top_level(text, name).map(str::to_string),
                Some((m, text)),
            )
            .into_iter()
            .collect()
        } else {
            let source = self.source;
            self.resolve((None, name.to_string()), || source.metadata_def(name), None)
                .into_iter()
                .collect()
        };
        if found.is_empty() {
            e.unseen.insert(any(&format!("{name}(d)")));
            return;
        }
        for f in found {
            if f.params.get(c.at).is_none_or(|p| p != "d") {
                e.unseen.insert(any(&format!("{name}(d)")));
                continue;
            }
            e.names.extend(f.names.iter().cloned());
            e.unseen.extend(f.unseen.iter().cloned());
            for (i, why) in &f.by_param {
                match c.args.get(*i).filter(|_| !c.loose) {
                    Some(a) => {
                        let n = name_of(&local.text, &local.code, &local.params, Some((a, 0)));
                        add(e, &n, why);
                    }
                    None => {
                        e.unseen.insert(any(why));
                    }
                }
            }
        }
    }

    fn library(&mut self, module: &str, func: &str) -> Vec<Arc<Effects>> {
        // BitBake's own modules are not layers' files: only the known ones count.
        if module == "bb" || module.starts_with("bb.") {
            return Vec::new();
        }
        let texts = self.source.modules(module);
        let mut out = Vec::new();
        for (i, text) in texts.iter().enumerate() {
            if let Some(e) = self.resolve(
                (Some(format!("{module}#{i}")), func.to_string()),
                || top_level(text, func).map(str::to_string),
                Some((&format!("{module}#{i}"), text)),
            ) {
                out.push(e);
            }
        }
        out
    }

    fn resolve(
        &mut self,
        key: (Option<String>, String),
        text: impl FnOnce() -> Option<String>,
        module: Option<(&str, &str)>,
    ) -> Option<Arc<Effects>> {
        if let Some(e) = self.done.get(&key) {
            return Some(e.clone());
        }
        // A function that calls itself, or a chain too long: not followed.
        if self.active.contains(&key) || self.active.len() >= MAX_DEPTH {
            return None;
        }
        let text = text()?;
        self.active.push(key.clone());
        let e = Arc::new(self.effects(&text, module));
        self.active.pop();
        // Inside a cycle the result depends on where it was entered.
        if self.active.is_empty() || e.unseen.iter().all(|u| u.prefix.is_some()) {
            self.done.insert(key, e.clone());
        }
        Some(e)
    }
}

fn any(why: &str) -> Unseen {
    Unseen {
        prefix: None,
        why: why.to_string(),
    }
}

fn add(e: &mut Effects, name: &Name, why: &str) {
    match name {
        Name::Known(names) => e.names.extend(names.iter().cloned()),
        Name::Prefix(p) => {
            e.unseen.insert(Unseen {
                prefix: Some(p.clone()),
                why: why.to_string(),
            });
        }
        Name::Param(i) => {
            e.by_param.entry(*i).or_insert_with(|| why.to_string());
        }
        Name::Any => {
            e.unseen.insert(any(why));
        }
    }
}

/// [`local`], kept by text: every recipe has the same few functions.
fn local_cached(text: &str) -> Arc<Local> {
    static CACHE: LazyLock<Mutex<HashMap<String, Arc<Local>>>> = LazyLock::new(Default::default);
    if let Ok(c) = CACHE.lock()
        && let Some(l) = c.get(text)
    {
        return l.clone();
    }
    let l = Arc::new(local(text));
    if let Ok(mut c) = CACHE.lock() {
        c.insert(text.to_string(), l.clone());
    }
    l
}

fn local(text: &str) -> Local {
    let Some(code) = mask(text) else {
        return Local {
            writes: vec![(Name::Any, "code that could not be read".into())],
            ..Local::default()
        };
    };
    let mut out = Local {
        params: own_params(&code),
        imports: imports(text),
        ..Local::default()
    };
    let hook = siteinfo_hook(text);
    out.hook = hook.is_some();
    let in_hook = |at: usize| hook.as_ref().is_some_and(|h| h.contains(&at));
    if static_re(r"(?:^|[^\w])(?:better_)?(?:exec|eval)(?:_compile)?\s*\(")
        .is_none_or(|r| r.find_iter(&code).any(|m| !in_hook(m.start())))
    {
        out.writes.push((Name::Any, "exec or eval".into()));
    }
    let b = code.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    for (i, c) in b.iter().enumerate() {
        if *c != b'd'
            || (i > 0 && word(b[i - 1]))
            || b.get(i + 1).is_some_and(|c| word(*c))
            || in_hook(i)
        {
            continue;
        }
        let line = || {
            let from = text[..i].rfind('\n').map_or(0, |p| p + 1);
            let to = text[i..].find('\n').map_or(text.len(), |p| i + p);
            crate::render::snippet(&text[from..to])
        };
        let before = code[..i].trim_end();
        if before.ends_with('.') {
            // `x.d`: some object's datastore.
            out.writes.push((Name::Any, line()));
            continue;
        }
        let after = code[i + 1..].trim_start();
        if let Some(rest) = after.strip_prefix('.') {
            let rest = rest.trim_start();
            let method: String = rest.chars().take_while(|c| word(*c as u8)).collect();
            let open = code.len() - rest.len() + method.len();
            if READS.contains(&method.as_str()) {
                continue;
            }
            let args = (b.get(open) == Some(&b'('))
                .then(|| arguments(&code, open))
                .flatten();
            let Some(args) = args else {
                out.writes.push((Name::Any, line()));
                continue;
            };
            let arg = |n: usize| args.get(n).map(|(s, e)| (text[*s..*e].trim(), *s));
            if VALUE_WRITES.contains(&method.as_str()) {
                out.writes
                    .push((name_of(text, &code, &out.params, arg(0)), line()));
                if method == "renameVar" {
                    out.writes
                        .push((name_of(text, &code, &out.params, arg(1)), line()));
                }
            } else if FLAG_WRITES.contains(&method.as_str()) {
                // `d.setVarFlag(v, "_defaultval", x)` would be a value.
                let flag = arg(1).map(|(a, _)| a.trim_start_matches(['"', '\'']));
                if flag.is_some_and(|f| f.starts_with([':', '_'])) && !method.ends_with('s') {
                    out.writes.push((Name::Any, line()));
                }
            } else {
                out.writes.push((Name::Any, line()));
            }
            continue;
        }
        // `name in d` reads (`for x in d` too, but is left to the general case).
        let statement = &before[before.rfind('\n').map_or(0, |p| p + 1)..];
        if before.ends_with(" in") && !statement.contains("for ") {
            continue;
        }
        // An argument of a call, and nothing else.
        let Some(open) = enclosing(b, i).filter(|o| b[*o] == b'(') else {
            out.writes.push((Name::Any, line()));
            continue;
        };
        let head = code[..open].trim_end();
        let callee: String = {
            let n = head
                .bytes()
                .rev()
                .take_while(|c| word(*c) || *c == b'.')
                .count();
            head[head.len() - n..].to_string()
        };
        let lead = head[..head.len() - callee.len()].trim_end();
        if lead.ends_with("def") {
            continue;
        }
        let args = arguments(&code, open).unwrap_or_default();
        let at = args.iter().position(|(s, e)| *s <= i && i < *e);
        let exact = at.is_some_and(|n| code[args[n].0..args[n].1].trim() == "d");
        let Some(at) = at.filter(|_| exact) else {
            out.writes.push((Name::Any, line()));
            continue;
        };
        if callee.is_empty() || callee.starts_with('.') {
            out.writes.push((Name::Any, line()));
            continue;
        }
        if BITBAKE.contains(&callee.as_str()) {
            continue;
        }
        // A function defined in this text: its body is read with the rest of it, as long as
        // it calls the datastore `d` too.
        if let Some(params) = nested_params(&code, &callee) {
            if params.get(at).is_none_or(|p| p != "d") {
                out.writes.push((Name::Any, line()));
            }
            continue;
        }
        let loose = args.iter().any(|(s, e)| {
            let a = code[*s..*e].trim();
            a.starts_with('*') || static_re(r"^\w+\s*=[^=]").is_none_or(|r| r.is_match(a))
        });
        let args = args
            .iter()
            .map(|(s, e)| text[*s..*e].trim().to_string())
            .collect();
        out.calls.push(Call {
            callee,
            args,
            loose,
            at,
        });
    }
    out.text = text.to_string();
    out.code = code;
    out
}

/// The name an argument gives: `arg` as written, and where it starts.
fn name_of(text: &str, code: &str, params: &[String], arg: Option<(&str, usize)>) -> Name {
    let Some((arg, _)) = arg else {
        return Name::Any;
    };
    if let Some(n) = literal(arg) {
        return Name::Known(vec![n]);
    }
    if let Some(p) = leading(arg) {
        return Name::Prefix(p);
    }
    if static_re(r"^[A-Za-z_]\w*$").is_none_or(|r| !r.is_match(arg)) {
        return Name::Any;
    }
    let v = regex::escape(arg);
    let bound = |p: &str| Regex::new(p).map(|r| r.find_iter(code).count());
    let (Ok(loops), Ok(augmented), Ok(assigned)) = (
        bound(&format!(
            r"\bfor\s+[^:\n]*?\b{v}\b[^:\n]*?\bin\b|\bas\s+{v}\b|\blambda\b[^:\n]*\b{v}\b|\b{v}\s*:="
        )),
        bound(&format!(r"\b{v}\s*(?:\+|-|\*|/|%|\||&)=")),
        bound(&format!(
            r"(?m)^\s*{v}\s*=[^=]|^\s*[\w, ()]*\b{v}\b[\w, ()]*,?[\w, ()]*=[^=]"
        )),
    ) else {
        return Name::Any;
    };
    let holders = def_params(code)
        .into_iter()
        .filter(|(_, p, _)| p.iter().any(|p| p == arg))
        .collect::<Vec<_>>();
    if loops > 0 || augmented > 0 {
        return Name::Any;
    }
    // `varname = d.expand(varname)`: the same name.
    let same = bound(&format!(r"(?m)^\s*{v}\s*=\s*d\.expand\(\s*{v}\s*\)\s*$")).unwrap_or(0);
    match (assigned.saturating_sub(same), holders.as_slice()) {
        // `task = "do_image_%s" % t`
        (1.., []) => assigned_names(text, code, arg),
        (0, [(f, p, top)]) => {
            let i = p.iter().position(|p| p == arg).unwrap_or(0);
            if *top {
                return params
                    .iter()
                    .position(|p| p == arg)
                    .map_or(Name::Any, Name::Param);
            }
            // A parameter of a function of this text: what its calls give.
            call_literals(text, code, f, i).map_or(Name::Any, Name::Known)
        }
        _ => Name::Any,
    }
}

/// The names or the prefix every assignment of the local `name` gives.
fn assigned_names(text: &str, code: &str, name: &str) -> Name {
    let Ok(re) = Regex::new(&format!(r"(?m)^\s*{}\s*=[^=]", regex::escape(name))) else {
        return Name::Any;
    };
    let any_form = Regex::new(&format!(
        r"(?m)^[^=\n(]*\b{}\b[^=\n(]*=[^=]",
        regex::escape(name)
    ));
    let mut known = Vec::new();
    let mut count = 0;
    for m in re.find_iter(code) {
        count += 1;
        let from = m.end() - 1;
        let to = code[from..].find('\n').map_or(code.len(), |p| from + p);
        let rhs = text[from..to].trim();
        match (literal(rhs), leading(rhs)) {
            (Some(n), _) => known.push(n),
            (None, Some(p)) => {
                // One prefix is enough when it is the only assignment.
                return if re.find_iter(code).count() == 1 {
                    Name::Prefix(p)
                } else {
                    Name::Any
                };
            }
            _ => return Name::Any,
        }
    }
    // `a, name = ...` is an assignment too.
    if any_form.is_ok_and(|r| r.find_iter(code).count() == count) && !known.is_empty() {
        Name::Known(known)
    } else {
        Name::Any
    }
}

/// The literals every call of the local function `f` gives as argument `i`; `None` when one
/// does not, or when `f` is used other than by calling it.
fn call_literals(text: &str, code: &str, f: &str, i: usize) -> Option<Vec<String>> {
    let uses = Regex::new(&format!(r"\b{}\b", regex::escape(f))).ok()?;
    let mut out = Vec::new();
    for m in uses.find_iter(code) {
        let line = code[..m.start()].rfind('\n').map_or(0, |p| p + 1);
        // Its definition, or a method of the same name (`d.appendVar`).
        if code[line..m.start()].trim() == "def" || code[..m.start()].ends_with('.') {
            continue;
        }
        let open = m.end() + code[m.end()..].len() - code[m.end()..].trim_start().len();
        if code.as_bytes().get(open) != Some(&b'(') {
            return None;
        }
        let args = arguments(code, open)?;
        if args
            .iter()
            .any(|(s, _)| code[*s..].trim_start().starts_with('*'))
        {
            return None;
        }
        let (s, e) = args.get(i)?;
        out.push(literal(text[*s..*e].trim())?);
    }
    Some(out)
}

/// The text of a plain string literal, also inside `d.expand(...)`.
fn literal(s: &str) -> Option<String> {
    let s = s
        .strip_prefix("d.expand(")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or(s)
        .trim();
    let q = s.chars().next().filter(|q| *q == '\'' || *q == '"')?;
    let inner = s.strip_prefix(q)?.strip_suffix(q)?;
    (!inner.contains([q, '\\', '\n'])).then(|| inner.to_string())
}

/// The literal text a computed name starts with: `"do_image_%s" % t`, `'FILES:' + pkg`,
/// `f"FILES:{pkg}"`, `"RDEPENDS:{}".format(p)`.
fn leading(s: &str) -> Option<String> {
    let s = s.strip_prefix("d.expand(").unwrap_or(s).trim();
    let s = s.strip_prefix('f').unwrap_or(s);
    let q = s.chars().next().filter(|q| *q == '\'' || *q == '"')?;
    let p: String = s[1..]
        .chars()
        .take_while(|c| *c != q && !"%{\\".contains(*c))
        .collect();
    // `"A" if x else "B"` starts with either.
    let rest = s.get(1 + p.len()..).unwrap_or("");
    (!p.is_empty() && !rest.contains(" if ") && !rest.contains(" or ")).then_some(p)
}

/// Every `def` of the text: its name, parameters, and whether it is the text's own (the
/// first line).
fn def_params(code: &str) -> Vec<(String, Vec<String>, bool)> {
    let Some(re) = static_re(r"(?m)^([ \t]*)def\s+(\w+)\s*(\()") else {
        return Vec::new();
    };
    re.captures_iter(code)
        .filter_map(|c| {
            let open = c.get(3)?.start();
            let own = c.get(0)?.start() == 0 && c[1].is_empty();
            Some((c[2].to_string(), param_names(code, open), own))
        })
        .collect()
}

fn param_names(code: &str, open: usize) -> Vec<String> {
    arguments(code, open)
        .unwrap_or_default()
        .iter()
        .map(|(s, e)| {
            code[*s..*e]
                .trim()
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '*')
                .collect()
        })
        .collect()
}

fn own_params(code: &str) -> Vec<String> {
    def_params(code)
        .into_iter()
        .find(|(_, _, own)| *own)
        .map(|(_, p, _)| p)
        .unwrap_or_default()
}

fn nested_params(code: &str, name: &str) -> Option<Vec<String>> {
    let mut found = def_params(code)
        .into_iter()
        .filter(|(n, _, own)| n == name && !own);
    let (_, p, _) = found.next()?;
    found.next().is_none().then_some(p)
}

/// `from <module> import <a>, <b> as <c>` of a text.
fn imports(text: &str) -> BTreeMap<String, (String, String)> {
    let mut out = BTreeMap::new();
    let Some(re) = static_re(r"(?m)^\s*from\s+([\w.]+)\s+import\s+([\w ,]+)$") else {
        return out;
    };
    for c in re.captures_iter(text) {
        for item in c[2].split(',') {
            let w: Vec<&str> = item.split_whitespace().collect();
            match w.as_slice() {
                [n] => out.insert(n.to_string(), (c[1].to_string(), n.to_string())),
                [n, "as", a] => out.insert(a.to_string(), (c[1].to_string(), n.to_string())),
                _ => None,
            };
        }
    }
    out
}

/// The text of the module's `def <name>(...)` at the left margin (the last one, which is the
/// one python keeps).
fn top_level<'t>(text: &'t str, name: &str) -> Option<&'t str> {
    let head = format!("def {name}");
    let mut at = 0;
    let mut start = None;
    for line in text.split_inclusive('\n') {
        if line
            .strip_prefix(&head)
            .is_some_and(|r| r.trim_start().starts_with('('))
        {
            start = Some(at);
        }
        at += line.len();
    }
    let start = start?;
    let mut end = start;
    for (i, line) in text[start..].split_inclusive('\n').enumerate() {
        if i > 0 && line.starts_with(|c: char| !c.is_whitespace() && c != '#' && c != ')') {
            break;
        }
        end += line.len();
    }
    Some(&text[start..end])
}

/// The innermost bracket open at `at`.
fn enclosing(code: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    for i in (0..at).rev() {
        match code[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' if depth == 0 => return Some(i),
            b'(' | b'[' | b'{' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The spans of the arguments of the call whose `(` is at `open`.
fn arguments(code: &str, open: usize) -> Option<Vec<(usize, usize)>> {
    let b = code.as_bytes();
    let mut depth = 0usize;
    let mut from = open + 1;
    let mut out = Vec::new();
    for (i, c) in b.iter().enumerate().skip(open) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    if !code[from..i].trim().is_empty() {
                        out.push((from, i));
                    }
                    return Some(out);
                }
            }
            b',' if depth == 1 => {
                out.push((from, i));
                from = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// The text with what is inside strings and comments blanked, byte for byte; `None` when a
/// string does not end or an f-string uses `d` other than to read it.
fn mask(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'#' => {
                let end = text[i..].find('\n').map_or(b.len(), |p| i + p);
                blank(&mut out, i, end);
                i = end;
            }
            q @ (b'\'' | b'"') => {
                let long = b[i..].starts_with(&[q, q, q]);
                let n = if long { 3 } else { 1 };
                let mut j = i + n;
                loop {
                    if j >= b.len() || (!long && b[j] == b'\n') {
                        return None;
                    }
                    if b[j] == b'\\' {
                        j += 2;
                        continue;
                    }
                    if b[j..].starts_with(&[q, q, q][..n]) {
                        break;
                    }
                    j += 1;
                }
                let prefix: String = text[..i]
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_alphabetic())
                    .collect();
                if prefix.len() <= 2
                    && prefix.contains(['f', 'F'])
                    && static_re(r"\bd\b")?.find_iter(&text[i..j]).count()
                        != static_re(r"\bd\.(?:getVar|getVarFlag|expand)\(")?
                            .find_iter(&text[i..j])
                            .count()
                {
                    return None;
                }
                blank(&mut out, i + n, j);
                i = j + n;
            }
            c => {
                if !c.is_ascii() {
                    out[i] = b' ';
                }
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// A compiled pattern, kept by its text.
fn static_re(p: &'static str) -> Option<Regex> {
    static CACHE: LazyLock<Mutex<HashMap<&'static str, Option<Regex>>>> =
        LazyLock::new(Default::default);
    let mut c = CACHE.lock().ok()?;
    c.entry(p).or_insert_with(|| Regex::new(p).ok()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Texts {
        defs: Vec<(&'static str, &'static str)>,
        modules: Vec<(&'static str, &'static str)>,
        words: Option<Vec<&'static str>>,
    }

    impl Source for Texts {
        fn metadata_def(&self, name: &str) -> Option<String> {
            let d = self.defs.iter().find(|(n, _)| *n == name)?;
            Some(d.1.to_string())
        }
        fn modules(&self, module: &str) -> Vec<Arc<str>> {
            self.modules
                .iter()
                .filter(|(n, _)| *n == module)
                .map(|(_, t)| Arc::from(*t))
                .collect()
        }
        fn words(&self, _: &str) -> Option<Vec<String>> {
            Some(self.words.as_ref()?.iter().map(|s| s.to_string()).collect())
        }
    }

    /// The names (but `named`) and prefixes found (`*`: any name) for a body.
    fn found(src: &Texts, body: &str, named: &[&str]) -> Vec<String> {
        let text = format!("python () {{\n{body}\n}}");
        let (names, unseen) = Analysis::new(src).function(&text);
        if unseen.iter().any(|u| u.prefix.is_none()) {
            return vec!["*".into()];
        }
        names
            .into_iter()
            .filter(|n| !named.contains(&n.as_str()))
            .chain(unseen.into_iter().filter_map(|u| u.prefix))
            .collect()
    }

    fn alone(body: &str) -> Vec<String> {
        found(&Texts::default(), body, &[])
    }

    #[test]
    fn reads_and_flag_writes_set_no_value() {
        for body in [
            "    if bb.utils.contains('A', 'b', True, False, d):\n        d.setVarFlag('do_x', 'fakeroot', '1')",
            "    for t in (d.getVar('TASKS') or '').split():\n        d.appendVarFlag(t, 'postfuncs', ' f')\n        d.setVarFlag(t + '_setscene', 'network', '1')",
            "    bb.build.deltask(i, d)\n    bb.build.addtask('do_a', 'do_b', None, d)",
            "    if 'do_diffconfig' in d:\n        pass",
            "    if 'LICENSE:%s' % p not in d:\n        pass",
            "    # f(d) in a comment\n    bb.warn(\"g(d) in a string, d.setVar(x)\")",
            "    c = bb.data.createCopy(d)\n    c.setVar(name, 'x')",
        ] {
            assert!(alone(body).is_empty(), "{body}: {:?}", alone(body));
        }
    }

    #[test]
    fn a_name_that_is_not_in_the_text_may_be_any() {
        for body in [
            "    for v in names:\n        d.setVar(v, 'x')",
            "    d.setVar(d.getVar('WHICH'), 'x')",
            "    d.setVar(a + 'B', 'x')",
            "    vendor_magic(d)",
            "    vendor.lib.magic('x', d)",
            "    e = d\n    e.setVar(n, 'x')",
            "    o.d = d",
            "    o.d.setVar('X', '1')",
            "    f = [d]",
            "    C(d).run()",
            "    x().run(d)",
            "    exec(code)",
            "    g(d if a else b)",
            "    f(d=d)",
            "    s = d.setVar",
            "    d.setVarFlag(v, '_defaultval', 'x')",
            "    d.unknownMethod('X')",
            "    x = f\"{magic(d)}\"",
            "    d.renameVar('A', new)",
            "    n = 'A'\n    n += b\n    d.setVar(n, 'x')",
            "    n, m = pair\n    d.setVar(n, 'x')",
            "    n = 'A'\n    x, n = pair\n    d.setVar(n, 'x')",
            "    d.setVar('A' if x else 'B', 'x')",
        ] {
            assert_eq!(alone(body), ["*"], "{body}");
        }
    }

    #[test]
    fn a_computed_name_with_a_known_start() {
        assert_eq!(alone("    d.setVar('FILES:' + p, 'x')"), ["FILES:"]);
        assert_eq!(alone("    d.setVar('do_image_%s' % t, 'x')"), ["do_image_"]);
        assert_eq!(
            alone("    d.appendVar(f'RDEPENDS:{p}', 'x')"),
            ["RDEPENDS:"]
        );
        assert_eq!(
            alone("    task = 'do_image_%s' % t\n    d.setVar(task, 'x')"),
            ["do_image_"]
        );
    }

    #[test]
    fn local_functions_are_read_at_their_calls() {
        let base = "    def appendVar(varname, appends):\n        varname = d.expand(varname)\n        d.appendVar(varname, appends)\n    appendVar('DEPENDS', x)";
        assert_eq!(alone(base), ["DEPENDS"]);
        // The parameter gets another value, so the calls do not say it all.
        assert_eq!(
            alone(&base.replace("d.expand(varname)", "varname.upper()")),
            ["*"]
        );
        let plain = "    def add(name, x):\n        d.appendVar(name, x)\n    add('DEPENDS', x)\n    add(\"RDEPENDS\", y)";
        assert!(found(&Texts::default(), plain, &["DEPENDS", "RDEPENDS"]).is_empty());
        assert_eq!(found(&Texts::default(), plain, &["DEPENDS"]), ["RDEPENDS"]);
        assert_eq!(alone(&format!("{plain}\n    add(z, y)")), ["*"]);
        assert_eq!(alone(&format!("{plain}\n    h = add")), ["*"]);
    }

    #[test]
    fn calls_are_followed_into_the_metadata_and_the_layers_modules() {
        let src = Texts {
            defs: vec![
                (
                    "triplets",
                    "def triplets(d):\n    def one(d, name, v):\n        d.setVar(name, v)\n    one(d, 'PKGTRIPLETS', 'x')\n",
                ),
                (
                    "by_name",
                    "def by_name(d, name):\n    d.setVar(name, 'x')\n",
                ),
                (
                    "deeper",
                    "def deeper(d):\n    by_name(d, 'DEEP')\n    vendor(d)\n",
                ),
                ("other", "def other(data):\n    data.setVar(x, 'y')\n"),
                ("again", "def again(d):\n    again(d)\n"),
            ],
            modules: vec![
                (
                    "oe.qa",
                    "def write(d):\n    pass\n\ndef handle_error(c, m, d):\n    write(d)\n    d.setVar('QA_ERRORS_FOUND', 'True')\n",
                ),
                (
                    "oe.cve",
                    "def extend(d):\n    oe.qa.handle_error('a', 'b', d)\n",
                ),
            ],
            words: None,
        };
        let f = |b: &str| found(&src, b, &[]);
        assert_eq!(f("    triplets(d)"), ["PKGTRIPLETS"]);
        assert_eq!(f("    by_name(d, 'X')"), ["X"]);
        assert_eq!(f("    by_name(d, x)"), ["*"]);
        assert_eq!(f("    by_name(d, name='X')"), ["*"]);
        assert_eq!(f("    deeper(d)"), ["*"]);
        assert_eq!(f("    other(d)"), ["*"]);
        assert_eq!(f("    again(d)"), ["*"]);
        assert_eq!(
            f("    oe.qa.handle_error('x', 'y', d)"),
            ["QA_ERRORS_FOUND"]
        );
        assert_eq!(
            f("    from oe.cve import extend\n    extend(d)"),
            ["QA_ERRORS_FOUND"]
        );
        assert_eq!(f("    oe.qa.missing(d)"), ["*"]);
        // A module does not see the metadata's functions.
        assert!(
            found(
                &src,
                "    oe.qa.handle_error('x', 'y', d)",
                &["QA_ERRORS_FOUND"]
            )
            .is_empty()
        );
    }

    /// The hook of `siteinfo.bbclass`: the functions its variable names are followed, and an
    /// `eval` that is not that text is not.
    #[test]
    fn the_functions_siteinfo_runs() {
        let body = format!(
            "    {}\n    {}\n",
            SITEINFO.0[..2].join("\n    "),
            SITEINFO.0[2..]
                .join("\n        ")
                .replacen("call", "    call", 1)
        );
        let src = |words: Option<Vec<&'static str>>| Texts {
            defs: vec![
                (
                    "bsp_quiet",
                    "def bsp_quiet(archinfo, osinfo, targetinfo, d):\n    return archinfo\n",
                ),
                (
                    "bsp_loud",
                    "def bsp_loud(archinfo, osinfo, targetinfo, d):\n    d.setVar(archinfo, 'x')\n",
                ),
            ],
            words,
            ..Texts::default()
        };
        assert!(found(&src(Some(vec![])), &body, &[]).is_empty());
        assert!(found(&src(Some(vec!["bsp_quiet"])), &body, &[]).is_empty());
        assert_eq!(
            found(&src(Some(vec!["bsp_quiet", "bsp_loud"])), &body, &[]),
            ["*"]
        );
        assert_eq!(found(&src(Some(vec!["not_there"])), &body, &[]), ["*"]);
        assert_eq!(found(&src(None), &body, &[]), ["*"]);
        let changed = body.replace("(call, locs)", "(call, other)");
        assert_eq!(found(&src(Some(vec![])), &changed, &[]), ["*"]);
    }
}
