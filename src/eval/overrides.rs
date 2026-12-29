//! Override finalisation: `OVERRIDES`, winning variant, `:append` / `:prepend` / `:remove`.
//!
//! A port of `DataSmart.getVarFlag(var, "_content")` and `need_overrides` from BitBake's
//! `lib/bb/data_smart.py` (`master`, 2026-11). For a variable `VAR`:
//!
//! 1. Among the registered variants of `VAR` (`VAR:o`, `VAR:o1:o2`, ...), keep those whose
//!    override is active (every `:`-separated element in `OVERRIDES`), and pick one with
//!    BitBake's selection loop ([`select_variant`]): in effect the variant whose override is
//!    furthest right in `OVERRIDES` wins, and a chained variant beats its shorter prefix. The
//!    winner's value is computed the same way, recursively (its own variants and appends), and
//!    the `:remove`s that matched inside it are carried to the end.
//! 2. No winner (or the winner has no value at all): the plain value, else the `??=` default.
//! 3. Every active `:append` in order, then every active `:prepend` in order (each one goes in
//!    front of the previous result), on the **unexpanded** text.
//! 4. Expand.
//! 5. If the result is not empty: every active `:remove` (and the carried ones) is expanded
//!    and split on whitespace; every whitespace-separated word of the value equal to one of
//!    those words is dropped. Whitespace around a removed word is kept.
//!
//! `OVERRIDES` itself is computed like BitBake's `need_overrides`: expanded once with no
//! overrides active, then again with that result; if the two differ BitBake fails ("could not
//! be expanded into a stable state"); here the second result is used and every
//! override-dependent value says so in `unresolved` (`"OVERRIDES"`).
//!
//! Accuracy: when `OVERRIDES` contains unevaluated python or undefined variables, its real
//! entries are unknown. A value whose override decisions could change because of that (an
//! override was consulted and found inactive, or more than one variant was active) carries
//! `unevaluated_python` and the unresolved names of `OVERRIDES`. When `OVERRIDES` is unstable,
//! every value that consulted an override carries `"OVERRIDES"` in `unresolved`.

use std::collections::HashSet;
use std::sync::Arc;

use super::classfn::ClassFn;
use super::datastore::{Keyword, Piece, base_of, split_keyword};
use super::expand::{Expander, PyEvent, Source, has_python};
use super::{DataStore, OpStatus, Value, VarOp};
use crate::parse::words;
use crate::types::AssignOp;

/// Nesting limit for variant-of-variant recursion (each level is a strictly longer name in
/// normal data; the limit guards against odd renames).
const MAX_VARIANT_DEPTH: usize = 32;

/// The active override list and what is uncertain about it.
#[derive(Debug, Clone, Default)]
pub(crate) struct OverrideState {
    /// Known entries of `OVERRIDES`, lowest priority first, empty entries and unevaluated
    /// entries dropped.
    pub(crate) list: Vec<String>,
    /// Entries that hold an unevaluated `${...}` (`parse::words`), as written.
    pub(crate) unevaluated: Vec<String>,
    pub(crate) set: HashSet<String>,
    /// `OVERRIDES` had an empty entry (`a::b`); BitBake keeps it, so an empty override
    /// element counts as active.
    pub(crate) has_empty: bool,
    /// `OVERRIDES` contains `${@...}`.
    pub(crate) python: bool,
    /// Undefined variables referenced by `OVERRIDES`.
    pub(crate) unresolved: Vec<String>,
    /// The two-pass computation did not reach a fixed point (fatal in BitBake).
    pub(crate) unstable: bool,
}

impl OverrideState {
    fn from_value(v: Option<Value>) -> OverrideState {
        let mut s = OverrideState::default();
        if let Some(v) = v {
            for e in words::colon_parts(&v.text) {
                if e.is_empty() {
                    s.has_empty = true;
                } else if words::is_unevaluated(e) {
                    // `${@...}dogbonedark`: what it stands for is not known; never an
                    // override name (the value is flagged through `python` / `unresolved`).
                    s.unevaluated.push(e.to_string());
                } else {
                    s.list.push(e.to_string());
                    s.set.insert(e.to_string());
                }
            }
            s.python = v.unevaluated_python;
            s.unresolved = v.unresolved;
        }
        s
    }

    pub(crate) fn has(&self, element: &str) -> bool {
        if element.is_empty() {
            self.has_empty
        } else {
            self.set.contains(element)
        }
    }

    /// A variant `VAR:<o>` is active: `o in overridesset`, or every element of a chained `o`
    /// is.
    fn variant_active(&self, o: &str) -> bool {
        self.set.contains(o) || (o.contains(':') && o.split(':').all(|p| self.has(p)))
    }

    /// An `:append:<cond>` / `:prepend:<cond>` / `:remove:<cond>` applies: no condition, or
    /// every element of it is in `OVERRIDES`.
    fn cond_active(&self, cond: Option<&str>) -> bool {
        cond.is_none_or(|c| c.split(':').all(|p| self.has(p)))
    }

    /// Some entries are unknown (python or undefined variables).
    pub(crate) fn uncertain(&self) -> bool {
        self.python || !self.unresolved.is_empty() || !self.unevaluated.is_empty()
    }
}

