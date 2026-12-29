//! A strict subset of python expressions, so that the inline python of the pure helpers
//! (`${@bb.utils.contains('DISTRO_FEATURES', 'x', 'a', 'b', d)}`) is evaluated statically.
//!
//! BitBake runs `${@code}` with `eval(compile(code.strip(), ..., "eval"))` and substitutes
//! `str(result)` (`data_smart.py` `VariableParse.python_sub`). This module parses `code` and
//! evaluates it **only** when it is made of the constructs below, each with python's exact
//! semantics; anything else, anywhere in the expression, makes [`parse`] fail and the caller
//! leaves the expression unevaluated (and flagged), exactly as before:
//!
//! - literals: `'...'` / `"..."` strings with the escapes `\\ \' \" \n \t` (no prefixes,
//!   no triple quotes, no implicit concatenation), decimal integers, `True`, `False`, `None`,
//!   lists `[a, b]`;
//! - the name `d` (the datastore, only as an argument or for `d.getVar` / `d.getVarFlag` /
//!   `d.expand`);
//! - calls to the allowlisted helpers ([`Func`]), with positional and keyword arguments as
//!   their python signatures accept them, and to `len`, `bool` and `int` (positional only;
//!   `int` of an integer, a boolean or a plain decimal string);
//! - `<`, `<=`, `>`, `>=` between integers (booleans included), one per comparison;
//! - `a + b` (strings, lists), `a if c else b`, `and` / `or` / `not`, one `==` / `!=` / `in`
//!   / `not in` per comparison, `-` before an integer literal, `fmt % args` with `%s`, `%d`
//!   and `%%` only;
//! - a subscript `x[i]` of a list by an integer or a boolean (`['', 'x'][cond]`), and a
//!   slice `x[a:b]` (no step) of a list or a string, bounds integers, booleans or `None`;
//! - the string methods `split()` / `split(sep)`, `strip()` / `strip(chars)`,
//!   `replace(old, new)`, `startswith(s)`, `endswith(s)`, `lower()`, `upper()` (ASCII text
//!   only), `sep.join(list)`;
//! - exactly `os.uname()[4]` and `os.uname()[0].lower()` (OE-core's `BUILD_ARCH` /
//!   `BUILD_OS`), whose values come from `sous-chef.toml [build_host]` ([`Env::host`]);
//!   not given there, they stop with [`Stop::Uncertain`] naming the key. The host
//!   sous-chef runs on is never read.
//!
//! A python error (an `AttributeError` on `None`, an `IndexError`, a `ValueError` in
//! `to_boolean`) is never reproduced: evaluation stops with [`Stop::Unsupported`], since BitBake
//! would fail to expand the value. A helper whose result depends on the iteration order of a
//! python `set` of several strings (`oe.utils.both_contain` with several words,
//! `oe.utils.set_intersect`) is not evaluated either. The semantics of every helper, with its
//! source, are in `docs/bitbake-semantics.md` ("Inline python evaluated statically").

use std::cmp::Ordering;

use super::classfn::ClassFn;
use super::pydef::{Frame, PyDef};

/// Maximum nesting of the parser (brackets, calls, operators).
const MAX_NESTING: usize = 64;

/// Why an expression was not evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// Outside the subset, or python would raise.
    Unsupported(String),
    /// A value it reads is not certain (the reason names the variable).
    Uncertain(String),
}

/// What the expression reads from the datastore. Every method returns a *certain* value or
/// stops.
pub trait Env {
    /// `d.getVar(name)`: the finalised, expanded value, `None` when unset.
    fn get_var(&mut self, name: &str) -> Result<Option<String>, Stop>;
    /// `d.getVarFlag(name, flag)`: the expanded flag, `None` when unset.
    fn get_var_flag(&mut self, name: &str, flag: &str) -> Result<Option<String>, Stop>;
    /// `d.expand(text)`.
    fn expand(&mut self, text: &str) -> Result<String, Stop>;
    /// `Ok` when the class function `f` may be called: the definition of its name in force
    /// is the verified one ([`super::classfn`]). By default no definition is known.
    fn class_fn(&mut self, f: ClassFn) -> Result<(), Stop> {
        Err(unsupported(format!(
            "{} is a class function whose definition is not known here",
            f.name()
        )))
    }
    /// `bb.data.inherits_class(klass, d)`, when certain.
    fn inherits_class(&mut self, _klass: &str) -> Result<bool, Stop> {
        Err(unsupported("bb.data.inherits_class here"))
    }
    /// The definition of the class function `name` in force ([`super::pydef`]). By default there
    /// is none.
    fn class_def(&mut self, name: &str) -> Result<PyDef, Stop> {
        Err(unsupported(format!("the name `{name}`")))
    }
    /// A local variable of the running class function or comprehension.
    fn local(&mut self, _name: &str) -> Option<PyVal> {
        None
    }
    /// How many class functions are running.
    fn depth(&self) -> usize {
        0
    }
    /// One more step of a loop or a function.
    fn step(&mut self) -> Result<(), Stop> {
        Ok(())
    }
    /// What the build host's `os.uname()` gives for `read`: only from `sous-chef.toml
    /// [build_host]`, never from the host sous-chef runs on. By default not known.
    fn host(&mut self, read: HostRead) -> Result<String, Stop> {
        Err(host_unknown(read))
    }
    /// `needle in d.getVar("BBINCLUDED")`, when certain.
    fn included(&mut self, _needle: &str) -> Result<bool, Stop> {
        Err(included_unknown())
    }
}

/// Why something of `BBINCLUDED` is not evaluated.
pub fn included_unknown() -> Stop {
    Stop::Uncertain(
        "BBINCLUDED (every file BitBake read or looked for) is not known in full".into(),
    )
}

/// A read of the build host's `os.uname()` the subset knows (OE-core `bitbake.conf`,
/// Kirkstone to Wrynose: `BUILD_ARCH := "${@os.uname()[4]}"`,
/// `BUILD_OS := "${@os.uname()[0].lower()}"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostRead {
    /// `os.uname()[4]`: the machine (`uname -m`), `[build_host] arch`.
    Arch,
    /// `os.uname()[0].lower()`: the system name lowered, `[build_host] os`.
    OsLower,
}

impl HostRead {
    /// The code as written.
    pub fn code(self) -> &'static str {
        match self {
            HostRead::Arch => "os.uname()[4]",
            HostRead::OsLower => "os.uname()[0].lower()",
        }
    }

    /// The `[build_host]` key that gives it.
    pub fn key(self) -> &'static str {
        match self {
            HostRead::Arch => "arch",
            HostRead::OsLower => "os",
        }
    }
}

/// Why a host read is not evaluated when `[build_host]` does not give it.
pub fn host_unknown(read: HostRead) -> Stop {
    Stop::Uncertain(format!(
        "{} is the build host's, which sous-chef does not read; give [build_host] {} in sous-chef.toml",
        read.code(),
        read.key()
    ))
}

/// A python value of the subset.
#[derive(Debug, Clone, PartialEq)]
pub enum PyVal {
    None,
    Bool(bool),
    Int(i128),
    Str(String),
    List(Vec<PyVal>),
    Tuple(Vec<PyVal>),
    /// The datastore `d`.
    D,
    /// The value of `BBINCLUDED`: never empty, and not known as text (it also names files
    /// BitBake looked for in vain). Only `"<name>.bbclass" in` it is answered
    /// ([`Env::included`]).
    Included,
}

impl PyVal {
    /// Python truth value.
    pub(crate) fn truthy(&self) -> Result<bool, Stop> {
        Ok(match self {
            PyVal::None => false,
            PyVal::Bool(b) => *b,
            PyVal::Int(i) => *i != 0,
            PyVal::Str(s) => !s.is_empty(),
            PyVal::List(l) | PyVal::Tuple(l) => !l.is_empty(),
            PyVal::D => return Err(unsupported("the truth value of d")),
            PyVal::Included => true,
        })
    }

    pub(super) fn type_name(&self) -> &'static str {
        match self {
            PyVal::None => "None",
            PyVal::Bool(_) => "bool",
            PyVal::Int(_) => "int",
            PyVal::Str(_) => "str",
            PyVal::List(_) => "list",
            PyVal::Tuple(_) => "tuple",
            PyVal::D => "d",
            PyVal::Included => "BBINCLUDED",
        }
    }
}

/// `str(value)`, as `python_sub` substitutes it. A list (python's `repr`) and `d` are not
/// reproduced.
pub fn to_text(v: &PyVal) -> Result<String, Stop> {
    match v {
        PyVal::None => Ok("None".into()),
        PyVal::Bool(true) => Ok("True".into()),
        PyVal::Bool(false) => Ok("False".into()),
        PyVal::Int(i) => Ok(i.to_string()),
        PyVal::Str(s) => Ok(s.clone()),
        PyVal::List(_) | PyVal::Tuple(_) => Err(unsupported("str() of a list")),
        PyVal::D => Err(unsupported("str() of d")),
        PyVal::Included => Err(included_unknown()),
    }
}

pub(super) fn unsupported(why: impl Into<String>) -> Stop {
    Stop::Unsupported(why.into())
}

/// The most text one value may hold.
pub(super) const MAX_TEXT: usize = 1 << 20;

/// About how much memory a value takes.
pub(super) fn size(v: &PyVal) -> usize {
    match v {
        PyVal::Str(s) => s.len() + 8,
        PyVal::List(i) | PyVal::Tuple(i) => i.iter().map(size).sum::<usize>() + 8,
        _ => 8,
    }
}

fn sized(v: PyVal) -> Result<PyVal, Stop> {
    if size(&v) > MAX_TEXT {
        return Err(unsupported("a value too large"));
    }
    Ok(v)
}

/// The items python iterates over.
pub(super) fn items(v: PyVal) -> Result<Vec<PyVal>, Stop> {
    match v {
        PyVal::List(i) | PyVal::Tuple(i) => Ok(i),
        PyVal::Str(s) => Ok(s.chars().map(|c| PyVal::Str(c.to_string())).collect()),
        other => Err(unsupported(format!("a loop over {}", other.type_name()))),
    }
}

/// `a + b`.
pub(super) fn add(a: PyVal, b: PyVal) -> Result<PyVal, Stop> {
    let int = |v: &PyVal| match v {
        PyVal::Int(i) => Some(*i),
        PyVal::Bool(b) => Some(i128::from(*b)),
        _ => None,
    };
    if let (Some(x), Some(y)) = (int(&a), int(&b)) {
        return x
            .checked_add(y)
            .map(PyVal::Int)
            .ok_or_else(|| unsupported("an integer too large"));
    }
    match (a, b) {
        (PyVal::Str(mut x), PyVal::Str(y)) => {
            x.push_str(&y);
            sized(PyVal::Str(x))
        }
        (PyVal::List(mut x), PyVal::List(y)) => {
            x.extend(y);
            sized(PyVal::List(x))
        }
        (PyVal::Tuple(mut x), PyVal::Tuple(y)) => {
            x.extend(y);
            sized(PyVal::Tuple(x))
        }
        (a, b) => Err(unsupported(format!(
            "{} + {} (a TypeError or arithmetic)",
            a.type_name(),
            b.type_name()
        ))),
    }
}

/// What a parser needs to know of the function the code stands in.
#[derive(Debug, Clone, Default)]
pub(super) struct Names {
    /// Its local variables, which hide everything else.
    pub local: std::collections::BTreeSet<String>,
    /// `re` was imported.
    pub re: bool,
}

/// Names the parser gives a meaning, when no local variable hides them.
pub(super) const SPECIAL: &[&str] = &[
    "d", "os", "bb", "oe", "re", "len", "bool", "int", "str", "any", "all", "sorted", "list",
];

/// A short form of `code` for a note: whole when short, else the called name with its first
/// argument (`bb.utils.contains('DISTRO_FEATURES', ...)`), else cut.
pub fn short(code: &str) -> String {
    const MAX: usize = 60;
    let code = code.trim();
    if code.chars().count() <= MAX {
        return code.to_string();
    }
    let name_len = code
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'.')
        .count();
    if name_len > 0 && code.as_bytes().get(name_len) == Some(&b'(') {
        let rest = &code[name_len + 1..];
        let first: String = rest
            .chars()
            .take_while(|c| *c != ',' && *c != ')')
            .collect();
        let s = format!("{}({}, ...)", &code[..name_len], first.trim());
        if s.chars().count() <= MAX + 10 {
            return s;
        }
        return format!("{}(...)", &code[..name_len]);
    }
    let cut: String = code.chars().take(MAX - 3).collect();
    format!("{cut}...")
}

// ---------------------------------------------------------------------------------------
// Tokens

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Name(String),
    Str(String),
    /// An f-string: text, and code between braces.
    Formatted(Vec<(String, bool)>),
    Int(i128),
    Op(&'static str),
}