/// What one finalisation did, for statuses and accuracy flags.
#[derive(Debug, Default)]
struct Trace {
    /// Sequence numbers of the operations that contributed.
    applied: HashSet<u64>,
    /// Words dropped by `:remove` from the final value.
    removed: HashSet<String>,
    /// An override condition was evaluated.
    consulted: bool,
    /// An override condition was found inactive.
    inactive_seen: bool,
    /// More than one variant was active at some level.
    multi_active: bool,
}

/// A `:remove` text with the operations it came from (BitBake keeps a set of texts).
#[derive(Debug, Clone)]
struct Rm {
    text: String,
    src: Vec<u64>,
}

struct Composed {
    /// Unexpanded value before removes (BitBake's `value` for `expand=False`).
    raw: Option<String>,
    /// Expanded value with removes applied.
    parsed: Option<Value>,
    /// Removes that dropped at least one word (BitBake `parser.removes`).
    matched_removes: Vec<Rm>,
}

/// A datastore viewed under one override state; the expansion source.
struct Eval<'a> {
    ds: &'a DataStore,
    ovr: &'a OverrideState,
}

impl Source for Eval<'_> {
    fn lookup(&self, name: &str, exp: &mut Expander) -> Option<Value> {
        // The expander has already marked `name` as in progress.
        self.finalise(name, exp, &mut Trace::default())
    }

    fn unset_doubt(&self, name: &str, exp: &mut Expander) -> Option<String> {
        let base = base_of(name);
        let notes = &self.ds.notes;
        if notes.python_vars.contains(base) || notes.python_vars.contains(name) {
            return Some("anonymous python may set it".into());
        }
        if notes.uncertain_vars.contains(base) {
            return Some(
                "a file reached through a reference that is not certain may set it".into(),
            );
        }
        if notes.unresolved_vars.contains_key(base) {
            return Some("a statement sous-chef could not apply may set it".into());
        }
        if ENV_PASSTHROUGH.contains(&name) {
            return Some("BitBake takes it from the environment when it is set there".into());
        }
        if name == "BBINCLUDED" {
            return Some("BitBake sets it to every file it read or looked for".into());
        }
        if notes.incomplete_keys.iter().any(|k| key_could_be(k, name)) {
            return Some("a variable whose name could not be expanded may be it".into());
        }
        // An override variant or a conditional append that is inactive only because
        // OVERRIDES is not known.
        let mut trace = Trace::default();
        let entered = exp.enter(name);
        let _ = self.compose(name, true, exp, &mut trace, 0);
        exp.leave(entered);
        let unknown_entries = (trace.inactive_seen || trace.multi_active) && self.ovr.uncertain();
        if trace.consulted && (self.ovr.unstable || unknown_entries) {
            return Some(
                "an override decision on it depends on OVERRIDES, which is not known statically"
                    .into(),
            );
        }
        None
    }

    fn lookup_flag(&self, name: &str, flag: &str, exp: &mut Expander) -> Option<Option<Value>> {
        let doubt = (self.ds.notes.python_vars.contains(base_of(name))
            || self.ds.notes.python_vars.contains(name))
            || self.ds.notes.uncertain_vars.contains(base_of(name))
            || self.ds.notes.unresolved_vars.contains_key(base_of(name));
        let Some(raw) = self.ds.raw_flag(name, flag) else {
            return Some(doubt.then(|| Value {
                text: String::new(),
                unevaluated_python: true,
                unresolved: Vec::new(),
            }));
        };
        let mut v = exp.expand_as(&format!("{name}[{flag}]"), &raw, self);
        v.unevaluated_python |= doubt;
        Some(Some(v))
    }

    fn class_fn(&self, f: ClassFn) -> Result<(), String> {
        self.ds.class_fn_defined(f)
    }

    fn class_def(&self, name: &str) -> Result<super::pydef::PyDef, super::pyexpr::Stop> {
        self.ds.class_function(name)
    }

    fn included(&self, needle: &str) -> Option<bool> {
        self.ds.included_certain(needle)
    }

    fn inherits_class(&self, klass: &str) -> Option<bool> {
        self.ds.inherits_class_certain(klass)
    }

    fn host(&self, read: super::pyexpr::HostRead) -> Option<String> {
        let b = &self.ds.notes.build_host;
        match read {
            super::pyexpr::HostRead::Arch => b.arch.clone(),
            super::pyexpr::HostRead::OsLower => b.os.clone(),
        }
    }
}

/// The variables BitBake takes from the environment by default (BitBake 2.18
/// `lib/bb/utils.py` `preserved_envvars`, `preserved_envvars_exported`; the same in 2.0 and
/// 2.8). `BB_ENV_PASSTHROUGH_ADDITIONS` from the shell can add any name; that is not known
/// statically.
const ENV_PASSTHROUGH: &[&str] = &[
    "BBPATH",
    "BB_PRESERVE_ENV",
    "BB_ENV_PASSTHROUGH",
    "BB_ENV_PASSTHROUGH_ADDITIONS",
    "BB_TASKHASH",
    "HOME",
    "LOGNAME",
    "PATH",
    "PWD",
    "SHELL",
    "USER",
    "LC_ALL",
    "BBSERVER",
];

/// `key` (a variable name holding `${...}` that could not be expanded) may expand to `name`:
/// its literal text before the first `${` and after the last `}` match.
fn key_could_be(key: &str, name: &str) -> bool {
    let (Some(start), Some(end)) = (key.find("${"), key.rfind('}')) else {
        return key == name;
    };
    let (pre, post) = (&key[..start], &key[end + 1..]);
    name.len() >= pre.len() + post.len() && name.starts_with(pre) && name.ends_with(post)
}

/// `key`, a name `expandKeys` could not expand, may be renamed onto `name` or onto an
/// override, `:append`, `:prepend` or `:remove` of it (`VAR:${@...}` may become
/// `VAR:append`): its literal text could be `name`, or its base is `name`'s base and an
/// override part holds `${`.
fn key_may_rename_onto(key: &str, name: &str) -> bool {
    if key_could_be(key, name) {
        return true;
    }
    let kb = base_of(key);
    !kb.contains("${") && kb == base_of(name) && key[kb.len()..].contains("${")
}

impl Eval<'_> {
    /// `name` is set here, but BitBake starts with the environment's value when it has one
    /// (`data.inheritFromOS`, before any file), and nothing replaces that: `?=` and `??=` do
    /// not apply to it, and appends add to it (`SHELL ?= "bash"`, `terminal.bbclass`).
    /// `BBPATH` is reproduced (`replay::config_pass`).
    fn env_may_set(&self, name: &str) -> bool {
        name != "BBPATH"
            && ENV_PASSTHROUGH.contains(&name)
            && !self.ds.ops_for(name, None).iter().any(|(_, op)| {
                op.var.overrides.is_empty() && matches!(op.op, AssignOp::Set | AssignOp::Immediate)
            })
    }

    /// The finalised value of `name`; `name` must already be entered on `exp`.
    fn finalise(&self, name: &str, exp: &mut Expander, trace: &mut Trace) -> Option<Value> {
        let c = self.compose(name, true, exp, trace, 0);
        let mut v = c.parsed?;
        // Anonymous python may change this variable (recorded by the replay, T3.4).
        if self.ds.notes.python_vars.contains(base_of(name))
            || self.ds.notes.python_vars.contains(name)
        {
            v.unevaluated_python = true;
        }
        // A file reached through a reference whose value is not certain changes it
        // (`inherit_defer toolchain/${TOOLCHAIN}` while `OVERRIDES` holds python).
        if self.ds.notes.uncertain_vars.contains(base_of(name)) {
            v.unevaluated_python = true;
        }
        // A statement the replay could not apply may set it (`addfragments`).
        if let Some(us) = self.ds.notes.unresolved_vars.get(base_of(name)) {
            for u in us {
                push_unique(&mut v.unresolved, u);
            }
        }
        if self.env_may_set(name) {
            push_unique(&mut v.unresolved, name);
        }
        // A reference the replay could not follow (exactly) may read files that change it.
        if self
            .ds
            .notes
            .ref_effects
            .iter()
            .any(|e| self.effect_reaches(e, name))
        {
            v.unevaluated_python = true;
        }
        // A name `expandKeys` could not expand may be this one, or an override or
        // `:append` of it: BitBake renames it onto this variable.
        if self
            .ds
            .notes
            .renamable_keys
            .iter()
            .any(|k| key_may_rename_onto(k, name))
        {
            v.unevaluated_python = true;
        }
        let unknown_entries = (trace.inactive_seen || trace.multi_active) && self.ovr.uncertain();
        if trace.consulted && (self.ovr.unstable || unknown_entries) {
            if self.ovr.python {
                v.unevaluated_python = true;
            }
            for u in &self.ovr.unresolved {
                push_unique(&mut v.unresolved, u);
            }
            if self.ovr.unstable {
                push_unique(&mut v.unresolved, "OVERRIDES");
            }
        }
        if exp.holds_hole(&v.text) && self.ds.var_filter(name).is_some() {
            // A read filter over python whose result is not known.
            v.unevaluated_python = true;
        }
        self.ds.apply_read_filter(name, &mut v);
        Some(v)
    }

    /// Whether the files of reference effect `e` may change the value of `name`: any value
    /// when what they change is not known; else when they write its base name, under
    /// override conditions that may hold (an element of a condition that is not in a known
    /// `OVERRIDES` makes the write a variant that does not apply). A name with an override
    /// part (`FILES:${PN}-dev`) is reached by any write to its base.
    fn effect_reaches(&self, e: &super::replay::RefEffect, name: &str) -> bool {
        let Some(m) = &e.vars else {
            return true;
        };
        let Some(conds) = m.get(base_of(name)) else {
            return false;
        };
        if name.contains(':') || self.ovr.uncertain() || self.ovr.unstable {
            return true;
        }
        conds.iter().any(|c| {
            c.iter()
                .filter(|o| !matches!(o.as_str(), "append" | "prepend" | "remove"))
                .all(|o| o.contains("${") || self.ovr.has(o))
        })
    }

    /// [`DataStore::flag_causes`] for `name`, reached through `path` (the references from
    /// the asked variable down to `name`'s referrer).
    fn causes(
        &self,
        name: &str,
        path: &mut Vec<String>,
        seen: &mut HashSet<String>,
        out: &mut Vec<String>,
    ) {
        const MAX_PATH: usize = 24;
        if path.len() > MAX_PATH || !seen.insert(name.to_string()) {
            return;
        }
        let mut exp = Expander::new();
        let entered = exp.enter(name);
        let mut trace = Trace::default();
        let composed = self.compose(name, true, &mut exp, &mut trace, 0);
        let v = self.finalise(name, &mut exp, &mut Trace::default());
        exp.leave(entered);
        let Some(v) = v else { return };
        if !v.unevaluated_python && v.unresolved.is_empty() {
            return;
        }
        // `path` ends with `name`; what came before it is how the asked value reaches it.
        let via = match path.len() {
            0 | 1 => String::new(),
            2..=4 => format!(", used via {}", path[..path.len() - 1].join(" > ")),
            n => format!(
                ", used via {} > {} > ... > {}",
                path[0],
                path[1],
                path[n - 2]
            ),
        };
        let used = |s: String| format!("{s}{via}");
        let before = out.len();
        let notes = &self.ds.notes;
        let base = base_of(name);
        let push = |out: &mut Vec<String>, s: String| {
            if !out.contains(&s) {
                out.push(s);
            }
        };
        // Anonymous python, or a handler or filter that is not run.
        if notes.python_vars.contains(base) || notes.python_vars.contains(name) {
            let mut any = false;
            for a in &notes.anonymous {
                if a.entries.iter().any(|(e, _)| e == base || e == name) {
                    any = true;
                    let why = match &a.model_applied {
                        Some(super::anonmodel::Applied::Refused(why)) => {
                            format!(" (its verified text is modelled, but not here: {why})")
                        }
                        _ => String::new(),
                    };
                    push(
                        out,
                        used(format!(
                            "anonymous python at {} may write {name}{why}",
                            a.loc
                        )),
                    );
                }
            }
            if !any {
                push(
                    out,
                    used(format!(
                        "python that is not run (an event handler or class filter) may change {name}"
                    )),
                );
            }
        }
        if notes.uncertain_vars.contains(base) {
            push(
                out,
                used(format!(
                    "{name} is set in a file reached through an include or inherit whose value is not certain"
                )),
            );
        }
        if self.env_may_set(name) {
            push(
                out,
                used(format!(
                    "BitBake takes {name} from the environment it is started in when it is set there"
                )),
            );
        }
        if let Some(us) = notes.unresolved_vars.get(base) {
            push(
                out,
                used(format!(
                    "a statement sous-chef could not apply may set {name} (it needs {})",
                    us.join(", ")
                )),
            );
        }
        for e in &notes.ref_effects {
            // One that may change any value is named once, at the asked variable.
            if (e.vars.is_some() || path.len() <= 1) && self.effect_reaches(e, name) {
                push(out, used(e.cause(name)));
            }
        }
        for k in notes
            .renamable_keys
            .iter()
            .filter(|k| key_may_rename_onto(k, name))
        {
            push(
                out,
                used(format!(
                    "the variable named `{k}` could not have its name expanded; BitBake renames it, possibly onto {name}"
                )),
            );
        }
        let unknown_entries = (trace.inactive_seen || trace.multi_active) && self.ovr.uncertain();
        if trace.consulted && (self.ovr.unstable || unknown_entries) {
            let what = if self.ovr.unstable {
                "OVERRIDES, which does not reach a stable value".to_string()
            } else {
                match self.ovr.unevaluated.first() {
                    Some(e) => format!(
                        "OVERRIDES entries that are not known statically (`{}`)",
                        super::pyexpr::short(e)
                    ),
                    None => "OVERRIDES entries that are not known statically".to_string(),
                }
            };
            push(
                out,
                used(format!(
                    "which override variant or conditional :append/:prepend/:remove of {name} applies depends on {what}"
                )),
            );
        }
        // Its own text: python, undefined variables; then the references, in order.
        let mut texts: Vec<String> = composed.raw.into_iter().collect();
        if let Some(l) = self.ds.vars.get(name) {
            for p in &l.removes {
                if self.ovr.cond_active(p.cond.as_deref()) {
                    texts.push(p.text.clone());
                }
            }
        }
        for t in &texts {
            if let Some(code) = first_python(t) {
                let why = exp
                    .python_log()
                    .iter()
                    .find(|e| !e.evaluated && e.code == code)
                    .and_then(|e| e.why.clone());
                if why.is_some() || has_python(&v.text) {
                    let why = why.map(|w| format!(": {w}")).unwrap_or_default();
                    push(
                        out,
                        used(format!(
                            "{name} holds python that is not evaluated: `{}`{why}",
                            super::pyexpr::short(&code)
                        )),
                    );
                }
            }
        }
        let refs: Vec<String> = texts
            .iter()
            .flat_map(|t| super::expand::var_refs(t))
            .collect();
        for r in &refs {
            if v.unresolved.contains(r) && self.ds.value_with(r, self.ovr).is_none() {
                push(out, used(format!("{name} uses ${{{r}}}, which is not set")));
            }
        }
        for r in refs {
            path.push(r.clone());
            self.causes(&r, path, seen, out);
            path.pop();
        }
        if out.len() == before && path.is_empty() {
            push(out, format!("{name} is flagged (the cause was not traced)"));
        }
    }

    fn piece_active(&self, p: &Piece, trace: &mut Trace) -> bool {
        if p.cond.is_some() {
            trace.consulted = true;
        }
        let a = self.ovr.cond_active(p.cond.as_deref());
        if !a {
            trace.inactive_seen = true;
        }
        a
    }

    /// `getVarFlag(var, "_content", expand=top, retparser=True)`.
    fn compose(
        &self,
        var: &str,
        top: bool,
        exp: &mut Expander,
        trace: &mut Trace,
        depth: usize,
    ) -> Composed {
        let local = self.ds.vars.get(var);
        let mut value: Option<String> = None;
        let mut removes: Vec<Rm> = Vec::new();

        if let Some(od) = self.ds.overridedata.get(var) {
            if !od.is_empty() {
                trace.consulted = true;
            }
            let mut active = Vec::new();
            for (r, o) in od {
                if self.ovr.variant_active(o) {
                    active.push((o.clone(), r.clone()));
                } else {
                    trace.inactive_seen = true;
                }
            }
            if active.len() > 1 {
                trace.multi_active = true;
            }
            if let Some(m) = select_variant(active, &self.ovr.list)
                && depth < MAX_VARIANT_DEPTH
            {
                let entered = exp.enter(&m);
                let sub = self.compose(&m, false, exp, trace, depth + 1);
                exp.leave(entered);
                value = sub.raw;
                removes = sub.matched_removes;
            }
        }

        if let Some(l) = local {
            if value.is_none()
                && let Some(c) = l.content.as_ref().or(l.default.as_ref())
            {
                value = Some(c.text.clone());
                trace.applied.extend(c.src.iter().copied());
            }
            for p in &l.appends {
                if self.piece_active(p, trace) {
                    let mut v = value.take().unwrap_or_default();
                    v.push_str(&p.text);
                    value = Some(v);
                    trace.applied.extend(p.src.iter().copied());
                }
            }
            for p in &l.prepends {
                if self.piece_active(p, trace) {
                    let v = value.take().unwrap_or_default();
                    value = Some(format!("{}{v}", p.text));
                    trace.applied.extend(p.src.iter().copied());
                }
            }
        }

        let mut parsed = value.as_ref().map(|v| exp.expand(v, self));

        let truthy = if top {
            parsed.as_ref().is_some_and(|p| !p.text.is_empty())
        } else {
            value.as_ref().is_some_and(|v| !v.is_empty())
        };
        if truthy && let Some(l) = local {
            for p in &l.removes {
                if self.piece_active(p, trace) {
                    trace.applied.extend(p.src.iter().copied());
                    match removes.iter_mut().find(|r| r.text == p.text) {
                        Some(r) => r.src.extend(p.src.iter().copied()),
                        None => removes.push(Rm {
                            text: p.text.clone(),
                            src: p.src.clone(),
                        }),
                    }
                }
            }
        }

        let mut matched = Vec::new();
        if truthy
            && !removes.is_empty()
            && let Some(pv) = parsed.as_mut()
        {
            let mut words: Vec<Vec<String>> = Vec::with_capacity(removes.len());
            // In hole mode a hole in the value or in a remove text is python whose result
            // the remove may or may not take out: the result is not certain.
            if exp.holds_hole(&pv.text) {
                pv.unevaluated_python = true;
            }
            for r in &removes {
                let e = exp.expand(&r.text, self);
                if e.unevaluated_python || exp.holds_hole(&e.text) {
                    pv.unevaluated_python = true;
                }
                for u in &e.unresolved {
                    push_unique(&mut pv.unresolved, u);
                }
                words.push(
                    words::words(&e.text)
                        .into_iter()
                        .map(str::to_string)
                        .collect(),
                );
            }
            let mut hit = vec![false; removes.len()];
            let mut out = String::with_capacity(pv.text.len());
            for tok in split_keep_whitespace(&pv.text) {
                let mut skip = false;
                for (i, w) in words.iter().enumerate() {
                    if w.iter().any(|x| x == tok) {
                        hit[i] = true;
                        skip = true;
                    }
                }
                if skip {
                    if top {
                        trace.removed.insert(tok.to_string());
                    }
                } else {
                    out.push_str(tok);
                }
            }
            pv.text = out;
            matched = removes
                .into_iter()
                .zip(hit)
                .filter(|(_, h)| *h)
                .map(|(r, _)| r)
                .collect();
        }

        Composed {
            raw: value,
            parsed,
            matched_removes: matched,
        }
    }
}