/// The parts of the f-string starting at the quote `c[i]`, and where it ends. `{{` and `}}` are
/// braces; a conversion (`!r`), a format (`:>3`) or `=` is outside the subset.
fn formatted(c: &[char], i: usize) -> Result<(Tok, usize), Stop> {
    let q = c[i];
    let bad = || unsupported("an f-string outside the subset");
    if c.get(i + 1) == Some(&q) && c.get(i + 2) == Some(&q) {
        return Err(bad());
    }
    let mut parts: Vec<(String, bool)> = Vec::new();
    let mut text = String::new();
    let mut j = i + 1;
    loop {
        match c.get(j) {
            None | Some('\\') => return Err(bad()),
            Some(x) if *x == q => break,
            Some('{') if c.get(j + 1) == Some(&'{') => {
                text.push('{');
                j += 2;
            }
            Some('}') if c.get(j + 1) == Some(&'}') => {
                text.push('}');
                j += 2;
            }
            Some('}') => return Err(bad()),
            Some('{') => {
                let mut code = String::new();
                let mut quote = None;
                let mut depth = 0usize;
                j += 1;
                loop {
                    let Some(&x) = c.get(j) else {
                        return Err(bad());
                    };
                    j += 1;
                    match (quote, x) {
                        (_, x) if x == q => return Err(bad()),
                        (Some(o), x) if x == o => quote = None,
                        (Some(_), _) => {}
                        (None, '\'' | '"') => quote = Some(x),
                        (None, '}') if depth == 0 => break,
                        (None, '!' | ':' | '=' | '{' | '\\') if depth == 0 => return Err(bad()),
                        (None, '(' | '[') => depth += 1,
                        (None, ')' | ']') => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    code.push(x);
                }
                parts.push((std::mem::take(&mut text), false));
                parts.push((code, true));
            }
            Some(x) => {
                text.push(*x);
                j += 1;
            }
        }
    }
    parts.push((text, false));
    Ok((Tok::Formatted(parts), j + 1))
}

/// Python's whitespace for `str.split()` / `str.strip()` (`Py_UNICODE_ISSPACE`): Rust's
/// `char::is_whitespace` plus U+001C..U+001F.
pub fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// True if `code` holds a string literal python would report as unterminated (a quote with
/// no closing quote on the line, a triple quote with no closing triple quote). BitBake
/// swallows that `SyntaxError` for the **whole** substitution pass (`expandWithRefs`), so
/// then no expression of the text is replaced.
pub fn has_unterminated_string(code: &str) -> bool {
    let c: Vec<char> = code.chars().collect();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '#' => return false,
            q @ ('\'' | '"') => {
                if c.get(i + 1) == Some(&q) && c.get(i + 2) == Some(&q) {
                    let mut j = i + 3;
                    loop {
                        if j + 3 > c.len() {
                            return true;
                        }
                        if c[j] == '\\' {
                            j += 2;
                            continue;
                        }
                        if c[j] == q && c[j + 1] == q && c[j + 2] == q {
                            i = j + 3;
                            break;
                        }
                        j += 1;
                    }
                    continue;
                }
                let mut j = i + 1;
                loop {
                    if j >= c.len() {
                        return true;
                    }
                    if c[j] == '\\' {
                        j += 2;
                        continue;
                    }
                    if c[j] == q {
                        break;
                    }
                    j += 1;
                }
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    false
}

fn tokenize(code: &str) -> Result<Vec<Tok>, Stop> {
    let c: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch == ' ' || ch == '\t' {
            i += 1;
            continue;
        }
        if ch == '\'' || ch == '"' {
            if c.get(i + 1) == Some(&ch) && c.get(i + 2) == Some(&ch) {
                return Err(unsupported("a triple-quoted string"));
            }
            let mut s = String::new();
            let mut j = i + 1;
            loop {
                let Some(&x) = c.get(j) else {
                    return Err(unsupported("an unterminated string"));
                };
                if x == ch {
                    break;
                }
                if x == '\\' {
                    let e = c.get(j + 1).copied();
                    match e {
                        Some('\\') => s.push('\\'),
                        Some('\'') => s.push('\''),
                        Some('"') => s.push('"'),
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        _ => return Err(unsupported("a string escape outside the subset")),
                    }
                    j += 2;
                    continue;
                }
                s.push(x);
                j += 1;
            }
            out.push(Tok::Str(s));
            i = j + 1;
            if matches!(c.get(i), Some('\'' | '"')) {
                return Err(unsupported("implicit string concatenation"));
            }
            continue;
        }
        if ch.is_ascii_digit() {
            let mut j = i;
            while j < c.len() && c[j].is_ascii_digit() {
                j += 1;
            }
            if j < c.len() && (c[j].is_alphanumeric() || c[j] == '_' || c[j] == '.') {
                return Err(unsupported("a number outside the subset"));
            }
            let digits: String = c[i..j].iter().collect();
            if digits.len() > 1 && digits.starts_with('0') {
                return Err(unsupported("an integer with leading zeros"));
            }
            let n: i128 = digits
                .parse()
                .map_err(|_| unsupported("an integer too large"))?;
            out.push(Tok::Int(n));
            i = j;
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let mut j = i;
            while j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            if j < c.len() && !c[j].is_ascii() {
                return Err(unsupported("a non-ASCII name"));
            }
            if let Some(&q @ ('\'' | '"')) = c.get(j) {
                let prefix: String = c[i..j].iter().collect();
                let (tok, end) = match prefix.as_str() {
                    "r" | "R" => {
                        // Backslashes stay; one before a quote keeps the string open.
                        let mut e = j + 1;
                        while c.get(e).is_some_and(|x| *x != q) {
                            e += if c[e] == '\\' { 2 } else { 1 };
                        }
                        if e >= c.len() || e == j + 1 && c.get(e + 1) == Some(&q) {
                            return Err(unsupported("a string outside the subset"));
                        }
                        (Tok::Str(c[j + 1..e].iter().collect()), e + 1)
                    }
                    "f" | "F" => formatted(&c, j)?,
                    _ => return Err(unsupported("a string prefix")),
                };
                out.push(tok);
                i = end;
                if matches!(c.get(i), Some('\'' | '"')) {
                    return Err(unsupported("implicit string concatenation"));
                }
                continue;
            }
            out.push(Tok::Name(c[i..j].iter().collect()));
            i = j;
            continue;
        }
        let two: String = c[i..(i + 2).min(c.len())].iter().collect();
        let op: &'static str = match two.as_str() {
            "==" => "==",
            "!=" => "!=",
            "<=" => "<=",
            ">=" => ">=",
            _ => match ch {
                '(' => "(",
                ')' => ")",
                '[' => "[",
                ']' => "]",
                ',' => ",",
                '.' => ".",
                '+' => "+",
                '-' => "-",
                '%' => "%",
                '=' => "=",
                ':' => ":",
                '<' => "<",
                '>' => ">",
                _ => return Err(unsupported(format!("`{ch}`"))),
            },
        };
        // `==` / `!=` are two characters; `<=`, `>=`, `+=` and the like are rejected by the
        // single-character table (`<`, `>`) or by the parser (`+` then `=`).
        i += op.len();
        out.push(Tok::Op(op));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// Syntax

/// An allowlisted function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Func {
    BbContains,
    BbContainsAny,
    BbFilter,
    BbToBoolean,
    BbVercmpString,
    OeConditional,
    OeIfelse,
    OeLessOrEqual,
    OeVersionLessOrEqual,
    OeBothContain,
    OePruneSuffix,
    OeAllDistroFeatures,
    OeAnyDistroFeatures,
    OeVartrue,
    OeSetDifference,
    OeFilterDefaultFeatures,
    OeClassFilterFeatures,
    DGetVar,
    DGetVarFlag,
    DExpand,
    Len,
    Bool,
    /// `int(x)` of an integer, a boolean or a decimal string.
    Int,
    /// `str(x)` of a string, an integer, a boolean or `None`.
    Str,
    Any,
    All,
    /// `sorted(x)` of strings.
    Sorted,
    /// `list(x)`.
    List,
    /// `re.sub(pattern, repl, string)`, for patterns python and Rust read alike.
    ReSub,
    /// `bb.data.inherits_class(klass, d)`.
    InheritsClass,
    /// `os.path.join(a, ...)`.
    PathJoin,
    PathBasename,
    PathDirname,
    PathNormpath,
    PathIsabs,
    /// A function a class defines with `def` ([`super::classfn`]).
    Class(ClassFn),
}

impl Func {
    fn bb_utils(name: &str) -> Option<Func> {
        Some(match name {
            "contains" => Func::BbContains,
            "contains_any" => Func::BbContainsAny,
            "filter" => Func::BbFilter,
            "to_boolean" => Func::BbToBoolean,
            "vercmp_string" => Func::BbVercmpString,
            _ => return None,
        })
    }

    fn oe_utils(name: &str) -> Option<Func> {
        Some(match name {
            "conditional" => Func::OeConditional,
            "ifelse" => Func::OeIfelse,
            "less_or_equal" => Func::OeLessOrEqual,
            "version_less_or_equal" => Func::OeVersionLessOrEqual,
            "both_contain" => Func::OeBothContain,
            "prune_suffix" => Func::OePruneSuffix,
            "all_distro_features" => Func::OeAllDistroFeatures,
            "any_distro_features" => Func::OeAnyDistroFeatures,
            "vartrue" => Func::OeVartrue,
            "set_difference" => Func::OeSetDifference,
            "filter_default_features" => Func::OeFilterDefaultFeatures,
            "class_filter_features" => Func::OeClassFilterFeatures,
            _ => return None,
        })
    }

    fn d_method(name: &str) -> Option<Func> {
        Some(match name {
            "getVar" => Func::DGetVar,
            "getVarFlag" => Func::DGetVarFlag,
            "expand" => Func::DExpand,
            _ => return None,
        })
    }

    /// The python parameters: name and default (`None` = required).
    fn params(self) -> &'static [(&'static str, Option<Dflt>)] {
        use Dflt as D;
        match self {
            Func::BbContains | Func::BbContainsAny => &[
                ("variable", None),
                ("checkvalues", None),
                ("truevalue", None),
                ("falsevalue", None),
                ("d", None),
            ],
            Func::BbFilter => &[("variable", None), ("checkvalues", None), ("d", None)],
            Func::BbToBoolean => &[("string", None), ("default", Some(D::None))],
            Func::BbVercmpString => &[("a", None), ("b", None)],
            Func::OeConditional | Func::OeLessOrEqual | Func::OeVersionLessOrEqual => &[
                ("variable", None),
                ("checkvalue", None),
                ("truevalue", None),
                ("falsevalue", None),
                ("d", None),
            ],
            Func::OeIfelse => &[
                ("condition", None),
                ("iftrue", Some(D::True)),
                ("iffalse", Some(D::False)),
            ],
            Func::OeBothContain => &[
                ("variable1", None),
                ("variable2", None),
                ("checkvalue", None),
                ("d", None),
            ],
            Func::OePruneSuffix => &[("var", None), ("suffixes", None), ("d", None)],
            Func::OeAllDistroFeatures | Func::OeAnyDistroFeatures => &[
                ("d", None),
                ("features", None),
                ("truevalue", Some(D::One)),
                ("falsevalue", Some(D::Empty)),
            ],
            Func::OeVartrue => &[
                ("var", None),
                ("iftrue", None),
                ("iffalse", None),
                ("d", None),
            ],
            Func::OeSetDifference => &[("variable1", None), ("variable2", None), ("d", None)],
            Func::OeFilterDefaultFeatures => &[("varname", None), ("d", None)],
            Func::OeClassFilterFeatures => &[
                ("defaults", None),
                ("features_var", None),
                ("filter_var", None),
                ("d", None),
            ],
            // `getVar(self, var, expand=True, noweakdefault=False, parsing=False)`: only the
            // first two are accepted.
            Func::DGetVar => &[("var", None), ("expand", Some(D::True))],
            // `getVarFlag(self, var, flag, expand=True, ...)`.
            Func::DGetVarFlag => &[("var", None), ("flag", None), ("expand", Some(D::True))],
            // `expand(self, s, varname=None)`: `varname` is not accepted.
            Func::DExpand => &[("s", None)],
            // Positional-only in python: an empty name never matches a keyword.
            Func::Len => &[("", None)],
            Func::Bool => &[("", Some(D::False))],
            Func::Int | Func::Str | Func::Any | Func::All | Func::Sorted | Func::List => {
                &[("", None)]
            }
            Func::ReSub => &[("pattern", None), ("repl", None), ("string", None)],
            Func::InheritsClass => &[("klass", None), ("d", None)],
            // Any number of arguments: bound in `eval_node`.
            Func::PathJoin => &[],
            Func::PathBasename | Func::PathDirname => &[("p", None)],
            Func::PathNormpath => &[("path", None)],
            Func::PathIsabs => &[("s", None)],
            Func::Class(ClassFn::BaseSetFilespath) => &[("path", None), ("d", None)],
            Func::Class(ClassFn::GnomeVerdir) => &[("v", None)],
            Func::Class(ClassFn::MapKernelArch | ClassFn::MapUbootArch) => {
                &[("a", None), ("d", None)]
            }
            Func::Class(
                ClassFn::GetAutotoolsDep
                | ClassFn::GetBaseDep
                | ClassFn::GettextDependencies
                | ClassFn::GettextOeconf,
            ) => &[("d", None)],
        }
    }

    /// The name as written, for notes.
    pub fn name(self) -> &'static str {
        match self {
            Func::BbContains => "bb.utils.contains",
            Func::BbContainsAny => "bb.utils.contains_any",
            Func::BbFilter => "bb.utils.filter",
            Func::BbToBoolean => "bb.utils.to_boolean",
            Func::BbVercmpString => "bb.utils.vercmp_string",
            Func::OeConditional => "oe.utils.conditional",
            Func::OeIfelse => "oe.utils.ifelse",
            Func::OeLessOrEqual => "oe.utils.less_or_equal",
            Func::OeVersionLessOrEqual => "oe.utils.version_less_or_equal",
            Func::OeBothContain => "oe.utils.both_contain",
            Func::OePruneSuffix => "oe.utils.prune_suffix",
            Func::OeAllDistroFeatures => "oe.utils.all_distro_features",
            Func::OeAnyDistroFeatures => "oe.utils.any_distro_features",
            Func::OeVartrue => "oe.utils.vartrue",
            Func::OeSetDifference => "oe.utils.set_difference",
            Func::OeFilterDefaultFeatures => "oe.utils.filter_default_features",
            Func::OeClassFilterFeatures => "oe.utils.class_filter_features",
            Func::DGetVar => "d.getVar",
            Func::DGetVarFlag => "d.getVarFlag",
            Func::DExpand => "d.expand",
            Func::Len => "len",
            Func::Bool => "bool",
            Func::Int => "int",
            Func::Str => "str",
            Func::Any => "any",
            Func::All => "all",
            Func::Sorted => "sorted",
            Func::List => "list",
            Func::ReSub => "re.sub",
            Func::InheritsClass => "bb.data.inherits_class",
            Func::PathJoin => "os.path.join",
            Func::PathBasename => "os.path.basename",
            Func::PathDirname => "os.path.dirname",
            Func::PathNormpath => "os.path.normpath",
            Func::PathIsabs => "os.path.isabs",
            Func::Class(f) => f.name(),
        }
    }
}

/// A parameter default.
#[derive(Debug, Clone, Copy)]
enum Dflt {
    None,
    True,
    False,
    One,
    Empty,
}

impl Dflt {
    fn value(self) -> PyVal {
        match self {
            Dflt::None => PyVal::None,
            Dflt::True => PyVal::Bool(true),
            Dflt::False => PyVal::Bool(false),
            Dflt::One => PyVal::Str("1".into()),
            Dflt::Empty => PyVal::Str(String::new()),
        }
    }
}

/// A string method of the subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Method {
    Split,
    Strip,
    Replace,
    Startswith,
    Endswith,
    Lower,
    Upper,
    Join,
    Lstrip,
    Rstrip,
    Rsplit,
    Partition,
    Rpartition,
    Find,
    Count,
    Removeprefix,
    Removesuffix,
    Isdigit,
    /// `'{}'.format(...)`.
    Format,
}