/// BitBake's variant selection loop in `getVarFlag`, reproduced step by step. `active` holds
/// `(override, variant name)` pairs in registration order (a Python dict); `overrides` is the
/// `OVERRIDES` list. Returns the winning variant name.
///
/// ```text
/// mod = True
/// while mod:
///     mod = False
///     for o in self.overrides:
///         for a in active.copy():
///             if a.endswith(":" + o):
///                 t = active[a]; del active[a]
///                 active[a.replace(":" + o, "")] = t
///                 mod = True
///             elif a == o:
///                 match = active[a]; del active[a]
/// ```
pub(crate) fn select_variant(
    mut active: Vec<(String, String)>,
    overrides: &[String],
) -> Option<String> {
    let mut matched: Option<String> = None;
    let mut modified = true;
    let mut rounds = 0;
    while modified && rounds < 10_000 {
        rounds += 1;
        modified = false;
        for o in overrides {
            let suffix = format!(":{o}");
            let snapshot: Vec<String> = active.iter().map(|(k, _)| k.clone()).collect();
            for a in snapshot {
                let Some(idx) = active.iter().position(|(k, _)| *k == a) else {
                    continue;
                };
                if a.ends_with(&suffix) {
                    let (_, t) = active.remove(idx);
                    let nk = a.replace(&suffix, "");
                    match active.iter_mut().find(|(k, _)| *k == nk) {
                        Some(e) => e.1 = t,
                        None => active.push((nk, t)),
                    }
                    modified = true;
                } else if a == *o {
                    matched = Some(active.remove(idx).1);
                }
            }
        }
    }
    matched.filter(|m| !m.is_empty())
}