impl Method {
    fn from_name(s: &str) -> Option<Method> {
        Some(match s {
            "split" => Method::Split,
            "strip" => Method::Strip,
            "replace" => Method::Replace,
            "startswith" => Method::Startswith,
            "endswith" => Method::Endswith,
            "lower" => Method::Lower,
            "upper" => Method::Upper,
            "join" => Method::Join,
            "lstrip" => Method::Lstrip,
            "rstrip" => Method::Rstrip,
            "rsplit" => Method::Rsplit,
            "partition" => Method::Partition,
            "rpartition" => Method::Rpartition,
            "find" => Method::Find,
            "count" => Method::Count,
            "removeprefix" => Method::Removeprefix,
            "removesuffix" => Method::Removesuffix,
            "isdigit" => Method::Isdigit,
            "format" => Method::Format,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CmpOp {
    Eq,
    Ne,
    In,
    NotIn,
    Lt,
    Le,
    Gt,
    Ge,
}

/// A parsed expression of the subset.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr(Node);

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Node {
    Lit(PyVal),
    /// A variable of a class function or a comprehension.
    Name(String),
    /// A function some class defines ([`Env::class_def`]).
    UserCall {
        name: String,
        args: Vec<Node>,
        kwargs: Vec<(String, Node)>,
    },
    /// `[elt for target in iter if cond ...]`, also as the only argument of a call.
    Comp {
        elt: Box<Node>,
        target: Vec<String>,
        iter: Box<Node>,
        conds: Vec<Node>,
    },
    /// An f-string's parts.
    Formatted(Vec<Node>),
    /// `a - b` of integers.
    Sub(Box<Node>, Box<Node>),
    /// `x is None`; `true`: `is not`.
    IsNone(Box<Node>, bool),
    /// `x[::-1]`.
    Reversed(Box<Node>),
    /// Code outside the subset in a class function: an error once it is reached.
    Unsupported(String),
    /// `os.uname()[4]` or `os.uname()[0].lower()` ([`Env::host`]).
    Host(HostRead),
    List(Vec<Node>),
    Call {
        func: Func,
        args: Vec<Node>,
        kwargs: Vec<(String, Node)>,
    },
    Method {
        recv: Box<Node>,
        method: Method,
        args: Vec<Node>,
    },
    Index(Box<Node>, Box<Node>),
    /// `x[start:stop]` (no step); a missing bound is `None`.
    Slice(Box<Node>, Option<Box<Node>>, Option<Box<Node>>),
    /// `fmt % args`.
    Format(Box<Node>, Box<Node>),
    Tuple(Vec<Node>),
    Add(Box<Node>, Box<Node>),
    Not(Box<Node>),
    And(Box<Node>, Box<Node>),
    Or(Box<Node>, Box<Node>),
    Cmp(CmpOp, Box<Node>, Box<Node>),
    IfElse {
        body: Box<Node>,
        cond: Box<Node>,
        orelse: Box<Node>,
    },
}

impl Expr {
    /// The allowlisted functions it calls, in order of first appearance.
    pub fn funcs(&self) -> Vec<Func> {
        let mut out = Vec::new();
        self.0.funcs(&mut out);
        out
    }
}

impl Node {
    fn funcs(&self, out: &mut Vec<Func>) {
        match self {
            Node::Lit(_) | Node::Host(_) | Node::Name(_) | Node::Unsupported(_) => {}
            Node::UserCall { args, kwargs, .. } => {
                args.iter().for_each(|n| n.funcs(out));
                kwargs.iter().for_each(|(_, n)| n.funcs(out));
            }
            Node::Comp {
                elt, iter, conds, ..
            } => {
                elt.funcs(out);
                iter.funcs(out);
                conds.iter().for_each(|n| n.funcs(out));
            }
            Node::IsNone(a, _) | Node::Reversed(a) => a.funcs(out),
            Node::List(v) | Node::Tuple(v) | Node::Formatted(v) => {
                v.iter().for_each(|n| n.funcs(out))
            }
            Node::Call { func, args, kwargs } => {
                if !out.contains(func) {
                    out.push(*func);
                }
                args.iter().for_each(|n| n.funcs(out));
                kwargs.iter().for_each(|(_, n)| n.funcs(out));
            }
            Node::Method { recv, args, .. } => {
                recv.funcs(out);
                args.iter().for_each(|n| n.funcs(out));
            }
            Node::Index(a, b)
            | Node::Add(a, b)
            | Node::Sub(a, b)
            | Node::And(a, b)
            | Node::Or(a, b)
            | Node::Format(a, b) => {
                a.funcs(out);
                b.funcs(out);
            }
            Node::Cmp(_, a, b) => {
                a.funcs(out);
                b.funcs(out);
            }
            Node::Slice(a, lo, hi) => {
                a.funcs(out);
                for b in [lo, hi].into_iter().flatten() {
                    b.funcs(out);
                }
            }
            Node::Not(a) => a.funcs(out),
            Node::IfElse { body, cond, orelse } => {
                body.funcs(out);
                cond.funcs(out);
                orelse.funcs(out);
            }
        }
    }
}

/// Parses `code` (the text between `${@` and `}`; python's surrounding whitespace is
/// stripped first, as `python_sub` does). `Err` when anything is outside the subset.
pub fn parse(code: &str) -> Result<Expr, Stop> {
    parse_in(code, &Names::default()).map(Expr)
}

/// [`parse`] for code in a class function with these names.
pub(super) fn parse_in(code: &str, names: &Names) -> Result<Node, Stop> {
    let mut toks = tokenize(code.trim_matches(py_space))?;
    own_d(&mut toks);
    if toks.is_empty() {
        return Err(unsupported("an empty expression"));
    }
    let mut p = Parser {
        toks,
        pos: 0,
        depth: 0,
        names,
    };
    let n = p.expr()?;
    if p.pos != p.toks.len() {
        return Err(unsupported("text after the expression"));
    }
    Ok(n)
}

/// `'%s' % d for d in X`: a comprehension has names of its own, so its `d` is not the
/// datastore. It gets a name that no source can write. `X`, the first iterable, belongs to
/// what is around the comprehension and keeps its `d`.
fn own_d(toks: &mut [Tok]) {
    let is = |t: Option<&Tok>, s: &str| matches!(t, Some(Tok::Name(n)) if n == s);
    let opens = |t: &Tok| matches!(t, Tok::Op("(" | "[" | "{"));
    let closes = |t: &Tok| matches!(t, Tok::Op(")" | "]" | "}"));
    for at in 0..toks.len() {
        if !is(toks.get(at), "for") {
            continue;
        }
        // The first `name` at this level from `from` on, else the end of the comprehension.
        let next = |from: usize, name: &str| {
            let mut depth = 0usize;
            let mut i = from;
            while let Some(t) = toks.get(i) {
                if depth == 0 && (closes(t) || is(Some(t), name)) {
                    break;
                }
                depth = (depth + usize::from(opens(t))).saturating_sub(usize::from(closes(t)));
                i += 1;
            }
            i
        };
        let within = next(at, "in");
        if !(at..within).any(|i| is(toks.get(i), "d")) {
            continue;
        }
        let conditions = next(within, "if");
        let end = next(conditions, "");
        let mut depth = 0usize;
        let mut start = at;
        while let Some(t) = start.checked_sub(1).and_then(|i| toks.get(i)) {
            if depth == 0 && opens(t) {
                break;
            }
            depth = (depth + usize::from(closes(t))).saturating_sub(usize::from(opens(t)));
            start -= 1;
        }
        let own: Vec<usize> = (start..within).chain(conditions..end).collect();
        // Code in an f-string is read by itself: the parser refuses the comprehension.
        if own
            .iter()
            .any(|i| matches!(toks.get(*i), Some(Tok::Formatted(_))))
        {
            continue;
        }
        for i in own {
            let attribute = i > 0 && matches!(toks[i - 1], Tok::Op("."));
            let keyword = matches!(toks.get(i + 1), Some(Tok::Op("=")));
            if is(toks.get(i), "d") && !attribute && !keyword {
                toks[i] = Tok::Name("d of a comprehension".into());
            }
        }
    }
}

/// Positional and keyword arguments of a call.
type Args = (Vec<Node>, Vec<(String, Node)>);

struct Parser<'a> {
    toks: Vec<Tok>,
    pos: usize,
    depth: usize,
    names: &'a Names,
}

const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn peek_at(&self, k: usize) -> Option<&Tok> {
        self.toks.get(self.pos + k)
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(o)) if *o == op)
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Tok::Name(n)) if n == kw)
    }

    fn eat_op(&mut self, op: &str) -> Result<(), Stop> {
        if self.is_op(op) {
            self.pos += 1;
            Ok(())
        } else {
            Err(unsupported(format!("expected `{op}`")))
        }
    }

    fn name(&mut self) -> Result<String, Stop> {
        match self.peek() {
            Some(Tok::Name(n)) => {
                let n = n.clone();
                self.pos += 1;
                Ok(n)
            }
            _ => Err(unsupported("expected a name")),
        }
    }

    fn nest(&mut self) -> Result<(), Stop> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(unsupported("nesting too deep"));
        }
        Ok(())
    }

    /// `or_test ['if' or_test 'else' test]`
    fn expr(&mut self) -> Result<Node, Stop> {
        self.nest()?;
        let body = self.or_expr()?;
        let n = if self.is_kw("if") {
            self.pos += 1;
            let cond = self.or_expr()?;
            if !self.is_kw("else") {
                return Err(unsupported("`if` without `else`"));
            }
            self.pos += 1;
            let orelse = self.expr()?;
            Node::IfElse {
                body: Box::new(body),
                cond: Box::new(cond),
                orelse: Box::new(orelse),
            }
        } else {
            body
        };
        self.depth -= 1;
        Ok(n)
    }

    fn or_expr(&mut self) -> Result<Node, Stop> {
        let mut l = self.and_expr()?;
        while self.is_kw("or") {
            self.pos += 1;
            let r = self.and_expr()?;
            l = Node::Or(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and_expr(&mut self) -> Result<Node, Stop> {
        let mut l = self.not_expr()?;
        while self.is_kw("and") {
            self.pos += 1;
            let r = self.not_expr()?;
            l = Node::And(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn not_expr(&mut self) -> Result<Node, Stop> {
        if self.is_kw("not") {
            self.pos += 1;
            self.nest()?;
            let n = self.not_expr()?;
            self.depth -= 1;
            return Ok(Node::Not(Box::new(n)));
        }
        self.comparison()
    }

    fn cmp_op(&mut self) -> Option<CmpOp> {
        let op = match self.peek() {
            Some(Tok::Op("==")) => CmpOp::Eq,
            Some(Tok::Op("!=")) => CmpOp::Ne,
            Some(Tok::Name(n)) if n == "in" => CmpOp::In,
            Some(Tok::Op("<")) => CmpOp::Lt,
            Some(Tok::Op("<=")) => CmpOp::Le,
            Some(Tok::Op(">")) => CmpOp::Gt,
            Some(Tok::Op(">=")) => CmpOp::Ge,
            Some(Tok::Name(n))
                if n == "not" && matches!(self.peek_at(1), Some(Tok::Name(m)) if m == "in") =>
            {
                self.pos += 1;
                CmpOp::NotIn
            }
            _ => return None,
        };
        self.pos += 1;
        Some(op)
    }

    fn comparison(&mut self) -> Result<Node, Stop> {
        let l = self.sum()?;
        let Some(op) = self.cmp_op() else {
            if self.is_kw("is") {
                self.pos += 1;
                let not = self.is_kw("not");
                self.pos += usize::from(not);
                if !self.is_kw("None") {
                    return Err(unsupported("`is`"));
                }
                self.pos += 1;
                if self.cmp_op().is_some() || self.is_kw("is") {
                    return Err(unsupported("a chained comparison"));
                }
                return Ok(Node::IsNone(Box::new(l), not));
            }
            return Ok(l);
        };
        let r = self.sum()?;
        if self.cmp_op().is_some() || self.is_kw("is") {
            return Err(unsupported("a chained comparison"));
        }
        Ok(Node::Cmp(op, Box::new(l), Box::new(r)))
    }

    fn sum(&mut self) -> Result<Node, Stop> {
        let mut l = self.term()?;
        loop {
            if self.is_op("+") {
                self.pos += 1;
                let r = self.term()?;
                l = Node::Add(Box::new(l), Box::new(r));
            } else if self.is_op("-") {
                self.pos += 1;
                let r = self.term()?;
                l = Node::Sub(Box::new(l), Box::new(r));
            } else {
                return Ok(l);
            }
        }
    }

    /// `unary ('%' unary)*` (python's `*` level; only `%` is accepted).
    fn term(&mut self) -> Result<Node, Stop> {
        let mut l = self.unary()?;
        while self.is_op("%") {
            self.pos += 1;
            let r = self.unary()?;
            l = Node::Format(Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn unary(&mut self) -> Result<Node, Stop> {
        if self.is_op("-") {
            // Only a negative integer literal (a list index such as `[-1]`).
            if let Some(Tok::Int(n)) = self.peek_at(1) {
                let n = *n;
                // A trailer after the literal (`-1 .x`) would bind tighter than the minus.
                if !matches!(self.peek_at(2), Some(Tok::Op("." | "(" | "["))) {
                    self.pos += 2;
                    return Ok(Node::Lit(PyVal::Int(-n)));
                }
            }
            return Err(unsupported("unary minus"));
        }
        if self.is_op("+") {
            return Err(unsupported("unary plus"));
        }
        self.primary()
    }

    fn args(&mut self) -> Result<Args, Stop> {
        // After `(`.
        let mut args = Vec::new();
        let mut kwargs: Vec<(String, Node)> = Vec::new();
        self.nest()?;
        loop {
            if self.is_op(")") {
                self.pos += 1;
                break;
            }
            let kw = match (self.peek(), self.peek_at(1)) {
                (Some(Tok::Name(n)), Some(Tok::Op("="))) if !KEYWORDS.contains(&n.as_str()) => {
                    Some(n.clone())
                }
                _ => None,
            };
            if let Some(k) = kw {
                self.pos += 2;
                let v = self.expr()?;
                if kwargs.iter().any(|(n, _)| *n == k) {
                    return Err(unsupported("a repeated keyword argument"));
                }
                kwargs.push((k, v));
            } else {
                if !kwargs.is_empty() {
                    return Err(unsupported(
                        "a positional argument after a keyword argument",
                    ));
                }
                let a = self.expr()?;
                if self.is_kw("for") {
                    // A generator, read to its end by what is called.
                    if !args.is_empty() {
                        return Err(unsupported("a generator beside other arguments"));
                    }
                    let a = self.comprehension(a)?;
                    if !self.is_op(")") {
                        return Err(unsupported("a generator beside other arguments"));
                    }
                    args.push(a);
                    continue;
                }
                args.push(a);
            }
            if self.is_op(",") {
                self.pos += 1;
            } else if !self.is_op(")") {
                return Err(unsupported("expected `,` or `)`"));
            }
        }
        self.depth -= 1;
        Ok((args, kwargs))
    }

    /// `for names in iter [if cond]...` after the element `elt`.
    fn comprehension(&mut self, elt: Node) -> Result<Node, Stop> {
        self.pos += 1;
        let mut target = vec![self.name()?];
        while self.is_op(",") {
            self.pos += 1;
            target.push(self.name()?);
        }
        // The element was read before its names were known.
        if target
            .iter()
            .any(|t| SPECIAL.contains(&t.as_str()) || KEYWORDS.contains(&t.as_str()))
        {
            return Err(unsupported("a comprehension that hides a name"));
        }
        if !self.is_kw("in") {
            return Err(unsupported("a comprehension outside the subset"));
        }
        self.pos += 1;
        let iter = self.or_expr()?;
        let mut conds = Vec::new();
        while self.is_kw("if") {
            self.pos += 1;
            conds.push(self.or_expr()?);
        }
        if self.is_kw("for") || self.is_kw("async") {
            return Err(unsupported("a comprehension with several `for`"));
        }
        Ok(Node::Comp {
            elt: Box::new(elt),
            target,
            iter: Box::new(iter),
            conds,
        })
    }

    fn call(&mut self, func: Func) -> Result<Node, Stop> {
        self.eat_op("(")?;
        let (args, kwargs) = self.args()?;
        Ok(Node::Call { func, args, kwargs })
    }

    fn atom(&mut self) -> Result<Node, Stop> {
        let Some(t) = self.peek().cloned() else {
            return Err(unsupported("an incomplete expression"));
        };
        match t {
            Tok::Str(s) => {
                self.pos += 1;
                Ok(Node::Lit(PyVal::Str(s)))
            }
            Tok::Formatted(parts) => {
                self.pos += 1;
                self.nest()?;
                let parts = parts
                    .into_iter()
                    .map(|(text, code)| {
                        if code {
                            parse_in(&text, self.names)
                        } else {
                            Ok(Node::Lit(PyVal::Str(text)))
                        }
                    })
                    .collect::<Result<_, _>>()?;
                self.depth -= 1;
                Ok(Node::Formatted(parts))
            }
            Tok::Int(n) => {
                self.pos += 1;
                Ok(Node::Lit(PyVal::Int(n)))
            }
            Tok::Op("(") => {
                // A parenthesised expression, or a tuple (only `%` accepts one).
                self.pos += 1;
                self.nest()?;
                let mut items = Vec::new();
                let mut tuple = false;
                loop {
                    if self.is_op(")") {
                        self.pos += 1;
                        break;
                    }
                    items.push(self.expr()?);
                    if self.is_kw("for") {
                        return Err(unsupported("a generator"));
                    }
                    if self.is_op(",") {
                        tuple = true;
                        self.pos += 1;
                    } else if !self.is_op(")") {
                        return Err(unsupported("expected `,` or `)`"));
                    }
                }
                self.depth -= 1;
                if items.len() == 1 && !tuple {
                    items
                        .pop()
                        .ok_or_else(|| unsupported("an empty expression"))
                } else {
                    Ok(Node::Tuple(items))
                }
            }
            Tok::Op("[") => {
                self.pos += 1;
                self.nest()?;
                let mut items = Vec::new();
                loop {
                    if self.is_op("]") {
                        self.pos += 1;
                        break;
                    }
                    items.push(self.expr()?);
                    if self.is_kw("for") {
                        let elt = items
                            .pop()
                            .filter(|_| items.is_empty())
                            .ok_or_else(|| unsupported("a comprehension"))?;
                        let comp = self.comprehension(elt)?;
                        self.eat_op("]")?;
                        self.depth -= 1;
                        return Ok(comp);
                    }
                    if self.is_op(",") {
                        self.pos += 1;
                    } else if !self.is_op("]") {
                        return Err(unsupported("expected `,` or `]`"));
                    }
                }
                self.depth -= 1;
                Ok(Node::List(items))
            }
            Tok::Name(n) => {
                self.pos += 1;
                match n.as_str() {
                    "True" => Ok(Node::Lit(PyVal::Bool(true))),
                    "False" => Ok(Node::Lit(PyVal::Bool(false))),
                    "None" => Ok(Node::Lit(PyVal::None)),
                    k if KEYWORDS.contains(&k) => Err(unsupported(format!("`{k}`"))),
                    _ if self.names.local.contains(&n) => {
                        if self.is_op("(") {
                            return Err(unsupported("a call of a variable"));
                        }
                        Ok(Node::Name(n))
                    }
                    "str" if self.is_op("(") => self.call(Func::Str),
                    "any" if self.is_op("(") => self.call(Func::Any),
                    "all" if self.is_op("(") => self.call(Func::All),
                    "sorted" if self.is_op("(") => self.call(Func::Sorted),
                    "list" if self.is_op("(") => self.call(Func::List),
                    "re" if self.names.re => {
                        self.eat_op(".")?;
                        match self.name()?.as_str() {
                            "sub" => self.call(Func::ReSub),
                            m => Err(unsupported(format!("re.{m} is not on the allowlist"))),
                        }
                    }
                    "len" if self.is_op("(") => self.call(Func::Len),
                    "bool" if self.is_op("(") => self.call(Func::Bool),
                    "int" if self.is_op("(") => self.call(Func::Int),
                    "d" => {
                        if self.is_op(".") {
                            self.pos += 1;
                            let m = self.name()?;
                            let f = Func::d_method(&m).ok_or_else(|| {
                                unsupported(format!("d.{m} is not on the allowlist"))
                            })?;
                            self.call(f)
                        } else {
                            Ok(Node::Lit(PyVal::D))
                        }
                    }
                    "os" if matches!(self.peek_at(1), Some(Tok::Name(m)) if m == "path") => {
                        self.pos += 2;
                        self.eat_op(".")?;
                        let f = self.name()?;
                        let func = match f.as_str() {
                            "join" => Func::PathJoin,
                            "basename" => Func::PathBasename,
                            "dirname" => Func::PathDirname,
                            "normpath" => Func::PathNormpath,
                            "isabs" => Func::PathIsabs,
                            _ => {
                                return Err(unsupported(format!(
                                    "os.path.{f} is not on the allowlist"
                                )));
                            }
                        };
                        self.call(func)
                    }
                    "os" => self.host_read(),
                    "bb" | "oe" => {
                        self.eat_op(".")?;
                        let module = self.name()?;
                        if n == "bb" && module == "data" {
                            self.eat_op(".")?;
                            let f = self.name()?;
                            if f != "inherits_class" {
                                return Err(unsupported(format!(
                                    "bb.data.{f} is not on the allowlist"
                                )));
                            }
                            return self.call(Func::InheritsClass);
                        }
                        if module != "utils" {
                            return Err(unsupported(format!(
                                "{n}.{module} is not on the allowlist"
                            )));
                        }
                        self.eat_op(".")?;
                        let f = self.name()?;
                        let func = if n == "bb" {
                            Func::bb_utils(&f)
                        } else {
                            Func::oe_utils(&f)
                        }
                        .ok_or_else(|| {
                            unsupported(format!("{n}.utils.{f} is not on the allowlist"))
                        })?;
                        self.call(func)
                    }
                    _ => match ClassFn::from_name(&n) {
                        Some(f) if self.is_op("(") => self.call(Func::Class(f)),
                        // A special name that is not called, or a module not imported.
                        _ if SPECIAL.contains(&n.as_str()) => {
                            Err(unsupported(format!("the name `{n}`")))
                        }
                        _ if self.is_op("(") => {
                            self.pos += 1;
                            let (args, kwargs) = self.args()?;
                            Ok(Node::UserCall {
                                name: n,
                                args,
                                kwargs,
                            })
                        }
                        _ => Ok(Node::Name(n)),
                    },
                }
            }
            Tok::Op(o) => Err(unsupported(format!("`{o}`"))),
        }
    }

    /// After the name `os`: exactly `.uname()[4]` or `.uname()[0].lower()` ([`HostRead`]).
    /// `os.uname()[0]` not lowered is refused: `[build_host] os` gives the lowered name only,
    /// its case is not known. Any other `os.` name or `uname()` field is outside the subset.
    fn host_read(&mut self) -> Result<Node, Stop> {
        self.eat_op(".")?;
        let f = self.name()?;
        if f != "uname" {
            return Err(unsupported(format!("os.{f} is not on the allowlist")));
        }
        self.eat_op("(")?;
        self.eat_op(")")?;
        let field = match (self.peek(), self.peek_at(1), self.peek_at(2)) {
            (Some(Tok::Op("[")), Some(Tok::Int(i)), Some(Tok::Op("]"))) => *i,
            _ => {
                return Err(unsupported(
                    "os.uname() other than os.uname()[4] or os.uname()[0].lower()",
                ));
            }
        };
        self.pos += 3;
        match field {
            4 => Ok(Node::Host(HostRead::Arch)),
            0 if self.is_op(".")
                && matches!(self.peek_at(1), Some(Tok::Name(n)) if n == "lower")
                && matches!(self.peek_at(2), Some(Tok::Op("(")))
                && matches!(self.peek_at(3), Some(Tok::Op(")"))) =>
            {
                self.pos += 4;
                Ok(Node::Host(HostRead::OsLower))
            }
            0 => Err(unsupported(
                "os.uname()[0] not lowered (its case is not known; [build_host] os gives os.uname()[0].lower())",
            )),
            i => Err(unsupported(format!(
                "os.uname()[{i}] (only [4] and [0].lower() can be given in [build_host])"
            ))),
        }
    }

    fn primary(&mut self) -> Result<Node, Stop> {
        let mut n = self.atom()?;
        loop {
            if self.is_op(".") {
                self.pos += 1;
                let m = self.name()?;
                let method = Method::from_name(&m)
                    .ok_or_else(|| unsupported(format!("the method `.{m}`")))?;
                if !self.is_op("(") {
                    return Err(unsupported("an attribute that is not called"));
                }
                self.pos += 1;
                let (args, kwargs) = self.args()?;
                if !kwargs.is_empty() {
                    return Err(unsupported("keyword arguments to a string method"));
                }
                n = Node::Method {
                    recv: Box::new(n),
                    method,
                    args,
                };
            } else if self.is_op("[") {
                self.pos += 1;
                let lo = if self.is_op(":") {
                    None
                } else {
                    Some(self.expr()?)
                };
                if self.is_op(":") {
                    // `x[a:b]`; of those with a step (`x[a:b:c]`) only `x[::-1]`.
                    self.pos += 1;
                    if lo.is_none()
                        && self.is_op(":")
                        && matches!(self.peek_at(1), Some(Tok::Op("-")))
                        && matches!(self.peek_at(2), Some(Tok::Int(1)))
                        && matches!(self.peek_at(3), Some(Tok::Op("]")))
                    {
                        self.pos += 4;
                        n = Node::Reversed(Box::new(n));
                        continue;
                    }
                    let hi = if self.is_op("]") {
                        None
                    } else {
                        Some(Box::new(self.expr()?))
                    };
                    if !self.is_op("]") {
                        return Err(unsupported("a slice with a step, or a tuple index"));
                    }
                    self.pos += 1;
                    n = Node::Slice(Box::new(n), lo.map(Box::new), hi);
                    continue;
                }
                let Some(i) = lo else {
                    return Err(unsupported("an empty subscript"));
                };
                if !self.is_op("]") {
                    return Err(unsupported("a tuple index"));
                }
                self.pos += 1;
                n = Node::Index(Box::new(n), Box::new(i));
            } else if self.is_op("(") {
                return Err(unsupported("a call of something not on the allowlist"));
            } else {
                return Ok(n);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Evaluation

/// Evaluates `e` against `env`.
pub fn eval(e: &Expr, env: &mut dyn Env) -> Result<PyVal, Stop> {
    eval_node(&e.0, env)
}

/// Most possible values [`candidates`] lists.
const MAX_CANDIDATES: usize = 16;

/// The values `str()` of `e` may take when `e` cannot be evaluated, each one exact: `None`
/// unless every way the expression can end is a sub-expression that evaluates exactly. What
/// python guarantees, whatever the unknown part is (python never reaches a value other than
/// these: it returns one of them or raises, and a raise fails BitBake's expansion):
///
/// - `[a, b, ...][i]`, a list literal subscripted by anything: one of the elements (or an
///   `IndexError` / `TypeError`);
/// - `a if c else b`: `a` or `b`;
/// - `bb.utils.contains(var, items, a, b, d)`, `bb.utils.contains_any(...)` and
///   `oe.utils.conditional(var, value, a, b, d)` with five positional arguments: `a` or `b`
///   (BitBake 2.18 `lib/bb/utils.py`, OE-core `lib/oe/utils.py`: every path returns
///   `truevalue` or `falsevalue`);
/// - `oe.utils.ifelse(c, a, b)` with three positional arguments: `a` or `b`.
///
/// An expression that evaluates is its one value.
pub fn candidates(e: &Expr, env: &mut dyn Env) -> Option<Vec<String>> {
    let mut out = Vec::new();
    node_candidates(&e.0, env, &mut out, 0)?;
    Some(out)
}

fn node_candidates(n: &Node, env: &mut dyn Env, out: &mut Vec<String>, depth: usize) -> Option<()> {
    if depth > MAX_NESTING {
        return None;
    }
    if let Ok(v) = eval_node(n, env) {
        let t = to_text(&v).ok()?;
        if !out.contains(&t) {
            out.push(t);
        }
        return (out.len() <= MAX_CANDIDATES).then_some(());
    }
    match n {
        Node::Index(base, _) => {
            let Node::List(items) = &**base else {
                return None;
            };
            for i in items {
                node_candidates(i, env, out, depth + 1)?;
            }
            Some(())
        }
        Node::IfElse { body, orelse, .. } => {
            node_candidates(body, env, out, depth + 1)?;
            node_candidates(orelse, env, out, depth + 1)
        }
        Node::Call { func, args, kwargs }
            if matches!(
                func,
                Func::BbContains | Func::BbContainsAny | Func::OeConditional
            ) && args.len() == 5
                && kwargs.is_empty() =>
        {
            node_candidates(&args[2], env, out, depth + 1)?;
            node_candidates(&args[3], env, out, depth + 1)
        }
        Node::Call { func, args, kwargs }
            if *func == Func::OeIfelse && args.len() == 3 && kwargs.is_empty() =>
        {
            node_candidates(&args[1], env, out, depth + 1)?;
            node_candidates(&args[2], env, out, depth + 1)
        }
        _ => None,
    }
}

pub(super) fn eval_node(n: &Node, env: &mut dyn Env) -> Result<PyVal, Stop> {
    match n {
        Node::Lit(v) => Ok(v.clone()),
        Node::Host(h) => env.host(*h).map(PyVal::Str),
        Node::List(items) => Ok(PyVal::List(
            items
                .iter()
                .map(|i| eval_node(i, env))
                .collect::<Result<_, _>>()?,
        )),
        Node::Add(a, b) => {
            let (a, b) = (eval_node(a, env)?, eval_node(b, env)?);
            add(a, b)
        }
        Node::Sub(a, b) => match (eval_node(a, env)?, eval_node(b, env)?) {
            (PyVal::Int(x), PyVal::Int(y)) => x
                .checked_sub(y)
                .map(PyVal::Int)
                .ok_or_else(|| unsupported("an integer too large")),
            _ => Err(unsupported("subtraction of something other than integers")),
        },
        Node::Name(n) => env
            .local(n)
            .ok_or_else(|| unsupported(format!("the name `{n}`"))),
        Node::Unsupported(w) => Err(unsupported(w.clone())),
        Node::IsNone(a, not) => Ok(PyVal::Bool((eval_node(a, env)? == PyVal::None) != *not)),
        Node::Reversed(a) => match eval_node(a, env)? {
            PyVal::List(mut i) => {
                i.reverse();
                Ok(PyVal::List(i))
            }
            PyVal::Str(s) => Ok(PyVal::Str(s.chars().rev().collect())),
            other => Err(unsupported(format!("a slice of {}", other.type_name()))),
        },
        Node::Formatted(parts) => {
            let mut out = String::new();
            for p in parts {
                out.push_str(&to_text(&eval_node(p, env)?)?);
            }
            sized(PyVal::Str(out))
        }
        Node::Comp {
            elt,
            target,
            iter,
            conds,
        } => {
            let all = items(eval_node(iter, env)?)?;
            let mut out = Vec::new();
            let mut total = 0;
            let mut inner = Frame::inner(env);
            'items: for v in all {
                inner.step()?;
                inner.set(target, v)?;
                for c in conds {
                    if !eval_node(c, &mut inner)?.truthy()? {
                        continue 'items;
                    }
                }
                let v = eval_node(elt, &mut inner)?;
                total += size(&v);
                if total > MAX_TEXT {
                    return Err(unsupported("a value too large"));
                }
                out.push(v);
            }
            Ok(PyVal::List(out))
        }
        Node::UserCall { name, args, kwargs } => user_call(name, args, kwargs, env),
        Node::Not(a) => Ok(PyVal::Bool(!eval_node(a, env)?.truthy()?)),
        Node::And(a, b) => {
            let l = eval_node(a, env)?;
            if l.truthy()? {
                eval_node(b, env)
            } else {
                Ok(l)
            }
        }
        Node::Or(a, b) => {
            let l = eval_node(a, env)?;
            if l.truthy()? {
                Ok(l)
            } else {
                eval_node(b, env)
            }
        }
        Node::Cmp(op, a, b) => {
            let (a, b) = (eval_node(a, env)?, eval_node(b, env)?);
            let r = match op {
                CmpOp::In | CmpOp::NotIn if b == PyVal::Included => {
                    env.included(want_str(&a, "the text looked for")?)? == (*op == CmpOp::In)
                }
                CmpOp::Eq => py_eq(&a, &b)?,
                CmpOp::Ne => !py_eq(&a, &b)?,
                CmpOp::In => py_in(&a, &b)?,
                CmpOp::NotIn => !py_in(&a, &b)?,
                CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => {
                    let o = int_order(&a, &b)?;
                    match op {
                        CmpOp::Lt => o.is_lt(),
                        CmpOp::Le => o.is_le(),
                        CmpOp::Gt => o.is_gt(),
                        _ => o.is_ge(),
                    }
                }
            };
            Ok(PyVal::Bool(r))
        }
        Node::IfElse { body, cond, orelse } => {
            if eval_node(cond, env)?.truthy()? {
                eval_node(body, env)
            } else {
                eval_node(orelse, env)
            }
        }
        Node::Tuple(items) => Ok(PyVal::Tuple(
            items
                .iter()
                .map(|i| eval_node(i, env))
                .collect::<Result<_, _>>()?,
        )),
        Node::Format(fmt, args) => {
            let fmt = eval_node(fmt, env)?;
            let PyVal::Str(fmt) = fmt else {
                return Err(unsupported(format!("`%` on {}", fmt.type_name())));
            };
            let args: Vec<PyVal> = match eval_node(args, env)? {
                PyVal::Tuple(items) => items,
                other => vec![other],
            };
            if args.iter().any(|a| {
                matches!(
                    a,
                    PyVal::List(_) | PyVal::Tuple(_) | PyVal::D | PyVal::Included
                )
            }) {
                return Err(unsupported("`%` with a list or d"));
            }
            sized(PyVal::Str(percent_format(&fmt, &args)?))
        }
        Node::Index(base, idx) => {
            let (base, idx) = (eval_node(base, env)?, eval_node(idx, env)?);
            let items = match base {
                PyVal::List(i) | PyVal::Tuple(i) => i,
                PyVal::Str(s) => s.chars().map(|c| PyVal::Str(c.to_string())).collect(),
                other => {
                    return Err(unsupported(format!("a subscript of {}", other.type_name())));
                }
            };
            let i = match idx {
                PyVal::Int(i) => i,
                PyVal::Bool(b) => i128::from(b),
                other => {
                    return Err(unsupported(format!("a {} index", other.type_name())));
                }
            };
            let len = items.len() as i128;
            let k = if i < 0 { i + len } else { i };
            if k < 0 || k >= len {
                return Err(unsupported("an IndexError"));
            }
            Ok(items[k as usize].clone())
        }
        Node::Slice(base, lo, hi) => {
            let base = eval_node(base, env)?;
            let mut bound = |b: &Option<Box<Node>>| -> Result<Option<i128>, Stop> {
                match b {
                    None => Ok(None),
                    Some(n) => match eval_node(n, env)? {
                        PyVal::None => Ok(None),
                        PyVal::Int(i) => Ok(Some(i)),
                        PyVal::Bool(b) => Ok(Some(i128::from(b))),
                        other => Err(unsupported(format!(
                            "a slice bound of {} (a TypeError)",
                            other.type_name()
                        ))),
                    },
                }
            };
            let (lo, hi) = (bound(lo)?, bound(hi)?);
            match base {
                PyVal::List(items) => {
                    let (a, b) = slice_range(items.len(), lo, hi);
                    Ok(PyVal::List(items[a..b].to_vec()))
                }
                PyVal::Tuple(items) => {
                    let (a, b) = slice_range(items.len(), lo, hi);
                    Ok(PyVal::Tuple(items[a..b].to_vec()))
                }
                PyVal::Str(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    let (a, b) = slice_range(chars.len(), lo, hi);
                    Ok(PyVal::Str(chars[a..b].iter().collect()))
                }
                other => Err(unsupported(format!("a slice of {}", other.type_name()))),
            }
        }
        Node::Method { recv, method, args } => {
            let recv = eval_node(recv, env)?;
            let args: Vec<PyVal> = args
                .iter()
                .map(|a| eval_node(a, env))
                .collect::<Result<_, _>>()?;
            string_method(recv, *method, args)
        }
        Node::Call {
            func: Func::Class(f),
            args,
            kwargs,
        } if env.class_fn(*f).is_err() => {
            // Another definition than the known one: that one runs.
            let Err(why) = env.class_fn(*f) else {
                return Err(unsupported(format!("the name `{}`", f.name())));
            };
            if env.class_def(f.name()).is_err() {
                return Err(why);
            }
            user_call(f.name(), args, kwargs, env)
        }
        Node::Call {
            func: Func::PathJoin,
            args,
            kwargs,
        } => {
            let mut out: Option<String> = None;
            for a in args {
                let a = eval_node(a, env)?;
                let a = want_str(&a, "an argument of os.path.join()")?;
                out = Some(match out {
                    None => a.to_string(),
                    Some(o) => path_join(&o, a),
                });
            }
            match out {
                Some(o) if kwargs.is_empty() => Ok(PyVal::Str(o)),
                _ => Err(unsupported("the arguments of os.path.join()")),
            }
        }
        Node::Call { func, args, kwargs } => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval_node(a, env)?);
            }
            let mut kvals = Vec::with_capacity(kwargs.len());
            for (k, a) in kwargs {
                kvals.push((k.clone(), eval_node(a, env)?));
            }
            let bound = bind(*func, vals, kvals)?;
            call(*func, bound, env)
        }
    }
}

fn user_call(
    name: &str,
    args: &[Node],
    kwargs: &[(String, Node)],
    env: &mut dyn Env,
) -> Result<PyVal, Stop> {
    let def = env.class_def(name)?;
    let args = args
        .iter()
        .map(|a| eval_node(a, env))
        .collect::<Result<_, _>>()?;
    let kwargs = kwargs
        .iter()
        .map(|(k, a)| Ok((k.clone(), eval_node(a, env)?)))
        .collect::<Result<_, Stop>>()?;
    def.call(args, kwargs, env)
}

/// The index range python's `seq[lo:hi]` (step 1) takes from a sequence of `len` items: a
/// missing bound is the start / the end, a negative one counts from the end, and both are
/// clamped to `0..=len` (CPython `PySlice_AdjustIndices`); an empty range when `lo >= hi`.
fn slice_range(len: usize, lo: Option<i128>, hi: Option<i128>) -> (usize, usize) {
    let n = len as i128;
    let adjust = |b: i128| {
        let b = if b < 0 { b + n } else { b };
        b.clamp(0, n) as usize
    };
    let a = lo.map_or(0, adjust);
    let b = hi.map_or(len, adjust);
    (a, b.max(a))
}

/// `fmt % args` (python's printf-style formatting) for the conversions `%s` (`str()`), `%d`
/// of an integer or a boolean, and `%%`; any other conversion, flag, width or mapping key is
/// not reproduced. The number of arguments must match, as python requires.
fn percent_format(fmt: &str, args: &[PyVal]) -> Result<String, Stop> {
    let mut out = String::with_capacity(fmt.len());
    let mut it = fmt.chars();
    let mut next = args.iter();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('%') => out.push('%'),
            Some('s') => {
                let a = next
                    .next()
                    .ok_or_else(|| unsupported("not enough arguments for `%`"))?;
                out.push_str(&to_text(a)?);
            }
            Some('d') => match next.next() {
                Some(PyVal::Int(i)) => out.push_str(&i.to_string()),
                Some(PyVal::Bool(b)) => out.push_str(if *b { "1" } else { "0" }),
                _ => return Err(unsupported("`%d` of something other than an integer")),
            },
            _ => return Err(unsupported("a `%` conversion outside `%s`, `%d`, `%%`")),
        }
    }
    if next.next().is_some() {
        return Err(unsupported("not all arguments converted by `%`"));
    }
    Ok(out)
}

/// Python's binding of positional and keyword arguments to `func`'s parameters.
fn bind(func: Func, args: Vec<PyVal>, kwargs: Vec<(String, PyVal)>) -> Result<Vec<PyVal>, Stop> {
    let params = func.params();
    if args.len() > params.len() {
        return Err(unsupported(format!(
            "too many arguments to {}",
            func.name()
        )));
    }
    let mut out: Vec<Option<PyVal>> = vec![None; params.len()];
    for (i, a) in args.into_iter().enumerate() {
        out[i] = Some(a);
    }
    for (k, v) in kwargs {
        let Some(i) = params.iter().position(|(n, _)| *n == k) else {
            return Err(unsupported(format!(
                "the keyword argument `{k}` of {}",
                func.name()
            )));
        };
        if out[i].is_some() {
            return Err(unsupported("an argument given twice"));
        }
        out[i] = Some(v);
    }
    out.into_iter()
        .zip(params)
        .map(|(v, (n, dflt))| match (v, dflt) {
            (Some(v), _) => {
                if *n == "d" && v != PyVal::D {
                    return Err(unsupported("a datastore other than d"));
                }
                if *n != "d" && v == PyVal::D {
                    return Err(unsupported("d passed where a value is expected"));
                }
                Ok(v)
            }
            (None, Some(dv)) => Ok(dv.value()),
            (None, None) => Err(unsupported(format!(
                "a missing argument `{n}` to {}",
                func.name()
            ))),
        })
        .collect()
}

fn want_str<'a>(v: &'a PyVal, what: &str) -> Result<&'a str, Stop> {
    match v {
        PyVal::Str(s) => Ok(s),
        other => Err(unsupported(format!("{what} is {}", other.type_name()))),
    }
}

/// `str.split()`: runs of python whitespace.
pub fn py_split_ws(s: &str) -> Vec<String> {
    s.split(py_space)
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// `set(checkvalues)` as `bb.utils.contains` builds it: a string is split on whitespace,
/// anything else iterated (here: a list). The elements, without duplicates.
fn check_set(v: &PyVal) -> Result<Vec<PyVal>, Stop> {
    let mut out: Vec<PyVal> = Vec::new();
    let items: Vec<PyVal> = match v {
        PyVal::Str(s) => py_split_ws(s).into_iter().map(PyVal::Str).collect(),
        PyVal::List(l) | PyVal::Tuple(l) => l.clone(),
        other => {
            return Err(unsupported(format!("set() of {}", other.type_name())));
        }
    };
    for i in items {
        if matches!(
            i,
            PyVal::List(_) | PyVal::Tuple(_) | PyVal::D | PyVal::Included
        ) {
            return Err(unsupported("an unhashable set element"));
        }
        if !out.iter().any(|o| py_eq(o, &i).unwrap_or(false)) {
            out.push(i);
        }
    }
    Ok(out)
}

/// Python `==`.
fn py_eq(a: &PyVal, b: &PyVal) -> Result<bool, Stop> {
    Ok(match (a, b) {
        (PyVal::D, _) | (_, PyVal::D) => return Err(unsupported("a comparison with d")),
        (PyVal::Included, _) | (_, PyVal::Included) => return Err(included_unknown()),
        (PyVal::None, PyVal::None) => true,
        (PyVal::Str(x), PyVal::Str(y)) => x == y,
        (PyVal::Bool(x), PyVal::Bool(y)) => x == y,
        (PyVal::Int(x), PyVal::Int(y)) => x == y,
        (PyVal::Bool(x), PyVal::Int(y)) | (PyVal::Int(y), PyVal::Bool(x)) => i128::from(*x) == *y,
        (PyVal::List(x), PyVal::List(y)) | (PyVal::Tuple(x), PyVal::Tuple(y)) => {
            if x.len() != y.len() {
                return Ok(false);
            }
            for (p, q) in x.iter().zip(y) {
                if !py_eq(p, q)? {
                    return Ok(false);
                }
            }
            true
        }
        _ => false,
    })
}

/// The order of two integers (booleans count as 0 and 1) for `<`, `<=`, `>`, `>=`; other
/// operand types are not reproduced.
fn int_order(a: &PyVal, b: &PyVal) -> Result<Ordering, Stop> {
    let n = |v: &PyVal| match v {
        PyVal::Int(i) => Ok(*i),
        PyVal::Bool(b) => Ok(i128::from(*b)),
        other => Err(unsupported(format!(
            "an order comparison of {}",
            other.type_name()
        ))),
    };
    Ok(n(a)?.cmp(&n(b)?))
}

/// Python `a in b`.
fn py_in(a: &PyVal, b: &PyVal) -> Result<bool, Stop> {
    match b {
        PyVal::Str(hay) => match a {
            PyVal::Str(needle) => Ok(hay.contains(needle.as_str())),
            other => Err(unsupported(format!("{} in str", other.type_name()))),
        },
        PyVal::List(items) | PyVal::Tuple(items) => {
            for i in items {
                if py_eq(a, i)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        other => Err(unsupported(format!("`in` {}", other.type_name()))),
    }
}

fn string_method(recv: PyVal, m: Method, args: Vec<PyVal>) -> Result<PyVal, Stop> {
    let PyVal::Str(s) = recv else {
        return Err(unsupported(format!(
            "a string method on {} (an AttributeError)",
            recv.type_name()
        )));
    };
    let nargs = |n: std::ops::RangeInclusive<usize>| -> Result<(), Stop> {
        if n.contains(&args.len()) {
            Ok(())
        } else {
            Err(unsupported("a string method with other arguments"))
        }
    };
    match m {
        Method::Split | Method::Rsplit if args.len() == 2 => {
            let sep = want_str(&args[0], "the separator")?;
            let PyVal::Int(max) = args[1] else {
                return Err(unsupported("split() with that limit"));
            };
            let Ok(max) = usize::try_from(max) else {
                return Err(unsupported("split() with a negative limit"));
            };
            if sep.is_empty() {
                return Err(unsupported("split() with that separator"));
            }
            let mut parts: Vec<&str> = if m == Method::Split {
                s.splitn(max + 1, sep).collect()
            } else {
                s.rsplitn(max + 1, sep).collect()
            };
            if m == Method::Rsplit {
                parts.reverse();
            }
            Ok(PyVal::List(
                parts
                    .into_iter()
                    .map(|p| PyVal::Str(p.to_string()))
                    .collect(),
            ))
        }
        Method::Split | Method::Rsplit => {
            nargs(0..=1)?;
            match args.first() {
                None | Some(PyVal::None) => Ok(PyVal::List(
                    py_split_ws(&s).into_iter().map(PyVal::Str).collect(),
                )),
                Some(PyVal::Str(sep)) if !sep.is_empty() => Ok(PyVal::List(
                    s.split(sep.as_str())
                        .map(|p| PyVal::Str(p.to_string()))
                        .collect(),
                )),
                Some(_) => Err(unsupported("split() with that separator")),
            }
        }
        Method::Strip | Method::Lstrip | Method::Rstrip => {
            nargs(0..=1)?;
            let trim = |f: &dyn Fn(char) -> bool| {
                let t = match m {
                    Method::Lstrip => s.trim_start_matches(f),
                    Method::Rstrip => s.trim_end_matches(f),
                    _ => s.trim_matches(f),
                };
                PyVal::Str(t.to_string())
            };
            match args.first() {
                None | Some(PyVal::None) => Ok(trim(&py_space)),
                Some(PyVal::Str(chars)) => {
                    let set: Vec<char> = chars.chars().collect();
                    Ok(trim(&|c| set.contains(&c)))
                }
                Some(_) => Err(unsupported("strip() with that argument")),
            }
        }
        Method::Replace => {
            nargs(2..=2)?;
            let old = want_str(&args[0], "the first argument of replace()")?;
            let new = want_str(&args[1], "the second argument of replace()")?;
            if s.matches(old).count().saturating_mul(new.len()) > MAX_TEXT {
                return Err(unsupported("a value too large"));
            }
            sized(PyVal::Str(s.replace(old, new)))
        }
        Method::Startswith | Method::Endswith => {
            nargs(1..=1)?;
            let any: &[PyVal] = match &args[0] {
                PyVal::Tuple(t) => t,
                one => std::slice::from_ref(one),
            };
            let mut found = false;
            for x in any {
                let x = want_str(x, "the argument of startswith() / endswith()")?;
                found |= if m == Method::Startswith {
                    s.starts_with(x)
                } else {
                    s.ends_with(x)
                };
            }
            Ok(PyVal::Bool(found))
        }
        Method::Lower | Method::Upper => {
            nargs(0..=0)?;
            if !s.is_ascii() {
                return Err(unsupported("lower() / upper() of non-ASCII text"));
            }
            Ok(PyVal::Str(if m == Method::Lower {
                s.to_ascii_lowercase()
            } else {
                s.to_ascii_uppercase()
            }))
        }
        Method::Join => {
            nargs(1..=1)?;
            let parts: Vec<String> = match &args[0] {
                PyVal::List(items) | PyVal::Tuple(items) => items
                    .iter()
                    .map(|i| want_str(i, "a joined item").map(str::to_string))
                    .collect::<Result<_, _>>()?,
                PyVal::Str(t) => t.chars().map(String::from).collect(),
                other => {
                    return Err(unsupported(format!("join() of {}", other.type_name())));
                }
            };
            if parts.len().saturating_mul(s.len()) > MAX_TEXT {
                return Err(unsupported("a value too large"));
            }
            sized(PyVal::Str(parts.join(&s)))
        }
        Method::Partition | Method::Rpartition => {
            nargs(1..=1)?;
            let sep = want_str(&args[0], "the separator")?;
            if sep.is_empty() {
                return Err(unsupported("partition() with that separator"));
            }
            let parts = match (m, s.split_once(sep), s.rsplit_once(sep)) {
                (Method::Partition, Some((a, b)), _) | (Method::Rpartition, _, Some((a, b))) => {
                    [a, sep, b]
                }
                (Method::Partition, ..) => [&s, "", ""],
                _ => ["", "", &s],
            };
            Ok(PyVal::Tuple(
                parts.iter().map(|p| PyVal::Str(p.to_string())).collect(),
            ))
        }
        Method::Find => {
            nargs(1..=1)?;
            let x = want_str(&args[0], "the argument of find()")?;
            Ok(PyVal::Int(
                s.find(x).map_or(-1, |i| s[..i].chars().count() as i128),
            ))
        }
        Method::Count => {
            nargs(1..=1)?;
            let x = want_str(&args[0], "the argument of count()")?;
            if x.is_empty() {
                return Err(unsupported("count() of an empty string"));
            }
            Ok(PyVal::Int(s.matches(x).count() as i128))
        }
        Method::Removeprefix | Method::Removesuffix => {
            nargs(1..=1)?;
            let x = want_str(&args[0], "the argument of removeprefix() / removesuffix()")?;
            let t = if m == Method::Removeprefix {
                s.strip_prefix(x)
            } else {
                s.strip_suffix(x)
            };
            Ok(PyVal::Str(t.unwrap_or(&s).to_string()))
        }
        Method::Isdigit => {
            nargs(0..=0)?;
            if !s.is_ascii() {
                return Err(unsupported("isdigit() of non-ASCII text"));
            }
            Ok(PyVal::Bool(
                !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()),
            ))
        }
        Method::Format => {
            // `{}` and `{{`, `}}` only.
            let mut out = String::new();
            let mut next = args.iter();
            let mut it = s.chars();
            while let Some(c) = it.next() {
                match c {
                    '{' => match it.next() {
                        Some('{') => out.push('{'),
                        Some('}') => {
                            let v = next
                                .next()
                                .ok_or_else(|| unsupported("not enough arguments for format()"))?;
                            out.push_str(&to_text(v)?);
                        }
                        _ => return Err(unsupported("a format() field other than `{}`")),
                    },
                    '}' => {
                        if it.next() != Some('}') {
                            return Err(unsupported("a single `}` in format()"));
                        }
                        out.push('}');
                    }
                    c => out.push(c),
                }
            }
            sized(PyVal::Str(out))
        }
    }
}

/// `d.getVar(name)` with a string name.
fn get_var(env: &mut dyn Env, name: &PyVal) -> Result<PyVal, Stop> {
    let n = want_str(name, "the variable name")?;
    if n == "BBINCLUDED" {
        return Ok(PyVal::Included);
    }
    Ok(match env.get_var(n)? {
        Some(v) => PyVal::Str(v),
        None => PyVal::None,
    })
}

/// `oe.types.boolean` (OE-core `lib/oe/types.py`).
fn oe_boolean(v: &PyVal) -> Result<bool, Stop> {
    match v {
        PyVal::None => Ok(false),
        PyVal::Bool(b) => Ok(*b),
        PyVal::Str(s) => {
            if !s.is_ascii() {
                return Err(unsupported("oe.types.boolean of non-ASCII text"));
            }
            match s.to_ascii_lowercase().as_str() {
                "yes" | "y" | "true" | "t" | "1" => Ok(true),
                "no" | "n" | "false" | "f" | "0" => Ok(false),
                _ => Err(unsupported("oe.types.boolean raises ValueError")),
            }
        }
        other => Err(unsupported(format!(
            "oe.types.boolean of {} (a TypeError)",
            other.type_name()
        ))),
    }
}

/// `float(x)` for the plain decimal forms only (`12`, `1.5`); anything else is not
/// reproduced.
fn py_float(v: &PyVal) -> Result<f64, Stop> {
    match v {
        PyVal::Int(i) if i.unsigned_abs() < (1u128 << 53) => Ok(*i as f64),
        PyVal::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        PyVal::Str(s) => {
            let (int, frac) = match s.split_once('.') {
                Some((a, b)) => (a, Some(b)),
                None => (s.as_str(), None),
            };
            let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
            if !digits(int) || frac.is_some_and(|f| !digits(f)) || s.len() > 30 {
                return Err(unsupported("float() of that text"));
            }
            s.parse::<f64>()
                .map_err(|_| unsupported("float() of that text"))
        }
        other => Err(unsupported(format!("float() of {}", other.type_name()))),
    }
}

fn call(func: Func, a: Vec<PyVal>, env: &mut dyn Env) -> Result<PyVal, Stop> {
    match func {
        Func::BbContains | Func::BbContainsAny => {
            let val = get_var(env, &a[0])?;
            contains(func == Func::BbContains, &val, &a[1], &a[2], &a[3])
        }
        Func::OeAllDistroFeatures | Func::OeAnyDistroFeatures => {
            let val = get_var(env, &PyVal::Str("DISTRO_FEATURES".into()))?;
            contains(func == Func::OeAllDistroFeatures, &val, &a[1], &a[2], &a[3])
        }
        Func::BbFilter => {
            // `filter_string(d.getVar(variable), checkvalues)`.
            let val = get_var(env, &a[0])?;
            if !val.truthy()? {
                return Ok(PyVal::Str(String::new()));
            }
            let words = py_split_ws(want_str(&val, "the value")?);
            let check = check_set(&a[1])?;
            let mut hit: Vec<String> = check
                .into_iter()
                .filter_map(|c| match c {
                    PyVal::Str(s) if words.contains(&s) => Some(s),
                    _ => None,
                })
                .collect();
            hit.sort();
            Ok(PyVal::Str(hit.join(" ")))
        }
        Func::BbToBoolean => {
            let s = &a[0];
            if !s.truthy()? {
                return Ok(a[1].clone());
            }
            match s {
                PyVal::Int(i) => Ok(PyVal::Bool(*i != 0)),
                PyVal::Bool(b) => Ok(PyVal::Bool(*b)),
                PyVal::Str(t) => {
                    if !t.is_ascii() {
                        return Err(unsupported("to_boolean of non-ASCII text"));
                    }
                    match t.to_ascii_lowercase().as_str() {
                        "y" | "yes" | "1" | "true" => Ok(PyVal::Bool(true)),
                        "n" | "no" | "0" | "false" => Ok(PyVal::Bool(false)),
                        _ => Err(unsupported("to_boolean raises ValueError")),
                    }
                }
                other => Err(unsupported(format!("to_boolean of {}", other.type_name()))),
            }
        }
        Func::BbVercmpString => {
            let x = want_str(&a[0], "a version")?;
            let y = want_str(&a[1], "a version")?;
            Ok(PyVal::Int(vercmp_string(x, y)?))
        }
        Func::OeConditional => {
            let val = get_var(env, &a[0])?;
            Ok(if py_eq(&val, &a[1])? {
                a[2].clone()
            } else {
                a[3].clone()
            })
        }
        Func::OeIfelse => Ok(if a[0].truthy()? {
            a[1].clone()
        } else {
            a[2].clone()
        }),
        Func::OeLessOrEqual => {
            let val = get_var(env, &a[0])?;
            Ok(if py_float(&val)? <= py_float(&a[1])? {
                a[2].clone()
            } else {
                a[3].clone()
            })
        }
        Func::OeVersionLessOrEqual => {
            let val = get_var(env, &a[0])?;
            let x = want_str(&val, "the value")?;
            let y = want_str(&a[1], "the version")?;
            Ok(if vercmp_string(x, y)? <= 0 {
                a[2].clone()
            } else {
                a[3].clone()
            })
        }
        Func::OeBothContain => {
            let v1 = get_var(env, &a[0])?;
            let v2 = get_var(env, &a[1])?;
            let w1 = py_split_ws(want_str(&v1, "the first value")?);
            let w2 = py_split_ws(want_str(&v2, "the second value")?);
            let check = check_set(&a[2])?;
            let subset = check
                .iter()
                .all(|c| matches!(c, PyVal::Str(s) if w1.contains(s) && w2.contains(s)));
            if !subset {
                return Ok(PyVal::Str(String::new()));
            }
            match check.as_slice() {
                [] => Ok(PyVal::Str(String::new())),
                [PyVal::Str(one)] => Ok(PyVal::Str(one.clone())),
                _ => Err(unsupported(
                    "both_contain of several words (python set order)",
                )),
            }
        }
        Func::OePruneSuffix => {
            let mut var: Vec<char> = want_str(&a[0], "the name")?.chars().collect();
            let suffixes: Vec<PyVal> = match &a[1] {
                PyVal::List(l) => l.clone(),
                PyVal::Str(s) => s.chars().map(|c| PyVal::Str(c.to_string())).collect(),
                other => {
                    return Err(unsupported(format!(
                        "prune_suffix suffixes of {}",
                        other.type_name()
                    )));
                }
            };
            for suf in &suffixes {
                if !suf.truthy()? {
                    continue;
                }
                let suf: Vec<char> = want_str(suf, "a suffix")?.chars().collect();
                if var.ends_with(&suf) {
                    var.truncate(var.len() - suf.len());
                }
            }
            let prefix = get_var(env, &PyVal::Str("MLPREFIX".into()))?;
            if prefix.truthy()? {
                let p: Vec<char> = want_str(&prefix, "MLPREFIX")?.chars().collect();
                if var.starts_with(&p) {
                    var.drain(..p.len());
                }
            }
            Ok(PyVal::Str(var.into_iter().collect()))
        }
        Func::OeVartrue => {
            let val = get_var(env, &a[0])?;
            Ok(if oe_boolean(&val)? {
                a[1].clone()
            } else {
                a[2].clone()
            })
        }
        Func::OeSetDifference => set_difference(env, &a[0], &a[1]),
        Func::OeFilterDefaultFeatures => {
            let n = want_str(&a[0], "the variable name")?;
            set_difference(
                env,
                &PyVal::Str(format!("{n}_DEFAULTS")),
                &PyVal::Str(format!("{n}_OPTED_OUT")),
            )
        }
        Func::OeClassFilterFeatures => {
            // `features = set(d.getVar(features_var).split())`; `filtered =
            // set(bb.utils.filter_string(defaults, d.getVar(filter_var)).split())`;
            // `" ".join(sorted(features | filtered))`.
            let fv = get_var(env, &a[1])?;
            let mut words = py_split_ws(want_str(&fv, "the features value")?);
            let defaults = want_str(&a[0], "the defaults")?;
            if !defaults.is_empty() {
                // `filter_string(val, checkvalues)`: `set(checkvalues)` of `None` raises.
                let check = get_var(env, &a[2])?;
                let check = py_split_ws(want_str(&check, "the filter value")?);
                words.extend(
                    py_split_ws(defaults)
                        .into_iter()
                        .filter(|w| check.contains(w)),
                );
            }
            words.sort();
            words.dedup();
            Ok(PyVal::Str(words.join(" ")))
        }
        Func::DGetVar => {
            if !a[1].truthy()? {
                return Err(unsupported("d.getVar with expand=False"));
            }
            get_var(env, &a[0])
        }
        Func::DGetVarFlag => {
            if !a[2].truthy()? {
                return Err(unsupported("d.getVarFlag with expand=False"));
            }
            let n = want_str(&a[0], "the variable name")?;
            let f = want_str(&a[1], "the flag name")?;
            if f.starts_with('_') {
                return Err(unsupported("an internal flag"));
            }
            Ok(match env.get_var_flag(n, f)? {
                Some(v) => PyVal::Str(v),
                None => PyVal::None,
            })
        }
        Func::DExpand => {
            let s = want_str(&a[0], "the text")?;
            Ok(PyVal::Str(env.expand(s)?))
        }
        Func::Bool => Ok(PyVal::Bool(a[0].truthy()?)),
        Func::Int => match &a[0] {
            PyVal::Int(i) => Ok(PyVal::Int(*i)),
            PyVal::Bool(b) => Ok(PyVal::Int(i128::from(*b))),
            // Python also takes surrounding whitespace, `_` between digits and non-ASCII
            // digits; only the plain form is reproduced.
            PyVal::Str(t) => {
                let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
                if digits.is_empty()
                    || digits.len() > 30
                    || !digits.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(unsupported("int() of that text"));
                }
                t.parse::<i128>()
                    .map(PyVal::Int)
                    .map_err(|_| unsupported("int() of that text"))
            }
            other => Err(unsupported(format!("int() of {}", other.type_name()))),
        },
        Func::Class(f) => {
            env.class_fn(f)?;
            class_call(f, &a, env)
        }
        Func::Len => match &a[0] {
            PyVal::Str(s) => Ok(PyVal::Int(s.chars().count() as i128)),
            PyVal::List(l) | PyVal::Tuple(l) => Ok(PyVal::Int(l.len() as i128)),
            other => Err(unsupported(format!("len() of {}", other.type_name()))),
        },
        Func::Str => to_text(&a[0]).map(PyVal::Str),
        Func::Any | Func::All => {
            for v in items(a[0].clone())? {
                if v.truthy()? == (func == Func::Any) {
                    return Ok(PyVal::Bool(func == Func::Any));
                }
            }
            Ok(PyVal::Bool(func == Func::All))
        }
        Func::List => items(a[0].clone()).map(PyVal::List),
        Func::Sorted => {
            let mut v = items(a[0].clone())?
                .iter()
                .map(|i| want_str(i, "an item sorted").map(str::to_string))
                .collect::<Result<Vec<_>, _>>()?;
            v.sort();
            Ok(PyVal::List(v.into_iter().map(PyVal::Str).collect()))
        }
        Func::InheritsClass => {
            let klass = want_str(&a[0], "the class")?;
            // A path or a class file's name is compared otherwise (`bb.data.inherits_class`).
            if klass.is_empty() || klass.contains(['/', '.', '$']) {
                return Err(unsupported("bb.data.inherits_class of that name"));
            }
            inherits(env, klass).map(PyVal::Bool)
        }
        Func::PathJoin => Err(unsupported("the arguments of os.path.join()")),
        Func::PathIsabs => Ok(PyVal::Bool(want_str(&a[0], "a path")?.starts_with('/'))),
        Func::PathBasename => {
            let p = want_str(&a[0], "a path")?;
            Ok(PyVal::Str(p.rsplit('/').next().unwrap_or(p).to_string()))
        }
        Func::PathDirname => {
            let p = want_str(&a[0], "a path")?;
            let head = p.rfind('/').map_or("", |i| &p[..=i]);
            let cut = head.trim_end_matches('/');
            // `posixpath.dirname`: the slashes stay when there is nothing else.
            Ok(PyVal::Str(if cut.is_empty() { head } else { cut }.into()))
        }
        Func::PathNormpath => Ok(PyVal::Str(path_normpath(want_str(&a[0], "a path")?))),
        Func::ReSub => re_sub(&a),
    }
}

/// `d.getVar(name)` as a python truth value.
fn var_truthy(env: &mut dyn Env, name: &str) -> Result<bool, Stop> {
    get_var(env, &PyVal::Str(name.into()))?.truthy()
}

/// `oe.utils.inherits(d, klass)` with one class: `bb.data.inherits_class(klass, d)`.
fn inherits(env: &mut dyn Env, klass: &str) -> Result<bool, Stop> {
    env.inherits_class(klass)
}

/// `posixpath.join(a, b)`: `b` when it is absolute, else `a` and `b` with one `/` between
/// them unless `a` is empty or ends with `/`.
fn path_join(a: &str, b: &str) -> String {
    if b.starts_with('/') {
        b.to_string()
    } else if a.is_empty() || a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// `posixpath.normpath`.
fn path_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    // Two leading slashes stay two, three or more are one.
    let slashes = if path.starts_with("//") && !path.starts_with("///") {
        "//"
    } else if path.starts_with('/') {
        "/"
    } else {
        ""
    };
    let mut out: Vec<&str> = Vec::new();
    for c in path.split('/').filter(|c| !c.is_empty() && *c != ".") {
        if c != ".." || (slashes.is_empty() && out.is_empty()) || out.last() == Some(&"..") {
            out.push(c);
        } else {
            out.pop();
        }
    }
    let p = format!("{slashes}{}", out.join("/"));
    if p.is_empty() { ".".into() } else { p }
}

/// `re.sub(pattern, repl, string)` where python's `re` and Rust's `regex` agree: printable ASCII
/// text, a replacement without backslashes, and a pattern of literals, classes, groups,
/// alternatives and repetitions that cannot match the empty string.
fn re_sub(a: &[PyVal]) -> Result<PyVal, Stop> {
    let no = || unsupported("re.sub() outside the subset");
    let (p, repl, s) = (
        want_str(&a[0], "the pattern")?,
        want_str(&a[1], "the replacement")?,
        want_str(&a[2], "the string")?,
    );
    let plain = |t: &str| t.chars().all(|c| (' '..='~').contains(&c) || c == '\t');
    if !plain(p) || !plain(s) || repl.contains('\\') {
        return Err(no());
    }
    let mut c = p.chars().peekable();
    let mut class = false;
    while let Some(x) = c.next() {
        match x {
            '\\' => match c.next() {
                Some('d' | 'D' | 'w' | 'W' | 's' | 'S') => {}
                Some(e) if e.is_ascii_punctuation() => {}
                _ => return Err(no()),
            },
            ']' if class => class = false,
            // Rust nests classes and has operators in them.
            '[' | '&' | '~' | '|' if class => return Err(no()),
            '-' if class && c.peek() == Some(&'-') => return Err(no()),
            '[' => {
                class = true;
                if c.peek() == Some(&'^') {
                    c.next();
                }
                if c.peek() == Some(&']') {
                    return Err(no());
                }
            }
            // `(?...)`, and `x*+`, which python has since 3.11.
            '(' if c.peek() == Some(&'?') => return Err(no()),
            '*' | '+' | '?' | '}' if !class && c.peek() == Some(&'+') => return Err(no()),
            '{' | '^' | '$' if !class => return Err(no()),
            _ => {}
        }
    }
    let re = regex::Regex::new(p).map_err(|_| no())?;
    if re.is_match("") {
        return Err(no());
    }
    if re.find_iter(s).count().saturating_mul(repl.len()) > MAX_TEXT {
        return Err(unsupported("a value too large"));
    }
    sized(PyVal::Str(
        re.replace_all(s, regex::NoExpand(repl)).into_owned(),
    ))
}

/// The architecture argument of `map_kernel_arch` / `map_uboot_arch`: a string without a
/// newline (where python's `.` and `$` would read it otherwise).
fn arch_arg(v: &PyVal) -> Result<&str, Stop> {
    let a = want_str(v, "the architecture")?;
    if a.contains('\n') {
        return Err(unsupported("an architecture holding a newline"));
    }
    Ok(a)
}

/// The class functions of [`super::classfn`], each as its verified definition runs (the
/// definitions are quoted there): the same reads in the same order, so a read that is not
/// certain stops the evaluation where python would have needed it.
fn class_call(f: ClassFn, a: &[PyVal], env: &mut dyn Env) -> Result<PyVal, Stop> {
    let s = |t: &str| Ok(PyVal::Str(t.to_string()));
    match f {
        ClassFn::BaseSetFilespath => {
            let PyVal::List(path) = &a[0] else {
                return Err(unsupported(format!(
                    "base_set_filespath of a path that is {}",
                    a[0].type_name()
                )));
            };
            let mut path: Vec<String> = path
                .iter()
                .map(|p| want_str(p, "a path element").map(str::to_string))
                .collect::<Result<_, _>>()?;
            let extra = match get_var(env, &PyVal::Str("FILESEXTRAPATHS".into()))? {
                PyVal::Str(t) => t,
                _ => String::new(),
            };
            let extra = extra.replace("__default:", "");
            if !extra.is_empty() {
                let mut p: Vec<String> = extra.split(':').map(str::to_string).collect();
                p.extend(path);
                path = p;
            }
            let ov = match get_var(env, &PyVal::Str("FILESOVERRIDES".into()))? {
                PyVal::Str(t) => t,
                _ => String::new(),
            };
            let overrides = format!(":{ov}");
            let mut out: Vec<String> = Vec::new();
            for o in overrides.split(':').rev() {
                for p in path.iter().filter(|p| !p.is_empty()) {
                    out.push(path_join(p, o));
                }
            }
            Ok(PyVal::Str(out.join(":")))
        }
        ClassFn::GetAutotoolsDep => {
            if var_truthy(env, "INHIBIT_AUTOTOOLS_DEPS")? {
                return s("");
            }
            let pn = get_var(env, &PyVal::Str("PN".into()))?;
            let PyVal::Str(pn) = pn else {
                // `None in [...]` is false, then `None.endswith` raises.
                return Err(unsupported(
                    "get_autotools_dep with PN unset (an AttributeError)",
                ));
            };
            if pn == "autoconf-native" || pn == "automake-native" {
                return s("");
            }
            let mut deps = String::from("autoconf-native automake-native ");
            if pn != "libtool" && pn != "libtool-native" && !pn.ends_with("libtool-cross") {
                deps.push_str("libtool-native ");
                if !inherits(env, "native")?
                    && !inherits(env, "nativesdk")?
                    && !inherits(env, "cross")?
                    && !var_truthy(env, "INHIBIT_DEFAULT_DEPS")?
                {
                    deps.push_str("libtool-cross ");
                }
            }
            Ok(PyVal::Str(deps))
        }
        ClassFn::GetBaseDep => {
            // `d.getVar('INHIBIT_DEFAULT_DEPS', False)`: the unexpanded value. Unset when the
            // expanded one is unset, and not empty when the expanded one is not (expansion
            // and `:remove` only act on a value that is there); an empty expanded value says
            // nothing about the unexpanded text, so that case is not evaluated.
            match get_var(env, &PyVal::Str("INHIBIT_DEFAULT_DEPS".into()))? {
                PyVal::Str(t) if t.is_empty() => Err(unsupported(
                    "get_base_dep reads the unexpanded INHIBIT_DEFAULT_DEPS, whose expanded value is empty",
                )),
                PyVal::Str(_) => s(""),
                _ => s("${BASE_DEFAULT_DEPS}"),
            }
        }
        ClassFn::GettextDependencies => {
            if var_truthy(env, "INHIBIT_DEFAULT_DEPS")? && !inherits(env, "cross-canadian")? {
                return s("");
            }
            let nls = get_var(env, &PyVal::Str("USE_NLS".into()))?;
            if py_eq(&nls, &PyVal::Str("no".into()))? {
                return s("gettext-minimal-native");
            }
            s("gettext-native")
        }
        ClassFn::GettextOeconf => {
            let nls = get_var(env, &PyVal::Str("USE_NLS".into()))?;
            if py_eq(&nls, &PyVal::Str("no".into()))? {
                return s("--disable-nls");
            }
            if var_truthy(env, "INHIBIT_DEFAULT_DEPS")? && !inherits(env, "cross-canadian")? {
                return s("--disable-nls");
            }
            s("--enable-nls")
        }
        ClassFn::MapKernelArch => {
            let valid = get_var(env, &PyVal::Str("valid_archs".into()))?;
            let valid = py_split_ws(want_str(&valid, "valid_archs")?);
            let a = arch_arg(&a[0])?;
            let c: Vec<char> = a.chars().collect();
            let opt = |s: &str, p: &str| s.strip_prefix(p).unwrap_or(s).to_string();
            // `(i.86|athlon|x86.64)$` and the other patterns, as `re.match` reads them
            // (anchored at the start; `$` at the end, `a` holding no newline).
            let x86 = (c.len() == 4 && c[0] == 'i' && c[2] == '8' && c[3] == '6')
                || a == "athlon"
                || (c.len() == 6 && a.starts_with("x86") && c[4] == '6' && c[5] == '4');
            let mips = a.strip_prefix("mips").is_some_and(|r| {
                let r = opt(r, "isa");
                let r = if r.starts_with("32") || r.starts_with("64") {
                    r[2..].to_string()
                } else {
                    r
                };
                opt(&opt(&r, "r6"), "el").is_empty()
            });
            let riscv = a.strip_prefix("riscv").is_some_and(|r| {
                let r = if r.starts_with("32") || r.starts_with("64") {
                    &r[2..]
                } else {
                    r
                };
                r.is_empty() || r == "eb"
            });
            let out = if x86 {
                "x86"
            } else if a == "arceb" {
                "arc"
            } else if a == "armeb" {
                "arm"
            } else if ["aarch64", "aarch64_be", "aarch64_ilp32", "aarch64_be_ilp32"].contains(&a) {
                "arm64"
            } else if ["loongarch32", "loongarch64", "loongarch"].contains(&a) {
                "loongarch"
            } else if mips {
                "mips"
            } else if a.starts_with("mcf") {
                "m68k"
            } else if riscv {
                "riscv"
            } else if a.starts_with("ppc") || a.starts_with("powerpc") {
                "powerpc"
            } else if a == "sh3" || a == "sh4" {
                "sh"
            } else if a.starts_with("bfin") {
                "blackfin"
            } else if a.starts_with("microblazeeb") || a.starts_with("microblazeel") {
                "microblaze"
            } else if valid.iter().any(|v| v == a) {
                a
            } else {
                let os = get_var(env, &PyVal::Str("TARGET_OS".into()))?;
                if !want_str(&os, "TARGET_OS")?.starts_with("linux") {
                    a
                } else {
                    // `bb.error(...)`, then `None`: an error BitBake reports.
                    return Err(unsupported(
                        "map_kernel_arch reports an error for this architecture",
                    ));
                }
            };
            Ok(PyVal::Str(out.to_string()))
        }
        ClassFn::MapUbootArch => {
            let a = arch_arg(&a[0])?;
            let c: Vec<char> = a.chars().collect();
            Ok(PyVal::Str(
                if a.starts_with("ppc") || a.starts_with("powerpc") {
                    "ppc".into()
                } else if c.len() == 4 && c[0] == 'i' && c[2] == '8' && c[3] == '6' {
                    "x86".into()
                } else {
                    a.to_string()
                },
            ))
        }
        ClassFn::GnomeVerdir => {
            let v = want_str(&a[0], "the version")?;
            let parts: Vec<&str> = v.split('.').collect();
            let head = parts[..parts.len() - 1].join(".");
            Ok(PyVal::Str(if head.is_empty() {
                v.to_string()
            } else {
                head
            }))
        }
    }
}

/// `bb.utils.contains` (`all`) / `contains_any` on the value read.
fn contains(
    all: bool,
    val: &PyVal,
    checkvalues: &PyVal,
    truevalue: &PyVal,
    falsevalue: &PyVal,
) -> Result<PyVal, Stop> {
    if !val.truthy()? {
        return Ok(falsevalue.clone());
    }
    let words = py_split_ws(want_str(val, "the value")?);
    let check = check_set(checkvalues)?;
    let has = |c: &PyVal| matches!(c, PyVal::Str(s) if words.contains(s));
    let hit = if all {
        check.iter().all(has)
    } else {
        check.iter().any(has)
    };
    Ok(if hit {
        truevalue.clone()
    } else {
        falsevalue.clone()
    })
}

/// `oe.utils.set_difference` (OE-core Wrynose `lib/oe/utils.py`).
fn set_difference(env: &mut dyn Env, v1: &PyVal, v2: &PyVal) -> Result<PyVal, Stop> {
    let val1 = get_var(env, v1)?;
    if !val1.truthy()? {
        return Ok(PyVal::Str(String::new()));
    }
    let val2 = get_var(env, v2)?;
    if !val2.truthy()? {
        return Ok(val1);
    }
    let w1 = py_split_ws(want_str(&val1, "the first value")?);
    let w2 = py_split_ws(want_str(&val2, "the second value")?);
    if w2.iter().any(|w| w == "*") {
        return Ok(PyVal::Str(String::new()));
    }
    let mut out: Vec<String> = Vec::new();
    for w in w1 {
        if !w2.contains(&w) && !out.contains(&w) {
            out.push(w);
        }
    }
    out.sort();
    Ok(PyVal::Str(out.join(" ")))
}

// ---------------------------------------------------------------------------------------
// bb.utils.vercmp_string (BitBake `lib/bb/utils.py`: explode_version, split_version,
// vercmp_part, vercmp).

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    /// `(0, int)`: the digits without leading zeros (compared by length, then text).
    Num(String),
    /// `(1, letters)`.
    Alpha(String),
    /// `(-1, '~')`.
    Tilde,
    /// `(2, char)`.
    Other(char),
}

impl Part {
    fn order(&self) -> i32 {
        match self {
            Part::Tilde => -1,
            Part::Num(_) => 0,
            Part::Alpha(_) => 1,
            Part::Other(_) => 2,
        }
    }
}

fn explode_version(s: &str) -> Vec<Part> {
    let c: Vec<char> = s.chars().collect();
    let mut r = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_ascii_digit() {
            let mut j = i;
            while j < c.len() && c[j].is_ascii_digit() {
                j += 1;
            }
            let digits: String = c[i..j].iter().collect();
            let trimmed = digits.trim_start_matches('0');
            r.push(Part::Num(if trimmed.is_empty() {
                "0".into()
            } else {
                trimmed.to_string()
            }));
            i = j;
        } else if c[i].is_ascii_alphabetic() {
            let mut j = i;
            while j < c.len() && c[j].is_ascii_alphabetic() {
                j += 1;
            }
            r.push(Part::Alpha(c[i..j].iter().collect()));
            i = j;
        } else {
            r.push(if c[i] == '~' {
                Part::Tilde
            } else {
                Part::Other(c[i])
            });
            i += 1;
        }
    }
    r
}

fn cmp_num(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn vercmp_part(a: &str, b: &str) -> i128 {
    let va = explode_version(a);
    let vb = explode_version(b);
    let mut k = 0;
    loop {
        let pa = va.get(k);
        let pb = vb.get(k);
        k += 1;
        // An exhausted side is `(0, None)`.
        let (oa, ob) = (pa.map_or(0, Part::order), pb.map_or(0, Part::order));
        match (pa, pb) {
            (None, None) => return 0,
            _ if oa < ob => return -1,
            _ if oa > ob => return 1,
            (None, _) => return -1,
            (_, None) => return 1,
            (Some(x), Some(y)) => {
                let o = match (x, y) {
                    (Part::Num(p), Part::Num(q)) => cmp_num(p, q),
                    (Part::Alpha(p), Part::Alpha(q)) => p.cmp(q),
                    (Part::Other(p), Part::Other(q)) => p.cmp(q),
                    _ => Ordering::Equal,
                };
                match o {
                    Ordering::Less => return -1,
                    Ordering::Greater => return 1,
                    Ordering::Equal => {}
                }
            }
        }
    }
}

/// `split_version`: `(epoch, version, revision)`.
fn split_version(s: &str) -> Result<(i128, String, String), Stop> {
    let s = s.trim_matches(|c| c == ' ' || c == '<' || c == '>' || c == '=');
    let mut v = s.to_string();
    let mut e = 0;
    if v.contains(':') {
        let parts: Vec<&str> = s.split(':').collect();
        let ep = parts[0];
        if ep.is_empty() || ep.len() > 30 || !ep.bytes().all(|b| b.is_ascii_digit()) {
            return Err(unsupported("int() of that epoch"));
        }
        e = ep
            .parse::<i128>()
            .map_err(|_| unsupported("int() of that epoch"))?;
        v = parts.get(1).copied().unwrap_or("").to_string();
    }
    let mut r = String::new();
    if let Some((head, tail)) = v.rsplit_once('-') {
        r = tail.to_string();
        v = head.to_string();
    }
    Ok((e, v, r))
}

/// `bb.utils.vercmp_string(a, b)`. Versions with characters other than printable ASCII are
/// not reproduced (python's `\d` and `$` would differ from this scan there).
pub fn vercmp_string(a: &str, b: &str) -> Result<i128, Stop> {
    let ok = |s: &str| s.chars().all(|c| c.is_ascii() && !c.is_ascii_control());
    if !ok(a) || !ok(b) {
        return Err(unsupported(
            "a version with non-ASCII or control characters",
        ));
    }
    let (ea, va, ra) = split_version(a)?;
    let (eb, vb, rb) = split_version(b)?;
    let mut r = ea - eb;
    if r == 0 {
        r = vercmp_part(&va, &vb);
    }
    if r == 0 {
        r = vercmp_part(&ra, &rb);
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Vars {
        vars: HashMap<String, String>,
        flags: HashMap<(String, String), String>,
        uncertain: Vec<String>,
        reads: Vec<String>,
        /// The class functions whose verified definition is in force.
        defined: Vec<ClassFn>,
        /// `__inherit_cache` as class names; `None`: not certain.
        inherits: Option<Vec<String>>,
        /// `[build_host]` arch and os.
        host: (Option<String>, Option<String>),
    }

    impl Env for Vars {
        fn get_var(&mut self, name: &str) -> Result<Option<String>, Stop> {
            self.reads.push(name.to_string());
            if self.uncertain.iter().any(|u| u == name) {
                return Err(Stop::Uncertain(name.to_string()));
            }
            Ok(self.vars.get(name).cloned())
        }
        fn get_var_flag(&mut self, name: &str, flag: &str) -> Result<Option<String>, Stop> {
            Ok(self
                .flags
                .get(&(name.to_string(), flag.to_string()))
                .cloned())
        }
        fn expand(&mut self, text: &str) -> Result<String, Stop> {
            Ok(text.replace("${A}", "a"))
        }
        fn class_fn(&mut self, f: ClassFn) -> Result<(), Stop> {
            if self.defined.contains(&f) {
                Ok(())
            } else {
                Err(Stop::Unsupported(format!("{} not defined", f.name())))
            }
        }
        fn inherits_class(&mut self, klass: &str) -> Result<bool, Stop> {
            self.reads.push(format!("inherits {klass}"));
            match &self.inherits {
                Some(i) => Ok(i.iter().any(|c| c == klass)),
                None => Err(Stop::Uncertain("inherits".into())),
            }
        }
        fn host(&mut self, read: HostRead) -> Result<String, Stop> {
            match read {
                HostRead::Arch => self.host.0.clone(),
                HostRead::OsLower => self.host.1.clone(),
            }
            .ok_or_else(|| host_unknown(read))
        }
    }

    /// build-host: `os.uname()[4]` and `os.uname()[0].lower()` (OE-core `bitbake.conf`'s
    /// `BUILD_ARCH` / `BUILD_OS`) evaluate to `[build_host]` when it gives them, and stay
    /// unevaluated (uncertain, naming the key) when not. No other `os` read parses.
    #[test]
    fn host_reads_come_from_build_host_only() {
        let mut e = env(&[("TARGET_ARCH", "x86_64")]);
        for code in ["os.uname()[4]", "os.uname()[0].lower()"] {
            let r = run(code, &mut e);
            assert!(
                matches!(&r, Err(Stop::Uncertain(w)) if w.contains("give [build_host]")),
                "{code}: {r:?}"
            );
        }
        e.host = (Some("x86_64".into()), Some("linux".into()));
        assert_eq!(run("os.uname()[4]", &mut e).unwrap(), "x86_64");
        assert_eq!(run(" os.uname()[0].lower() ", &mut e).unwrap(), "linux");
        assert_eq!(
            run("os.uname()[4].replace('_', '-')", &mut e).unwrap(),
            "x86-64"
        );
        assert_eq!(
            run("os.uname()[0].lower().upper()", &mut e).unwrap(),
            "LINUX"
        );
        assert_eq!(
            run("'linux' in os.uname()[0].lower()", &mut e).unwrap(),
            "True"
        );
        // Not given by `[build_host]`, or not `os.uname()` at all: outside the subset.
        for code in [
            "os.uname()[0]",
            "os.uname()[1]",
            "os.uname()[2]",
            "os.uname()",
            "os.uname()[-1]",
            "os.uname().machine",
            "os.uname()[4:]",
            "os.getcwd()",
            "os.getuid()",
            "os.environ",
            "os",
        ] {
            let r = run(code, &mut e);
            assert!(matches!(r, Err(Stop::Unsupported(_))), "{code}: {r:?}");
        }
        // Only arch given: os stays unknown.
        e.host = (Some("aarch64".into()), None);
        assert_eq!(run("os.uname()[4]", &mut e).unwrap(), "aarch64");
        assert!(matches!(
            run("os.uname()[0].lower()", &mut e),
            Err(Stop::Uncertain(_))
        ));
    }

    fn env(pairs: &[(&str, &str)]) -> Vars {
        Vars {
            vars: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Vars::default()
        }
    }

    fn run(code: &str, e: &mut Vars) -> Result<String, Stop> {
        let x = parse(code)?;
        to_text(&eval(&x, e)?)
    }

    fn ok(code: &str, pairs: &[(&str, &str)]) -> String {
        match run(code, &mut env(pairs)) {
            Ok(s) => s,
            Err(e) => panic!("{code}: {e:?}"),
        }
    }

    fn not_evaluated(code: &str, pairs: &[(&str, &str)]) {
        assert!(run(code, &mut env(pairs)).is_err(), "{code} was evaluated");
    }

    fn cands(code: &str, e: &mut Vars) -> Option<Vec<String>> {
        candidates(&parse(code).ok()?, e)
    }

    #[test]
    fn candidates_of_expressions_that_cannot_be_evaluated() {
        let mut e = env(&[("IMAGE_FSTYPES", "wic")]);
        e.uncertain.push("SDK_OS".into());
        // OE-core image.bbclass's IMGCLASSES word: a list indexed by a boolean.
        assert_eq!(
            cands(
                r#"['', 'populate_sdk_ext']['linux' in d.getVar("SDK_OS")]"#,
                &mut e
            ),
            Some(vec!["".to_string(), "populate_sdk_ext".to_string()])
        );
        assert_eq!(
            cands("'a' if d.getVar('SDK_OS') else 'b'", &mut e),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(
            cands("bb.utils.contains('SDK_OS', 'linux', 'x', '', d)", &mut e),
            Some(vec!["x".to_string(), "".to_string()])
        );
        assert_eq!(
            cands("oe.utils.ifelse(d.getVar('SDK_OS'), 'y', 'n')", &mut e),
            Some(vec!["y".to_string(), "n".to_string()])
        );
        // Evaluable: its one value.
        assert_eq!(
            cands(
                "bb.utils.contains_any('IMAGE_FSTYPES', 'live iso', 'image-live', '', d)",
                &mut e
            ),
            Some(vec!["".to_string()])
        );
        // A result that is not a literal of the expression: not known.
        assert_eq!(cands("d.getVar('SDK_OS')", &mut e), None);
        assert_eq!(
            cands(
                "[d.getVar('SDK_OS'), 'x'][d.getVar('SDK_OS') == 'a']",
                &mut e
            ),
            None
        );
        // Outside the subset altogether.
        assert_eq!(cands("os.uname()[4]", &mut e), None);
    }

    #[test]
    fn accepts_the_subset() {
        let v = &[("X", "a b c"), ("E", ""), ("PV", "1.2.3")];
        assert_eq!(ok("'x'", v), "x");
        assert_eq!(ok("\"x\"", v), "x");
        assert_eq!(ok("  'x'  ", v), "x");
        assert_eq!(ok("'a' + 'b'", v), "ab");
        assert_eq!(ok("12", v), "12");
        assert_eq!(ok("True", v), "True");
        assert_eq!(ok("None", v), "None");
        assert_eq!(ok("'y' if d.getVar('X') else 'n'", v), "y");
        assert_eq!(ok("'y' if d.getVar('E') else 'n'", v), "n");
        assert_eq!(ok("d.getVar('E') or 'dflt'", v), "dflt");
        assert_eq!(ok("d.getVar('X') and 'k'", v), "k");
        assert_eq!(ok("d.getVar('E') and 'k'", v), "");
        assert_eq!(ok("not d.getVar('E')", v), "True");
        assert_eq!(ok("d.getVar('X') == 'a b c'", v), "True");
        assert_eq!(ok("d.getVar('X') != 'a b c'", v), "False");
        assert_eq!(ok("'b' in d.getVar('X')", v), "True");
        assert_eq!(ok("'b' in d.getVar('X').split()", v), "True");
        assert_eq!(ok("'z' not in d.getVar('X').split()", v), "True");
        assert_eq!(ok("['', 'x:']['x' != '']", v), "x:");
        assert_eq!(ok("['', 'x:'][d.getVar('E') != '']", v), "");
        assert_eq!(ok("d.getVar('PV').split('.')[0]", v), "1");
        assert_eq!(ok("d.getVar('PV').split('.')[-1]", v), "3");
        assert_eq!(ok("'-'.join(d.getVar('X').split())", v), "a-b-c");
        assert_eq!(ok("d.getVar('X').replace(' ', ',')", v), "a,b,c");
        assert_eq!(ok("' x '.strip()", v), "x");
        assert_eq!(ok("'xxaxx'.strip('x')", v), "a");
        assert_eq!(ok("'Ab'.lower() + 'Ab'.upper()", v), "abAB");
        assert_eq!(ok("'abc'.startswith('ab')", v), "True");
        assert_eq!(ok("'abc'.endswith('ab')", v), "False");
        assert_eq!(ok("len('abc')", v), "3");
        assert_eq!(ok("bool('')", v), "False");
        assert_eq!(ok("bool()", v), "False");
        assert_eq!(
            ok(
                "[d.getVar('PV'), 'm'][bool(d.getVar('X'))].replace('-', '_')",
                v
            ),
            "m"
        );
        assert_eq!(ok("d.getVar('UNSET')", v), "None");
        assert_eq!(ok("d.getVar('X', True)", v), "a b c");
        assert_eq!(ok("d.getVar('X', 1)", v), "a b c");
        assert_eq!(ok("d.getVar('X', expand=True)", v), "a b c");
        assert_eq!(ok("d.expand('${A}-b')", v), "a-b");
        assert_eq!(ok("'a\\'b\\\\c\\n'", v), "a'b\\c\n");
        assert_eq!(ok("('x')", v), "x");
        assert_eq!(ok("'-%s' % 'x'", v), "-x");
        assert_eq!(ok("'%s:%d' % ('a', 1)", v), "a:1");
        assert_eq!(ok("'%%%s' % None", v), "%None");
        assert_eq!(ok("'a' + 'b%s' % 'c'", v), "abc");
        assert_eq!(ok("'abc' % ()", v), "abc");
        assert_eq!(ok("'%s' % ('x',)", v), "x");
        assert_eq!(
            ok(
                " ('-%s'       % d.getVar('M').split()[-1].replace('-d16', 'd16')) if (d.getVar('M') != '') else ''",
                &[("M", "-mfpu=neon -mfpu=vfpv3-d16")]
            ),
            "--mfpu=vfpv3d16"
        );
        assert_eq!(ok("'a' if 'b' else 'c' if 1 else 'd'", v), "a");
        assert_eq!(ok("bb.utils.contains('X', 'a', 'y', 'n', d,)", v), "y");
    }

    fn classes(pairs: &[(&str, &str)], inherits: &[&str]) -> Vars {
        Vars {
            defined: crate::eval::classfn::ALL.to_vec(),
            inherits: Some(inherits.iter().map(|s| s.to_string()).collect()),
            ..env(pairs)
        }
    }

    fn class_ok(code: &str, pairs: &[(&str, &str)], inherits: &[&str]) -> String {
        match run(code, &mut classes(pairs, inherits)) {
            Ok(s) => s,
            Err(e) => panic!("{code}: {e:?}"),
        }
    }

    /// The class functions of `classfn.rs`; every expected value is what the verified
    /// definition (OE-core Wrynose `33a6bd6cc8`, executed by python 3 with a datastore
    /// stub returning these values and `inherits_class` answering from the list) returns.
    #[test]
    fn class_functions() {
        let p = r#"["/m/r/zlib-1.3", "/m/r/zlib", "/m/r/files"]"#;
        let call = format!("base_set_filespath({p}, d)");
        assert_eq!(
            class_ok(&call, &[("FILESOVERRIDES", "arm:dogbonedark:kiss")], &[]),
            "/m/r/zlib-1.3/kiss:/m/r/zlib/kiss:/m/r/files/kiss:/m/r/zlib-1.3/dogbonedark:/m/r/zlib/dogbonedark:/m/r/files/dogbonedark:/m/r/zlib-1.3/arm:/m/r/zlib/arm:/m/r/files/arm:/m/r/zlib-1.3/:/m/r/zlib/:/m/r/files/"
        );
        assert_eq!(
            class_ok(
                &call,
                &[
                    ("FILESOVERRIDES", "arm:dogbonedark:kiss"),
                    ("FILESEXTRAPATHS", "/l/a/files:__default:")
                ],
                &[]
            ),
            "/l/a/files/kiss:/m/r/zlib-1.3/kiss:/m/r/zlib/kiss:/m/r/files/kiss:/l/a/files/dogbonedark:/m/r/zlib-1.3/dogbonedark:/m/r/zlib/dogbonedark:/m/r/files/dogbonedark:/l/a/files/arm:/m/r/zlib-1.3/arm:/m/r/zlib/arm:/m/r/files/arm:/l/a/files/:/m/r/zlib-1.3/:/m/r/zlib/:/m/r/files/"
        );
        assert_eq!(
            class_ok(&call, &[], &[]),
            "/m/r/zlib-1.3/:/m/r/zlib/:/m/r/files/:/m/r/zlib-1.3/:/m/r/zlib/:/m/r/files/"
        );
        assert_eq!(
            class_ok(
                r#"base_set_filespath(["/a/", "", "b"], d)"#,
                &[("FILESOVERRIDES", "::/abs:x")],
                &[]
            ),
            "/a/x:b/x:/abs:/abs:/a/:b/:/a/:b/:/a/:b/"
        );
        // A string path iterates its characters in python; not reproduced.
        assert!(run(r#"base_set_filespath("/a", d)"#, &mut classes(&[], &[])).is_err());

        let auto = "get_autotools_dep(d)";
        let all = "autoconf-native automake-native libtool-native libtool-cross ";
        assert_eq!(class_ok(auto, &[("PN", "curl")], &[]), all);
        assert_eq!(
            class_ok(auto, &[("PN", "curl"), ("INHIBIT_DEFAULT_DEPS", "1")], &[]),
            "autoconf-native automake-native libtool-native "
        );
        assert_eq!(
            class_ok(auto, &[("PN", "gmp-native")], &["native"]),
            "autoconf-native automake-native libtool-native "
        );
        assert_eq!(
            class_ok(auto, &[("PN", "libtool-native")], &["native"]),
            "autoconf-native automake-native "
        );
        assert_eq!(
            class_ok(auto, &[("PN", "gcc-libtool-cross")], &[]),
            "autoconf-native automake-native "
        );
        assert_eq!(class_ok(auto, &[("PN", "automake-native")], &[]), "");
        assert_eq!(
            class_ok(auto, &[("PN", "x"), ("INHIBIT_AUTOTOOLS_DEPS", "1")], &[]),
            ""
        );
        assert_eq!(
            class_ok(auto, &[("PN", "x"), ("INHIBIT_AUTOTOOLS_DEPS", "")], &[]),
            all
        );
        // PN unset: python raises.
        assert!(run(auto, &mut classes(&[], &[])).is_err());
        // inherits_class not certain: stops, but only where python asks.
        let mut e = Vars {
            inherits: None,
            ..classes(&[("PN", "curl")], &[])
        };
        assert!(matches!(run(auto, &mut e), Err(Stop::Uncertain(_))));
        let mut e = Vars {
            inherits: None,
            ..classes(&[("PN", "libtool-native")], &[])
        };
        assert_eq!(
            run(auto, &mut e),
            Ok("autoconf-native automake-native ".into())
        );

        assert_eq!(
            class_ok("get_base_dep(d)", &[], &[]),
            "${BASE_DEFAULT_DEPS}"
        );
        assert_eq!(
            class_ok("get_base_dep(d)", &[("INHIBIT_DEFAULT_DEPS", "1")], &[]),
            ""
        );
        // The unexpanded value is read; an empty expanded value does not tell it.
        assert!(
            run(
                "get_base_dep(d)",
                &mut classes(&[("INHIBIT_DEFAULT_DEPS", "")], &[])
            )
            .is_err()
        );

        let gd = "gettext_dependencies(d)";
        assert_eq!(class_ok(gd, &[], &[]), "gettext-native");
        assert_eq!(
            class_ok(gd, &[("USE_NLS", "no")], &[]),
            "gettext-minimal-native"
        );
        assert_eq!(class_ok(gd, &[("INHIBIT_DEFAULT_DEPS", "1")], &[]), "");
        assert_eq!(
            class_ok(
                gd,
                &[("INHIBIT_DEFAULT_DEPS", "1"), ("USE_NLS", "no")],
                &["cross-canadian"]
            ),
            "gettext-minimal-native"
        );
        let go = "gettext_oeconf(d)";
        assert_eq!(class_ok(go, &[("USE_NLS", "yes")], &[]), "--enable-nls");
        assert_eq!(
            class_ok(go, &[("USE_NLS", "no"), ("INHIBIT_DEFAULT_DEPS", "1")], &[]),
            "--disable-nls"
        );
        assert_eq!(
            class_ok(go, &[("INHIBIT_DEFAULT_DEPS", "1")], &[]),
            "--disable-nls"
        );
        assert_eq!(
            class_ok(go, &[("INHIBIT_DEFAULT_DEPS", "1")], &["cross-canadian"]),
            "--enable-nls"
        );

        for (v, want) in [
            ("2.88.4", "2.88"),
            ("48", "48"),
            ("", ""),
            ("1.", "1"),
            (".5", ".5"),
        ] {
            assert_eq!(class_ok(&format!("gnome_verdir({v:?})"), &[], &[]), want);
        }
        assert!(run("gnome_verdir(None)", &mut classes(&[], &[])).is_err());
        assert!(run("gnome_verdir('1', d)", &mut classes(&[], &[])).is_err());
        assert!(run("get_base_dep()", &mut classes(&[], &[])).is_err());

        // Without the verified definition in force nothing is evaluated.
        for code in [
            auto,
            "get_base_dep(d)",
            gd,
            go,
            "gnome_verdir('1.2')",
            call.as_str(),
        ] {
            not_evaluated(code, &[("PN", "curl")]);
        }
        // A class function is not a value: not called, not evaluated.
        not_evaluated("get_base_dep", &[]);
    }

    /// `oe.utils.class_filter_features` (OE-core Wrynose `lib/oe/utils.py`, with
    /// `bb.utils.filter_string`), the expression `set_class_filter` writes.
    #[test]
    fn oe_class_filter_features() {
        let v = &[
            ("F", "acl x11 ipv6 xattr"),
            (
                "FILTER",
                "api-documentation debuginfod opencl opengl wayland",
            ),
        ];
        assert_eq!(
            ok(
                "oe.utils.class_filter_features(\"sysvinit ipv4 ipv6 wayland opengl\", \"F\", \"FILTER\", d)",
                v
            ),
            "acl ipv6 opengl wayland x11 xattr"
        );
        // Empty defaults: filter_string returns '' before reading its argument.
        assert_eq!(
            ok("oe.utils.class_filter_features('', 'F', 'UNSET', d)", v),
            "acl ipv6 x11 xattr"
        );
        // d.getVar(features_var).split() of None, set(None): python raises.
        not_evaluated(
            "oe.utils.class_filter_features('a', 'UNSET', 'FILTER', d)",
            v,
        );
        not_evaluated("oe.utils.class_filter_features('a', 'F', 'UNSET', d)", v);
    }

    /// `map_kernel_arch` and `map_uboot_arch` (OE-core Wrynose `kernel-arch.bbclass`): the
    /// expected values are what the verified definitions return in python 3 (`None`: the
    /// definition calls `bb.error` and returns `None`, which is not evaluated).
    #[test]
    fn kernel_arch_mappings() {
        const VALID: &str = "alpha cris ia64 i386 x86 m68knommu m68k ppc powerpc powerpc64 ppc64 sparc sparc64 arm aarch64 m32r mips sh sh64 um h8300 parisc s390 v850 avr32 blackfin loongarch64 microblaze nios2 arc riscv xtensa";
        let vars = [("valid_archs", VALID), ("TARGET_OS", "linux-gnueabi")];
        let kernel: &[(&str, Option<&str>)] = &[
            ("i686", Some("x86")),
            ("i386", Some("x86")),
            ("ix86", Some("x86")),
            ("athlon", Some("x86")),
            ("x86_64", Some("x86")),
            ("x86-64", Some("x86")),
            ("x8664", None),
            ("arceb", Some("arc")),
            ("armeb", Some("arm")),
            ("arm", Some("arm")),
            ("aarch64", Some("arm64")),
            ("aarch64_be", Some("arm64")),
            ("aarch64_ilp32", Some("arm64")),
            ("aarch64_be_ilp32", Some("arm64")),
            ("loongarch64", Some("loongarch")),
            ("loongarch", Some("loongarch")),
            ("loongarch16", None),
            ("mips", Some("mips")),
            ("mipsel", Some("mips")),
            ("mips64el", Some("mips")),
            ("mipsisa32r6el", Some("mips")),
            ("mipsisa64r6", Some("mips")),
            ("mipsr6el", Some("mips")),
            ("mips32el", Some("mips")),
            ("mipsx", None),
            ("mcf5441x", Some("m68k")),
            ("riscv64", Some("riscv")),
            ("riscv32eb", Some("riscv")),
            ("riscveb", Some("riscv")),
            ("riscv128", None),
            ("powerpc64le", Some("powerpc")),
            ("ppc64", Some("powerpc")),
            ("powerpc", Some("powerpc")),
            ("sh3", Some("sh")),
            ("sh4", Some("sh")),
            ("sh2", None),
            ("bfin", Some("blackfin")),
            ("microblazeel", Some("microblaze")),
            ("microblazee", None),
            ("microblaze", Some("microblaze")),
            ("sparc", Some("sparc")),
            ("xtensa", Some("xtensa")),
            ("or1k", None),
        ];
        for (a, want) in kernel {
            let r = run(
                &format!("map_kernel_arch('{a}', d)"),
                &mut classes(&vars, &[]),
            );
            assert_eq!(r.ok().as_deref(), *want, "{a}");
        }
        // Outside linux the architecture is returned as it is.
        let elf = [("valid_archs", VALID), ("TARGET_OS", "elf")];
        assert_eq!(class_ok("map_kernel_arch('or1k', d)", &elf, &[]), "or1k");
        // valid_archs is read first: unset, python raises.
        assert!(run("map_kernel_arch('arm', d)", &mut classes(&[], &[])).is_err());
        for (a, want) in [
            ("i686", "x86"),
            ("ix86", "x86"),
            ("athlon", "athlon"),
            ("x86_64", "x86_64"),
            ("arm", "arm"),
            ("aarch64", "aarch64"),
            ("powerpc64le", "ppc"),
            ("ppc64", "ppc"),
            ("powerpc", "ppc"),
            ("i3866", "i3866"),
        ] {
            assert_eq!(
                class_ok(&format!("map_uboot_arch('{a}', d)"), &[], &[]),
                want,
                "{a}"
            );
        }
        assert!(run("map_uboot_arch('i\\n86', d)", &mut classes(&[], &[])).is_err());
    }

    /// `int()` and the order comparisons of integers, as OE-core kirkstone / scarthgap
    /// `bitbake.conf` write `EXTENDPE` (`['','${PE}_'][int(d.getVar('PE') or 0) > 0]`); the
    /// expected values are python 3's.
    #[test]
    fn int_and_order_comparisons() {
        let v = &[
            ("PE", "2"),
            ("Z", "0"),
            ("N", "-3"),
            ("W", " 1"),
            ("U", "1_0"),
        ];
        assert_eq!(ok("['','2_'][int(d.getVar('PE') or 0) > 0]", v), "2_");
        assert_eq!(ok("['','x_'][int(d.getVar('UNSET') or 0) > 0]", v), "");
        assert_eq!(ok("['','x_'][int(d.getVar('Z') or 0) > 0]", v), "");
        assert_eq!(ok("int(d.getVar('N')) < 0", v), "True");
        assert_eq!(ok("int('+7') >= 7", v), "True");
        assert_eq!(ok("int('007') <= 6", v), "False");
        assert_eq!(ok("True > 0", v), "True");
        assert_eq!(ok("int(True)", v), "1");
        // Accepted by python, not reproduced: surrounding whitespace, `_`; raises: None,
        // other text. Strings are not ordered here, nor chains.
        for code in [
            "int(d.getVar('W'))",
            "int(d.getVar('U'))",
            "int(d.getVar('UNSET'))",
            "int('x')",
            "int('')",
            "int('1', 16)",
            "'a' < 'b'",
            "1 < 2 < 3",
            "None > 0",
        ] {
            not_evaluated(code, v);
        }
    }

    /// Slices with step 1, as `util-linux.inc` (`'.'.join(d.getVar('PV').split('.')[0:2])`)
    /// and `systemd-boot` (`" ".join(d.getVar('LD').split()[1:])`) write them; the expected
    /// values are python 3's.
    #[test]
    fn slices() {
        let v = &[("PV", "2.41.3"), ("LD", "arm-linux-ld --sysroot=/x -m elf")];
        assert_eq!(ok("'.'.join(d.getVar('PV').split('.')[0:2])", v), "2.41");
        assert_eq!(
            ok(" \" \".join(d.getVar('LD').split()[1:])", v),
            "--sysroot=/x -m elf"
        );
        assert_eq!(ok("'abcdef'[-2:]", v), "ef");
        assert_eq!(ok("'abcdef'[:-10]", v), "");
        assert_eq!(ok("'abcdef'[4:2]", v), "");
        assert_eq!(ok("'abc'[True:]", v), "bc");
        assert_eq!(ok("'abc'[None:2]", v), "ab");
        assert_eq!(ok("'-'.join(['a', 'b', 'c'][-100:100])", v), "a-b-c");
        assert_eq!(ok("'.'.join('6'.split('.')[:-1]) or '6'", v), "6");
        assert_eq!(ok("'.'.join(d.getVar('PV').split('.')[:])", v), "2.41.3");
        // str() of a list is not reproduced, slicing or not.
        not_evaluated("d.getVar('PV').split('.')[0:2]", v);
        not_evaluated("d.getVar('UNSET')[0:2]", v);
    }

    #[test]
    fn rejects_everything_else() {
        let v = &[("X", "a b c")];
        for code in [
            "b'x'",
            "u'x'",
            "'''x'''",
            "'a' 'b'",
            "'\\x41'",
            "'\\u0041'",
            "1.5",
            "0x10",
            "1_000",
            "01",
            "x",
            "PN",
            "bb.utils.which(d.getVar('PATH'), 'x')",
            "oe.utils.cpu_count()",
            "oe.utils.get_multilib_datastore('x', d)",
            "bb.parse.vars_from_file(d.getVar('FILE', False), d)[0]",
            "os.uname()[4]",
            "d.getVar('FILE', False)",
            "d.getVar('X', expand=False)",
            "d.getVar('X', noweakdefault=True)",
            "d.setVar('X', 'y')",
            "d.appendVar('X', 'y')",
            "d",
            "str(d)",
            "d.getVar",
            "d.getVar('X').split",
            "d.getVar('X').upper",
            "'%r' % 'x'",
            "'%s %s' % 'x'",
            "'%s' % ('x', 'y')",
            "'%5s' % 'x'",
            "'%(a)s' % 'x'",
            "'%s' % ['a']",
            "'%d' % '1'",
            "'x%' % ()",
            "'a' * 2",
            "-d.getVar('X')",
            "(lambda: 1)()",
            "'a' < 'b'",
            "'a' == 'a' == 'a'",
            "'a' is 'a'",
            "{'a': 1}",
            "'abc'[::2]",
            "'abc'[0:2:1]",
            "'abc'[:]['x']",
            "'abc'[0, 1]",
            "'abc'[]",
            "'abc'['a':]",
            "d.getVar('X')[0:1.5]",
            "d.getVar('X').replace('a', 'b', 1)",
            "x if y",
            "'a' if True",
            "'a' if 'b' if 1 else 'c' else 'd'",
            "'it' 's'",
            "foo(d)",
            "len",
            "len(obj='x')",
            "bool(x=1)",
            "bool(1, 2)",
            "bb.utils",
            "bb.utils.contains",
            "bb.data.inherits_class('native', d)",
            "oe.types.boolean('1')",
            "oe.utils.set_intersect('A', 'B', d)",
            "bb.utils.contains('X', 'a', 'y', 'n', localdata)",
            "bb.utils.contains('X', 'a', 'y', 'n')",
            "bb.utils.contains('X', 'a', 'y', 'n', d, 1)",
            "bb.utils.contains(variable='X', 'a', 'y', 'n', d)",
            "bb.utils.contains('X', checkvalues='a', checkvalues='b', truevalue='y', falsevalue='n', d=d)",
            "bb.utils.contains('X', 'a', 'y', 'n', d=d, extra=1)",
            "'a';'b'",
            "'a' # comment",
            "import os",
            "x = 1",
            "'é'.upper()",
            "",
            "   ",
        ] {
            not_evaluated(code, v);
        }
    }

    #[test]
    fn python_errors_are_not_evaluated() {
        let v = &[("X", "a b"), ("B", "maybe")];
        for code in [
            "d.getVar('UNSET').split()",
            "d.getVar('X').split()[5]",
            "d.getVar('X') + 1",
            "'a' + None",
            "1 in 'abc'",
            "bb.utils.to_boolean(d.getVar('B'))",
            "oe.utils.vartrue('B', 'y', 'n', d)",
            "str([1])",
            "['a', 'b']",
            "d.getVar('X').split('')",
            "oe.utils.less_or_equal('X', '1', 'a', 'b', d)",
            "oe.utils.version_less_or_equal('UNSET', '1', 'a', 'b', d)",
            "oe.utils.both_contain('X', 'UNSET', 'a', d)",
        ] {
            not_evaluated(code, v);
        }
    }

    #[test]
    fn uncertain_reads_stop_and_name_the_variable() {
        let mut e = env(&[("X", "a")]);
        e.uncertain.push("DISTRO_FEATURES".into());
        let r = run(
            "bb.utils.contains('DISTRO_FEATURES', 'x11', 'a', 'b', d)",
            &mut e,
        );
        assert_eq!(r, Err(Stop::Uncertain("DISTRO_FEATURES".into())));
        // Only the branch python takes is evaluated.
        let r = run("d.getVar('X') or d.getVar('DISTRO_FEATURES')", &mut e);
        assert_eq!(r, Ok("a".into()));
        assert_eq!(e.reads.last().map(String::as_str), Some("X"));
    }

    #[test]
    fn unterminated_strings() {
        assert!(has_unterminated_string("'abc"));
        assert!(has_unterminated_string("bb.utils.contains('A', 'b"));
        assert!(has_unterminated_string("'a\\'"));
        assert!(has_unterminated_string("'''abc''"));
        assert!(!has_unterminated_string("'a\\'b'"));
        assert!(!has_unterminated_string("'a' + \"b\""));
        assert!(!has_unterminated_string("x # 'abc"));
        assert!(!has_unterminated_string("'''a'''"));
        assert!(!has_unterminated_string(""));
    }

    // bb.utils.contains (BitBake 2.18 lib/bb/utils.py): `if not val: return falsevalue`;
    // `checkvalues` split if a string, else `set()`; `issubset`.
    #[test]
    fn bb_contains() {
        let v = &[("F", "x11  wayland\topengl"), ("E", "")];
        assert_eq!(ok("bb.utils.contains('F', 'x11', 'y', 'n', d)", v), "y");
        assert_eq!(
            ok("bb.utils.contains('F', 'x11 opengl', 'y', 'n', d)", v),
            "y"
        );
        assert_eq!(
            ok("bb.utils.contains('F', 'x11 vulkan', 'y', 'n', d)", v),
            "n"
        );
        assert_eq!(
            ok("bb.utils.contains('F', ['x11', 'wayland'], 'y', 'n', d)", v),
            "y"
        );
        assert_eq!(ok("bb.utils.contains('F', 'x1', 'y', 'n', d)", v), "n");
        // empty checkvalues: the empty set is a subset
        assert_eq!(ok("bb.utils.contains('F', '', 'y', 'n', d)", v), "y");
        assert_eq!(ok("bb.utils.contains('F', [], 'y', 'n', d)", v), "y");
        // unset or empty value: falsevalue, even for empty checkvalues
        assert_eq!(ok("bb.utils.contains('E', '', 'y', 'n', d)", v), "n");
        assert_eq!(ok("bb.utils.contains('UNSET', 'x', 'y', 'n', d)", v), "n");
        // values are returned as given: str(True)
        assert_eq!(
            ok("bb.utils.contains('F', 'x11', True, False, d)", v),
            "True"
        );
        assert_eq!(
            ok(
                "bb.utils.contains(variable='F', checkvalues='x11', truevalue='y', falsevalue='n', d=d)",
                v
            ),
            "y"
        );
        // a non-string element is never in the value
        assert_eq!(ok("bb.utils.contains('F', [1], 'y', 'n', d)", v), "n");
        not_evaluated("bb.utils.contains('F', None, 'y', 'n', d)", v);
        not_evaluated("bb.utils.contains('F', 1, 'y', 'n', d)", v);
    }

    #[test]
    fn bb_contains_any() {
        let v = &[("F", "x11 wayland"), ("E", "")];
        assert_eq!(
            ok("bb.utils.contains_any('F', 'vulkan x11', 'y', 'n', d)", v),
            "y"
        );
        assert_eq!(
            ok("bb.utils.contains_any('F', 'vulkan', 'y', 'n', d)", v),
            "n"
        );
        assert_eq!(ok("bb.utils.contains_any('F', '', 'y', 'n', d)", v), "n");
        assert_eq!(ok("bb.utils.contains_any('E', 'x11', 'y', 'n', d)", v), "n");
        assert_eq!(
            ok("bb.utils.contains_any('UNSET', 'x11', 'y', 'n', d)", v),
            "n"
        );
    }

    // filter_string: `if not val: return ''`; `' '.join(sorted(checkvalues & val))`.
    #[test]
    fn bb_filter() {
        let v = &[("P", "zstd gnutls openssl ipv6"), ("E", "")];
        assert_eq!(
            ok("bb.utils.filter('P', 'openssl gnutls mbedtls', d)", v),
            "gnutls openssl"
        );
        assert_eq!(ok("bb.utils.filter('P', 'mbedtls', d)", v), "");
        assert_eq!(ok("bb.utils.filter('E', 'x', d)", v), "");
        assert_eq!(ok("bb.utils.filter('UNSET', 'x', d)", v), "");
        assert_eq!(ok("bb.utils.filter('P', 'zstd zstd', d)", v), "zstd");
        assert_eq!(
            ok(
                "'--without-ssl' if (bb.utils.filter('P', 'mbedtls', d) == '') else ''",
                v
            ),
            "--without-ssl"
        );
    }

    #[test]
    fn bb_to_boolean() {
        let v = &[("Y", "Yes"), ("N", "0"), ("E", ""), ("B", "maybe")];
        assert_eq!(ok("bb.utils.to_boolean(d.getVar('Y'))", v), "True");
        assert_eq!(ok("bb.utils.to_boolean(d.getVar('N'))", v), "False");
        assert_eq!(ok("bb.utils.to_boolean(d.getVar('E'))", v), "None");
        assert_eq!(
            ok("bb.utils.to_boolean(d.getVar('UNSET'), True)", v),
            "True"
        );
        assert_eq!(
            ok("bb.utils.to_boolean(d.getVar('E'), default=False)", v),
            "False"
        );
        assert_eq!(ok("bb.utils.to_boolean(2)", v), "True");
        assert_eq!(ok("bb.utils.to_boolean(0, 'd')", v), "d");
        assert_eq!(ok("bb.utils.to_boolean(True)", v), "True");
        assert_eq!(ok("bb.utils.to_boolean('TRUE')", v), "True");
        assert_eq!(ok("bb.utils.to_boolean('n')", v), "False");
        not_evaluated("bb.utils.to_boolean(d.getVar('B'))", v);
        not_evaluated("bb.utils.to_boolean('t')", v);
    }

    // vercmp_string: split_version strips " <>=", epoch before ':', revision after the last
    // '-'; explode_version / vercmp_part.
    #[test]
    fn bb_vercmp_string() {
        let c = |a: &str, b: &str| vercmp_string(a, b).ok();
        assert_eq!(c("1.0", "1.0"), Some(0));
        assert_eq!(c("1.0", "1.1"), Some(-1));
        assert_eq!(c("1.10", "1.9"), Some(1));
        assert_eq!(c("1.0", "1.0.1"), Some(-1));
        assert_eq!(c("1.0~rc1", "1.0"), Some(-1));
        assert_eq!(c("1.0a", "1.0"), Some(1));
        assert_eq!(c("1.0a", "1.0b"), Some(-1));
        assert_eq!(c("1.0a", "1.0.1"), Some(-1));
        assert_eq!(c("2:1.0", "1:9.0"), Some(1));
        assert_eq!(c("3:1.0", "1:9.0"), Some(2));
        assert_eq!(c("1.0-r1", "1.0-r0"), Some(1));
        assert_eq!(c(">=1.0", "1.0"), Some(0));
        assert_eq!(c("007", "7"), Some(0));
        assert_eq!(c("1.0", "1.0-r0"), Some(-1));
        assert_eq!(c("x:1", "1"), None);
        assert_eq!(ok("bb.utils.vercmp_string('1.2', '1.10')", &[]), "-1");
    }

    #[test]
    fn oe_conditional_ifelse_vartrue() {
        let v = &[("I", "systemd"), ("D", "1"), ("B", "maybe")];
        assert_eq!(
            ok("oe.utils.conditional('I', 'systemd', 'pam', '', d)", v),
            "pam"
        );
        assert_eq!(
            ok("oe.utils.conditional('I', 'sysvinit', 'pam', 'no', d)", v),
            "no"
        );
        assert_eq!(ok("oe.utils.conditional('UNSET', '', 'a', 'b', d)", v), "b");
        assert_eq!(ok("oe.utils.ifelse(d.getVar('I'))", v), "True");
        assert_eq!(ok("oe.utils.ifelse(d.getVar('UNSET'), 'a')", v), "False");
        assert_eq!(ok("oe.utils.ifelse('', iffalse='z')", v), "z");
        assert_eq!(ok("oe.utils.vartrue('D', 'a', 'b', d)", v), "a");
        assert_eq!(ok("oe.utils.vartrue('UNSET', 'a', 'b', d)", v), "b");
        assert_eq!(ok("oe.utils.vartrue('I', 'a', 'b', d)", &[("I", "T")]), "a");
        not_evaluated("oe.utils.vartrue('B', 'a', 'b', d)", v);
    }

    #[test]
    fn oe_less_or_equal() {
        let v = &[("V", "4.9"), ("N", "10")];
        assert_eq!(ok("oe.utils.less_or_equal('V', '5', 'a', 'b', d)", v), "a");
        assert_eq!(
            ok("oe.utils.less_or_equal('N', '9.5', 'a', 'b', d)", v),
            "b"
        );
        assert_eq!(ok("oe.utils.less_or_equal('N', 10, 'a', 'b', d)", v), "a");
        not_evaluated("oe.utils.less_or_equal('UNSET', '5', 'a', 'b', d)", v);
        not_evaluated("oe.utils.less_or_equal('V', '1e3', 'a', 'b', d)", v);
        assert_eq!(
            ok(
                "oe.utils.version_less_or_equal('V', '4.10', 'a', 'b', d)",
                v
            ),
            "a"
        );
        assert_eq!(
            ok("oe.utils.version_less_or_equal('N', '9', 'a', 'b', d)", v),
            "b"
        );
    }

    #[test]
    fn oe_both_contain() {
        let v = &[("A", "x y z"), ("B", "y z w")];
        assert_eq!(ok("oe.utils.both_contain('A', 'B', 'y', d)", v), "y");
        assert_eq!(ok("oe.utils.both_contain('A', 'B', 'x', d)", v), "");
        assert_eq!(ok("oe.utils.both_contain('A', 'B', 'x y', d)", v), "");
        assert_eq!(ok("oe.utils.both_contain('A', 'B', '', d)", v), "");
        // two words in both: the result's order is python's set order
        not_evaluated("oe.utils.both_contain('A', 'B', 'y z', d)", v);
        not_evaluated("oe.utils.both_contain('A', 'UNSET', 'y', d)", v);
    }

    #[test]
    fn oe_prune_suffix() {
        let v = &[("PN", "lib32-zlib-native"), ("MLPREFIX", "lib32-")];
        assert_eq!(
            ok(
                "oe.utils.prune_suffix(d.getVar('PN'), ['-native', '-cross'], d)",
                v
            ),
            "zlib"
        );
        assert_eq!(
            ok(
                "oe.utils.prune_suffix(d.getVar('PN'), 'x -native -cross'.split(), d)",
                &[("PN", "zlib-native")]
            ),
            "zlib"
        );
        // each suffix in order, on what the previous ones left
        assert_eq!(
            ok("oe.utils.prune_suffix('a-b-c', ['-c', '-b', ''], d)", &[]),
            "a"
        );
        assert_eq!(ok("oe.utils.prune_suffix('a-b', ['-x'], d)", &[]), "a-b");
    }

    #[test]
    fn oe_distro_features() {
        let v = &[("DISTRO_FEATURES", "systemd pam x11")];
        assert_eq!(ok("oe.utils.all_distro_features(d, 'pam x11')", v), "1");
        assert_eq!(ok("oe.utils.all_distro_features(d, 'pam wayland')", v), "");
        assert_eq!(
            ok(
                "oe.utils.all_distro_features(d, 'pam', 'yes', falsevalue='no')",
                v
            ),
            "yes"
        );
        assert_eq!(ok("oe.utils.any_distro_features(d, 'wayland x11')", v), "1");
        assert_eq!(ok("oe.utils.any_distro_features(d, 'wayland')", v), "");
    }

    // set_difference / filter_default_features: OE-core Wrynose only.
    #[test]
    fn oe_set_difference() {
        let v = &[
            ("DISTRO_FEATURES_DEFAULTS", "x11 acl ipv6 acl"),
            ("DISTRO_FEATURES_OPTED_OUT", "x11"),
            ("MACHINE_FEATURES_DEFAULTS", "rtc qemu-usermode"),
            ("STAR_DEFAULTS", "a"),
            ("STAR_OPTED_OUT", "b *"),
        ];
        assert_eq!(
            ok("oe.utils.filter_default_features('DISTRO_FEATURES', d)", v),
            "acl ipv6"
        );
        // second operand unset: the first value as it is
        assert_eq!(
            ok("oe.utils.filter_default_features('MACHINE_FEATURES', d)", v),
            "rtc qemu-usermode"
        );
        assert_eq!(ok("oe.utils.filter_default_features('STAR', d)", v), "");
        assert_eq!(ok("oe.utils.filter_default_features('UNSET', d)", v), "");
    }

    #[test]
    fn get_var_flag() {
        let mut e = env(&[]);
        e.flags
            .insert(("TUNEFILE".into(), "armv7".into()), "x.inc".into());
        assert_eq!(
            run("d.getVarFlag('TUNEFILE', 'armv7')", &mut e),
            Ok("x.inc".into())
        );
        assert_eq!(
            run("d.getVarFlag('TUNEFILE', 'other')", &mut e),
            Ok("None".into())
        );
        assert!(run("d.getVarFlag('TUNEFILE', 'armv7', False)", &mut e).is_err());
    }

    #[test]
    fn funcs_are_listed() {
        let e = match parse("bb.utils.contains('A', 'b', d.getVar('X'), '', d) + len('x')") {
            Ok(e) => e,
            Err(e) => panic!("{e:?}"),
        };
        assert_eq!(e.funcs(), vec![Func::BbContains, Func::DGetVar, Func::Len]);
    }
}