/// Python `re.split(r'(\s)', s)`: runs of non-whitespace and single whitespace characters,
/// an unevaluated `${...}` kept whole (`parse::words`).
fn split_keep_whitespace(s: &str) -> Vec<&str> {
    words::split_keep_whitespace(s)
}

/// The code of the first `${@...}` in `text` (to the first `}` on its line, as
/// `has_python` finds it), trimmed as the python log records it.
fn first_python(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(pos) = rest.find("${@") {
        let after = &rest[pos + 3..];
        let line = after.split('\n').next().unwrap_or("");
        // `has_python`: at least one character, then a `}`; take the balanced end when the
        // braces nest (`${@{...}}`), else the first `}`.
        let mut depth = 0usize;
        for (i, c) in line.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 0 && i > 0 => {
                    return Some(line[..i].trim_matches(super::pyexpr::py_space).to_string());
                }
                '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        rest = &rest[pos + 1..];
    }
    None
}

/// What [`DataStore::python_log`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PythonLog {
    /// Met expanding the value (and the values it references).
    pub own: Vec<PyEvent>,
    /// Met expanding `OVERRIDES`, when the value consulted an override.
    pub overrides: Vec<PyEvent>,
}

/// `a` is `b` with some elements left out (order kept).
fn is_subsequence(a: &[String], b: &[String]) -> bool {
    let mut it = b.iter();
    a.iter().all(|x| it.any(|y| y == x))
}

fn dedupe(events: &[PyEvent]) -> Vec<PyEvent> {
    let mut out: Vec<PyEvent> = Vec::new();
    for e in events {
        if !out.iter().any(|o| o.code == e.code) {
            out.push(e.clone());
        }
    }
    out
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

impl DataStore {
    /// Finalised and expanded value of `name` (`getVar(name)`): override variant, appends,
    /// prepends, expansion, removes. `None` if the variable has no value at all.
    ///
    /// `name` may contain `${...}` (`FILES:${PN}-dev`); it is expanded first. `name` may be
    /// a variant (`FILES:hello-dev`), which is finalised the same way.
    pub fn value(&self, name: &str) -> Option<Value> {
        let (name, name_flags) = if name.contains("${") {
            let e = self.expand(name);
            let flags = (e.unevaluated_python, e.unresolved);
            (e.text, Some(flags))
        } else {
            (name.to_string(), None)
        };
        let ovr = self.override_state();
        let mut v = self.value_with(&name, &ovr)?;
        if let Some((py, unresolved)) = name_flags {
            v.unevaluated_python |= py;
            for u in &unresolved {
                push_unique(&mut v.unresolved, u);
            }
        }
        Some(v)
    }

    /// The `${@...}` expressions the expansion of `name`'s finalised value met, its own and
    /// those of the values it references (each code once, first occurrence): which were
    /// evaluated statically and why the others were not; and those of `OVERRIDES` when the
    /// value consulted an override (its override decisions rest on them).
    pub fn python_log(&self, name: &str) -> PythonLog {
        let ovr = self.override_state();
        let ev = Eval {
            ds: self,
            ovr: &ovr,
        };
        let mut exp = Expander::new();
        let entered = exp.enter(name);
        let mut trace = Trace::default();
        let _ = ev.finalise(name, &mut exp, &mut trace);
        exp.leave(entered);
        let own = dedupe(exp.python_log());
        let overrides = if trace.consulted && name != "OVERRIDES" {
            let mut exp = Expander::new();
            let entered = exp.enter("OVERRIDES");
            let _ = ev.finalise("OVERRIDES", &mut exp, &mut Trace::default());
            exp.leave(entered);
            dedupe(exp.python_log())
        } else {
            Vec::new()
        };
        PythonLog { own, overrides }
    }

    /// Why the value of `name` is flagged (`unevaluated_python` or `unresolved`), one short
    /// line per cause, at the variable that carries it: anonymous python that may write it,
    /// python left in its text, an override decision that waits on unknown `OVERRIDES`
    /// entries, a file reached through an uncertain reference, a statement that could not
    /// be applied, an undefined variable. A cause found in a referenced variable says
    /// through which references (`via WORKDIR > PACKAGE_ARCH`). Empty when the value is not
    /// flagged. The causes are listed in the order met, each once.
    pub fn flag_causes(&self, name: &str) -> Vec<String> {
        let ovr = self.override_state();
        let ev = Eval {
            ds: self,
            ovr: &ovr,
        };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        ev.causes(name, &mut Vec::new(), &mut seen, &mut out);
        out
    }

    /// `name` and the variables its value is made of, by the text of their statements:
    /// `${X}`, and the words of the strings of inline python (`d.getVar('X')`). A name built
    /// from parts is there with its parts (`${SRCREV_${n}}`: `SRCREV_`).
    pub fn names_read(&self, name: &str) -> std::collections::BTreeSet<String> {
        static NAME: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r#"\$\{([\w.+/:-]+)|['"]([A-Za-z_][\w:.+/-]*)"#).ok()
        });
        let mut seen = std::collections::BTreeSet::new();
        let mut todo = vec![name.to_string(), "OVERRIDES".to_string()];
        while let Some(n) = todo.pop() {
            if !seen.insert(n.clone()) {
                continue;
            }
            for (op, _) in self.history(&n) {
                for c in NAME.iter().flat_map(|r| r.captures_iter(&op.value)) {
                    if let Some(m) = c.get(1).or_else(|| c.get(2))
                        && !seen.contains(m.as_str())
                    {
                        todo.push(m.as_str().to_string());
                    }
                }
            }
        }
        seen
    }

    /// Why a variable without a value here may have one in BitBake; `None` when it is
    /// certainly unset, as far as the replay knows.
    pub fn unset_doubt(&self, name: &str) -> Option<String> {
        let ovr = self.override_state();
        let ev = Eval {
            ds: self,
            ovr: &ovr,
        };
        ev.unset_doubt(name, &mut Expander::new()).or_else(|| {
            self.notes
                .ref_effects
                .iter()
                .any(|e| ev.effect_reaches(e, name))
                .then(|| "a file sous-chef did not read may set it".to_string())
        })
    }

    /// [`DataStore::python_log`] for a text expanded against the store.
    pub fn python_log_of_text(&self, text: &str) -> Vec<PyEvent> {
        let ovr = self.override_state();
        let mut exp = Expander::new();
        let _ = exp.expand(
            text,
            &Eval {
                ds: self,
                ovr: &ovr,
            },
        );
        dedupe(exp.python_log())
    }

    /// The known `OVERRIDES` entries, lowest priority first (empty entries dropped, and
    /// entries that hold an unevaluated `${@...}` or undefined `${VAR}` left out: they are
    /// not override names, see [`DataStore::override_entries`]).
    pub fn overrides(&self) -> Vec<String> {
        self.override_state().list.clone()
    }

    /// Every non-empty `OVERRIDES` entry in order, `${...}` groups kept whole
    /// (`parse::words::colon_parts`), with whether it is unevaluated (holds `${`).
    pub fn override_entries(&self) -> Vec<(String, bool)> {
        let ovr = self.override_state();
        let Some(v) = self.value_with("OVERRIDES", &ovr) else {
            return Vec::new();
        };
        words::colon_parts(&v.text)
            .into_iter()
            .filter(|e| !e.is_empty())
            .map(|e| (e.to_string(), words::is_unevaluated(e)))
            .collect()
    }

    /// The finalised value of `OVERRIDES` the override list was split from, with its python
    /// and unresolved flags.
    pub fn overrides_value(&self) -> Option<Value> {
        let ovr = self.override_state();
        let mut v = self.value_with("OVERRIDES", &ovr)?;
        if ovr.unstable {
            push_unique(&mut v.unresolved, "OVERRIDES");
        }
        Some(v)
    }

    /// Expands `text` against the store (each `${VAR}` becomes the finalised value of `VAR`).
    pub fn expand(&self, text: &str) -> Value {
        let ovr = self.override_state();
        Expander::new().expand(
            text,
            &Eval {
                ds: self,
                ovr: &ovr,
            },
        )
    }

    /// The python value of the expression `code` (`pyexpr`'s subset) against the store,
    /// reading certain values only (`d.getVar` of a value with python, undefined variables,
    /// an uncertain override decision or an anonymous-python write stops it, and so does an
    /// unset variable something may still set): what anonymous python's `if <code>:` would
    /// test. `None` when it cannot be told.
    pub(crate) fn python_value(&self, code: &str) -> Option<super::pyexpr::PyVal> {
        let ovr = self.override_state();
        Expander::new()
            .python_value(
                code,
                &Eval {
                    ds: self,
                    ovr: &ovr,
                },
            )
            .ok()
    }

    /// `text` expanded in hole mode ([`Expander::with_holes`]): the text with a placeholder
    /// (`expand::hole(i)`) for each `${@...}` that cannot be evaluated although only its own
    /// code stands in the way, and the code of each. `None` when anything else makes the
    /// expansion uncertain (an undefined variable, a flagged value, python built from an
    /// uncertain substitution): then even the text around the python is not known.
    pub(crate) fn expand_with_holes(&self, text: &str) -> Option<(String, Vec<String>)> {
        let ovr = self.override_state();
        let mut exp = Expander::with_holes();
        let v = exp.expand(
            text,
            &Eval {
                ds: self,
                ovr: &ovr,
            },
        );
        if v.unevaluated_python || !v.unresolved.is_empty() || v.text.contains("${") {
            return None;
        }
        let holes = exp.holes().to_vec();
        if holes
            .iter()
            .any(|c| c.contains(super::expand::HOLE) || c.contains("${"))
        {
            return None;
        }
        Some((v.text, holes))
    }

    /// Whether the name `key` (with `${...}`) may expand to another text in BitBake: its
    /// expansion holds python, or names a variable that is unset here but may be set
    /// (`Source::unset_doubt`).
    pub(crate) fn key_may_expand(&self, key: &str) -> bool {
        let ovr = self.override_state();
        let ev = Eval {
            ds: self,
            ovr: &ovr,
        };
        let mut exp = Expander::new();
        let v = exp.expand(key, &ev);
        v.unevaluated_python
            || v.unresolved
                .iter()
                .any(|u| ev.unset_doubt(u, &mut exp).is_some())
    }

    /// [`Expander::python_candidates`] against the store: the exact values `${@code}` may
    /// take when it cannot be evaluated (`pyexpr::candidates`).
    pub(crate) fn python_candidates(&self, code: &str) -> Option<Vec<String>> {
        let ovr = self.override_state();
        Expander::new().python_candidates(
            code,
            &Eval {
                ds: self,
                ovr: &ovr,
            },
        )
    }

    /// Expanded value of `name[flag]` (flags have no overrides or appends; a `??=` flag
    /// default is used when the flag is not set).
    pub fn flag(&self, name: &str, flag: &str) -> Option<Value> {
        let raw = self.raw_flag(name, flag)?;
        Some(self.expand(&raw))
    }

    pub(crate) fn override_state(&self) -> Arc<OverrideState> {
        self.ovr_cache
            .get_or_init(|| Arc::new(self.compute_overrides()))
            .clone()
    }

    fn compute_overrides(&self) -> OverrideState {
        let first =
            OverrideState::from_value(self.value_with("OVERRIDES", &OverrideState::default()));
        let second = OverrideState::from_value(self.value_with("OVERRIDES", &first));
        // BitBake's second pass is only a check: it is fatal when it differs, so when BitBake
        // gives a value at all, OVERRIDES is the first pass (computed with no override
        // active, as here, so its known entries are exact). When the first pass has unknown
        // entries, the second pass runs under unknown decisions and may know fewer entries
        // (python whose inputs are now uncertain): that is no sign of instability. Only a
        // known entry the first pass did not have is.
        let fewer_known = first.uncertain()
            && is_subsequence(&second.list, &first.list)
            && (!second.has_empty || first.has_empty);
        if (first.list == second.list && first.has_empty == second.has_empty) || fewer_known {
            first
        } else {
            OverrideState {
                unstable: true,
                ..second
            }
        }
    }

    fn value_with(&self, name: &str, ovr: &OverrideState) -> Option<Value> {
        let ev = Eval { ds: self, ovr };
        let mut exp = Expander::new();
        let entered = exp.enter(name);
        let v = ev.finalise(name, &mut exp, &mut Trace::default());
        exp.leave(entered);
        v
    }

    /// Statuses of `ops` (recorded for `name`) for the final value of `name`.
    pub(crate) fn statuses(&self, name: &str, ops: Vec<(u64, VarOp)>) -> Vec<(VarOp, OpStatus)> {
        let ovr = self.override_state();
        let ev = Eval {
            ds: self,
            ovr: &ovr,
        };
        let mut exp = Expander::new();
        let entered = exp.enter(name);
        let mut trace = Trace::default();
        let _ = ev.compose(name, true, &mut exp, &mut trace, 0);
        exp.leave(entered);
        ops.into_iter()
            .map(|(seq, op)| {
                let st = if op.var.legacy_syntax {
                    OpStatus::InactiveOverride
                } else if trace.applied.contains(&seq) {
                    if self.fully_removed(&op, &trace) {
                        OpStatus::Removed
                    } else {
                        OpStatus::Applied
                    }
                } else if self.conditions_hold(name, &op, &ovr) {
                    OpStatus::Shadowed
                } else {
                    OpStatus::InactiveOverride
                };
                (op, st)
            })
            .collect()
    }

    /// Every word `op` contributed was dropped by a `:remove`.
    fn fully_removed(&self, op: &VarOp, trace: &Trace) -> bool {
        if trace.removed.is_empty() {
            return false;
        }
        let full = self.expanded_name(op);
        if matches!(split_keyword(&full), Some((_, Keyword::Remove, _))) {
            return false;
        }
        let text = self.expand(&op.value).text;
        let mut words = words::words(&text).into_iter().peekable();
        words.peek().is_some() && words.all(|w| trace.removed.contains(w))
    }

    /// Every override element of `op`'s name after `name` (ignoring `append` / `prepend` /
    /// `remove`) is in `OVERRIDES`.
    fn conditions_hold(&self, name: &str, op: &VarOp, ovr: &OverrideState) -> bool {
        let full = self.expanded_name(op);
        let rest = if full == name {
            ""
        } else {
            match full.strip_prefix(name).and_then(|r| r.strip_prefix(':')) {
                Some(r) => r,
                None => return false,
            }
        };
        rest.split(':')
            .filter(|e| !e.is_empty() && !matches!(*e, "append" | "prepend" | "remove"))
            .all(|e| ovr.has(e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(o, r)| (o.to_string(), r.to_string()))
            .collect()
    }

    fn ovr(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn select_rightmost_wins() {
        let a = act(&[("a", "V:a"), ("b", "V:b")]);
        assert_eq!(
            select_variant(a.clone(), &ovr(&["a", "b"])).as_deref(),
            Some("V:b")
        );
        assert_eq!(select_variant(a, &ovr(&["b", "a"])).as_deref(), Some("V:a"));
    }

    #[test]
    fn select_chained_beats_prefix() {
        let a = act(&[("a", "V:a"), ("a:b", "V:a:b")]);
        assert_eq!(
            select_variant(a.clone(), &ovr(&["a", "b"])).as_deref(),
            Some("V:a:b")
        );
        assert_eq!(
            select_variant(a, &ovr(&["b", "a"])).as_deref(),
            Some("V:a:b")
        );
    }

    #[test]
    fn select_nothing() {
        assert_eq!(select_variant(Vec::new(), &ovr(&["a"])), None);
    }

    #[test]
    fn split_whitespace_like_python() {
        assert_eq!(split_keep_whitespace("a  b"), vec!["a", " ", " ", "b"]);
        assert_eq!(
            split_keep_whitespace(" a\tb "),
            vec![" ", "a", "\t", "b", " "]
        );
        assert!(split_keep_whitespace("").is_empty());
    }
}
