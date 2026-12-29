//! Class functions (`def` in a `.bb`, `.bbclass` or `.inc`), interpreted.
//!
//! `${@pypi_src_uri(d)}` calls the function some class defines. BitBake executes every top-level
//! `def` as it parses it, so the last definition of a name wins, and a layer may bring its own
//! version of a class. This module therefore runs **the text of the definition in force**, read
//! from the file the replay saw it in; no function is known here by name.
//!
//! The subset: expressions are those of [`super::pyexpr`]; statements are assignments (a name,
//! a tuple of names, a list item), `+=`, `x.append(v)` / `x.extend(v)`, `if` / `elif` / `else`,
//! `for` over a list, tuple or string with `break` and `continue`, `return`, `pass`, docstrings,
//! and `import` of modules whose supported functions the expressions know. Anything else is kept
//! as "not supported" and stops the evaluation only when it is reached: `raise` for an unknown
//! architecture does no harm for a known one.
//!
//! Python's semantics or nothing: an error python would raise stops the evaluation, as does
//! a list that could be changed through a second name (values here are copies, python's are
//! not), and sizes and steps are bounded.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use super::DataStore;
use super::classfn::ClassFn;
use super::pyexpr::{
    self, Env, HostRead, MAX_TEXT, Names, Node, PyVal, SPECIAL, Stop, eval_node, size, unsupported,
};
use crate::types::FileKind;

use super::replay::{DefText, RefProblem};

/// Calls of class functions from class functions.
const MAX_DEPTH: usize = 12;

/// Statements and list items one evaluation may go through.
const MAX_STEPS: usize = 50_000;

/// A parsed definition.
#[derive(Debug, Clone, PartialEq)]
pub struct PyDef {
    name: String,
    params: Vec<(String, Option<PyVal>)>,
    body: Vec<Stmt>,
    /// Names whose list may have a second name.
    shared: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
enum Target {
    Name(String),
    Tuple(Vec<String>),
    Item(String, Node),
}

#[derive(Debug, Clone, PartialEq)]
enum Stmt {
    Assign(Target, Node),
    /// `x += v`.
    Add(String, Node),
    /// `x.append(v)`; `true`: `x.extend(v)`.
    Append(String, Node, bool),
    Expr(Node),
    If(Vec<(Node, Vec<Stmt>)>, Vec<Stmt>),
    For(Vec<String>, Node, Vec<Stmt>),
    Return(Option<Node>),
    Break,
    Continue,
    Pass,
    Unsupported(String),
}

impl DataStore {
    /// The definition of `name` the parse executed last, when it is certain which that is.
    pub(super) fn class_function(&self, name: &str) -> Result<PyDef, Stop> {
        let notes = &self.notes;
        let none = || unsupported(format!("the name `{name}`"));
        let loc = notes.def_locs.get(name).ok_or_else(none)?;
        // A file that was not read may define it again; a `.conf` file holds no `def`.
        let conf = |f: &str| FileKind::from_path(Path::new(f)) == Some(FileKind::Conf);
        let unread = notes.references.iter().any(|r| {
            matches!(r.problem, RefProblem::Python | RefProblem::Undefined(_)) && !conf(&r.text)
        }) || notes.uncertain_references.iter().any(|r| !conf(&r.text))
            || notes.ref_effects.iter().any(|e| {
                // None named: they are not known.
                if e.not_read.is_empty() {
                    !conf(&e.text)
                } else {
                    e.not_read.iter().any(|f| !conf(f))
                }
            });
        if unread {
            return Err(unsupported(format!(
                "{name}(), which a file that was not read may define again"
            )));
        }
        let text = match notes.def_texts.get(name).ok_or_else(none)? {
            DefText::Here(t) => t.to_string(),
            DefText::File(p) => {
                let text = std::fs::read_to_string(p).map_err(|_| none())?;
                let from = (loc.lines.start as usize).saturating_sub(1);
                let n = (loc.lines.end as usize).saturating_sub(from);
                text.lines()
                    .skip(from)
                    .take(n)
                    .collect::<Vec<_>>()
                    .join("\n")
            }
        };
        PyDef::parse(name, &text)
    }
}

// ---- lines ----

/// A logical line: its indentation and its text without comments, continuation lines joined.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    indent: usize,
    text: String,
}

fn lines(text: &str) -> Result<Vec<Line>, Stop> {
    let c: Vec<char> = text.replace("\r\n", "\n").chars().collect();
    let mut out: Vec<Line> = Vec::new();
    let mut i = 0;
    let mut tabs: Option<bool> = None;
    while i < c.len() {
        let start = i;
        while matches!(c.get(i), Some(' ' | '\t')) {
            i += 1;
        }
        let indent = i - start;
        if !matches!(c.get(i), None | Some('\n' | '#')) && indent > 0 {
            let tab = c[start] == '\t';
            if c[start..i].iter().any(|x| (*x == '\t') != tab) || tabs.is_some_and(|t| t != tab) {
                return Err(unsupported("tabs and spaces mixed in the indentation"));
            }
            tabs = Some(tab);
        }
        let mut line = String::new();
        let mut brackets = 0usize;
        loop {
            match c.get(i) {
                None => break,
                Some('\n') if brackets == 0 => {
                    i += 1;
                    break;
                }
                Some('\n') => {
                    line.push(' ');
                    i += 1;
                }
                Some('\\') if c.get(i + 1) == Some(&'\n') => {
                    line.push(' ');
                    i += 2;
                }
                Some('#') => {
                    while c.get(i).is_some_and(|x| *x != '\n') {
                        i += 1;
                    }
                }
                Some(q @ ('\'' | '"')) => {
                    let triple = c.get(i + 1) == Some(q) && c.get(i + 2) == Some(q);
                    let n = if triple { 3 } else { 1 };
                    if triple && !line.trim().is_empty() {
                        return Err(unsupported("a triple-quoted string"));
                    }
                    let from = i;
                    i += n;
                    loop {
                        match c.get(i) {
                            None => return Err(unsupported("an unterminated string")),
                            Some('\n') if !triple => {
                                return Err(unsupported("an unterminated string"));
                            }
                            Some('\\') => i += 2,
                            Some(x)
                                if x == q
                                    && (!triple
                                        || (c.get(i + 1) == Some(q)
                                            && c.get(i + 2) == Some(q))) =>
                            {
                                i += n;
                                break;
                            }
                            Some(_) => i += 1,
                        }
                    }
                    if triple {
                        // A docstring: no effect.
                        line.push_str("pass");
                    } else {
                        line.extend(c.get(from..i).unwrap_or_default());
                    }
                }
                Some(x) => {
                    match x {
                        '(' | '[' | '{' => brackets += 1,
                        ')' | ']' | '}' => brackets = brackets.saturating_sub(1),
                        _ => {}
                    }
                    line.push(*x);
                    i += 1;
                }
            }
        }
        if !line.trim().is_empty() {
            out.push(Line {
                indent,
                text: line.trim().to_string(),
            });
        }
    }
    Ok(out)
}

/// The words of `text` outside strings, each with the character after it (blanks skipped).
fn words(text: &str) -> Vec<(String, Option<char>)> {
    let mut out: Vec<(String, Option<char>)> = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut it = text.chars();
    while let Some(c) = it.next() {
        if let Some(q) = quote {
            if c == '\\' {
                it.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            out.push((std::mem::take(&mut word), None));
        }
        if !c.is_whitespace()
            && let Some(last) = out.last_mut()
            && last.1.is_none()
        {
            last.1 = Some(c);
        }
        if matches!(c, '\'' | '"') {
            quote = Some(c);
        }
    }
    if !word.is_empty() {
        out.push((word, None));
    }
    out
}

/// The position of the first `find` outside strings and brackets.
fn top(text: &str, find: impl Fn(&[char], usize) -> bool) -> Option<usize> {
    let c: Vec<char> = text.chars().collect();
    let (mut depth, mut quote) = (0usize, None);
    let mut i = 0;
    while i < c.len() {
        match (quote, c[i]) {
            (Some(_), '\\') => i += 1,
            (Some(q), x) if x == q => quote = None,
            (Some(_), _) => {}
            (None, q @ ('\'' | '"')) => quote = Some(q),
            (None, _) if depth == 0 && find(&c, i) => {
                return Some(c[..i].iter().map(|x| x.len_utf8()).sum());
            }
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    None
}

// ---- statements ----

struct Reader<'a> {
    lines: &'a [Line],
    at: usize,
    names: &'a Names,
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `a, b` (or `a`) as names.
fn name_list(text: &str) -> Option<Vec<String>> {
    let t = text.trim();
    let t = t
        .strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'))
        .unwrap_or(t);
    let v: Vec<String> = t
        .trim_end_matches(',')
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    v.iter().all(|s| is_name(s)).then_some(v)
}

impl Reader<'_> {
    /// The statements at the indentation of the next line, which is more than `outer`.
    fn block(&mut self, outer: usize) -> Result<Vec<Stmt>, Stop> {
        let Some(indent) = self.lines.get(self.at).map(|l| l.indent) else {
            return Err(unsupported("an empty block"));
        };
        if indent <= outer {
            return Err(unsupported("an empty block"));
        }
        let mut out = Vec::new();
        while let Some(l) = self.lines.get(self.at) {
            if l.indent < indent {
                break;
            }
            if l.indent > indent {
                return Err(unsupported("unexpected indentation"));
            }
            let s = self.statement(indent)?;
            out.push(s);
        }
        Ok(out)
    }

    /// The block after a line ending in `:`, or what follows the colon on it.
    fn suite(&mut self, rest: &str, indent: usize) -> Result<Vec<Stmt>, Stop> {
        if rest.trim().is_empty() {
            self.block(indent)
        } else {
            Ok(vec![self.simple(rest.trim())])
        }
    }

    fn skip(&mut self, indent: usize) {
        while self.lines.get(self.at).is_some_and(|l| l.indent > indent) {
            self.at += 1;
        }
    }

    /// The line's condition and what follows its colon, when it starts with `word`.
    fn head<'t>(&self, text: &'t str, word: &str) -> Option<(&'t str, &'t str)> {
        let rest = text.strip_prefix(word)?;
        if rest.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
            return None;
        }
        let i = top(rest, |c, i| c[i] == ':')?;
        Some((rest[..i].trim(), &rest[i + 1..]))
    }

    fn statement(&mut self, indent: usize) -> Result<Stmt, Stop> {
        let text = self
            .lines
            .get(self.at)
            .map(|l| l.text.clone())
            .unwrap_or_default();
        self.at += 1;
        if let Some((cond, rest)) = self.head(&text, "if") {
            let mut arms = vec![(self.expr(cond), self.suite(rest, indent)?)];
            let mut orelse = Vec::new();
            while let Some(l) = self.lines.get(self.at).filter(|l| l.indent == indent) {
                let t = l.text.clone();
                if let Some((cond, rest)) = self.head(&t, "elif") {
                    self.at += 1;
                    arms.push((self.expr(cond), self.suite(rest, indent)?));
                } else if let Some((_, rest)) = self.head(&t, "else") {
                    self.at += 1;
                    orelse = self.suite(rest, indent)?;
                    break;
                } else {
                    break;
                }
            }
            return Ok(Stmt::If(arms, orelse));
        }
        if let Some((head, rest)) = self.head(&text, "for") {
            let body = self.suite(rest, indent)?;
            let next = self.lines.get(self.at).filter(|l| l.indent == indent);
            if next.is_some_and(|l| self.head(&l.text, "else").is_some()) {
                self.at += 1;
                self.skip(indent);
                return Ok(Stmt::Unsupported("`for` with `else`".into()));
            }
            let Some(i) = top(head, |c, i| {
                c[i..].starts_with(&[' ', 'i', 'n', ' '])
                    || c[i..].starts_with(&[' ', 'i', 'n', '('])
            }) else {
                return Ok(Stmt::Unsupported("a `for` outside the subset".into()));
            };
            let Some(names) = name_list(&head[..i]) else {
                return Ok(Stmt::Unsupported("a `for` outside the subset".into()));
            };
            return Ok(Stmt::For(names, self.expr(head[i + 3..].trim()), body));
        }
        for word in [
            "while", "with", "try", "except", "finally", "def", "class", "async", "match", "else",
            "elif",
        ] {
            if self.head(&text, word).is_some() {
                self.skip(indent);
                return Ok(Stmt::Unsupported(format!("`{word}`")));
            }
        }
        Ok(self.simple(&text))
    }

    /// An expression; one outside the subset is [`Node::Unsupported`], reached or not.
    fn expr(&self, text: &str) -> Node {
        pyexpr::parse_in(text, self.names).unwrap_or_else(|e| match e {
            Stop::Unsupported(w) | Stop::Uncertain(w) => Node::Unsupported(w),
        })
    }

    fn simple(&self, text: &str) -> Stmt {
        let text = text.trim_end_matches(';').trim();
        if top(text, |c, i| c[i] == ';').is_some() {
            return Stmt::Unsupported("several statements on a line".into());
        }
        match text {
            "pass" => return Stmt::Pass,
            "break" => return Stmt::Break,
            "continue" => return Stmt::Continue,
            "return" => return Stmt::Return(None),
            _ => {}
        }
        let first = text
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            .unwrap_or_default();
        match first {
            "return" => return Stmt::Return(Some(self.tuple(text["return".len()..].trim()))),
            "import" => {
                let known = text["import".len()..].split(',').all(|m| {
                    matches!(
                        m.trim(),
                        "re" | "os" | "os.path" | "bb" | "bb.utils" | "bb.data" | "oe" | "oe.utils"
                    )
                });
                return if known {
                    Stmt::Pass
                } else {
                    Stmt::Unsupported(format!("`{text}`"))
                };
            }
            "from" | "raise" | "assert" | "del" => {
                return Stmt::Unsupported(format!("`{first}`"));
            }
            _ => {}
        }
        // `x = v`, `x += v`; `==` and the like are not assignments.
        let eq = top(text, |c, i| {
            c[i] == '='
                && c.get(i + 1) != Some(&'=')
                && !matches!(
                    i.checked_sub(1).and_then(|p| c.get(p)),
                    Some('=' | '!' | '<' | '>')
                )
        });
        if let Some(i) = eq {
            let (left, value) = (&text[..i], text[i + 1..].trim());
            if let Some(name) = left.strip_suffix('+') {
                let name = name.trim();
                return if is_name(name) {
                    Stmt::Add(name.to_string(), self.tuple(value))
                } else {
                    Stmt::Unsupported("`+=` on something other than a name".into())
                };
            }
            if left.ends_with(['-', '*', '/', '%', '&', '|', '^', ':', '@'])
                || left.contains(':') && !left.contains('[')
            {
                return Stmt::Unsupported("an assignment outside the subset".into());
            }
            if top(value, |c, i| {
                c[i] == '='
                    && c.get(i + 1) != Some(&'=')
                    && !matches!(
                        i.checked_sub(1).and_then(|p| c.get(p)),
                        Some('=' | '!' | '<' | '>')
                    )
            })
            .is_some()
            {
                return Stmt::Unsupported("a chained assignment".into());
            }
            let left = left.trim();
            let target = if is_name(left) {
                Target::Name(left.to_string())
            } else if let Some(names) = name_list(left) {
                Target::Tuple(names)
            } else if let Some((name, index)) =
                left.strip_suffix(']').and_then(|l| l.split_once('['))
                && is_name(name)
                && top(index, |c, i| c[i] == ':').is_none()
            {
                Target::Item(name.to_string(), self.expr(index))
            } else {
                return Stmt::Unsupported("an assignment outside the subset".into());
            };
            return Stmt::Assign(target, self.tuple(value));
        }
        for (method, many) in [(".append(", false), (".extend(", true)] {
            if let Some((name, rest)) = text.split_once(method)
                && is_name(name)
                && let Some(arg) = rest.strip_suffix(')')
                // The closing bracket is the call's own.
                && top(&format!("({rest}"), |c, i| i + 1 < c.len() && i > 0 && c[i - 1] == ')').is_none()
            {
                return Stmt::Append(name.to_string(), self.expr(arg), many);
            }
        }
        Stmt::Expr(self.expr(text))
    }

    /// An expression, or several with commas between them (a tuple).
    fn tuple(&self, text: &str) -> Node {
        if top(text, |c, i| c[i] == ',').is_some() {
            self.expr(&format!("({text})"))
        } else {
            self.expr(text)
        }
    }
}

impl PyDef {
    /// The function `text` defines: the `def` line and its body.
    pub fn parse(name: &str, text: &str) -> Result<PyDef, Stop> {
        let lines = lines(text)?;
        let Some(head) = lines.first() else {
            return Err(unsupported("an empty definition"));
        };
        let bad = || unsupported(format!("the definition of `{name}`"));
        let rest = head
            .text
            .strip_prefix("def ")
            .and_then(|r| r.trim_start().strip_prefix(name))
            .and_then(|r| r.trim_start().strip_prefix('('))
            .ok_or_else(bad)?;
        let close = top(rest, |c, i| c[i] == ')').ok_or_else(bad)?;
        let after = rest[close + 1..].trim_start();
        let inline = after
            .strip_prefix(':')
            .ok_or_else(|| unsupported("an annotated definition"))?;
        let mut params: Vec<(String, Option<PyVal>)> = Vec::new();
        let mut list = &rest[..close];
        while !list.trim().is_empty() {
            let end = top(list, |c, i| c[i] == ',').unwrap_or(list.len());
            let one = &list[..end];
            let (p, default) = match one.split_once('=') {
                Some((p, v)) => match pyexpr::parse_in(v, &Names::default())? {
                    Node::Lit(v) => (p, Some(v)),
                    _ => return Err(unsupported("a parameter default other than a literal")),
                },
                None => (one, None),
            };
            let p = p.trim();
            if !is_name(p) || params.iter().any(|(n, _)| n == p) {
                return Err(unsupported("parameters outside the subset"));
            }
            params.push((p.to_string(), default));
            list = list.get(end + 1..).unwrap_or_default();
        }
        // Every name assigned anywhere in the function is local in all of it.
        let mut local: BTreeSet<String> = params.iter().map(|(p, _)| p.clone()).collect();
        let mut modules = BTreeSet::new();
        for l in lines.iter().skip(1) {
            let w = words(&l.text);
            for (i, (word, next)) in w.iter().enumerate() {
                match word.as_str() {
                    "yield" | "global" | "nonlocal" | "await" => {
                        return Err(unsupported(format!("`{word}`")));
                    }
                    _ => {}
                }
                let before = i
                    .checked_sub(1)
                    .and_then(|p| w.get(p))
                    .map(|p| p.0.as_str());
                if before == Some("as") {
                    local.insert(word.clone());
                }
                if l.text.starts_with("import ") && i > 0 {
                    modules.insert(word.clone());
                }
                if l.text.starts_with("from ") && w.iter().take(i).any(|x| x.0 == "import") {
                    local.insert(word.clone());
                }
                if *next == Some(':') && l.text.contains(":=") {
                    local.insert(word.clone());
                }
            }
            if let Some(i) = l
                .text
                .starts_with("for ")
                .then(|| l.text.find(" in "))
                .flatten()
            {
                local.extend(words(&l.text[4..i]).into_iter().map(|x| x.0));
            }
            let eq = top(&l.text, |c, i| c[i] == '=');
            if let Some(i) = eq {
                // The target's names; those of an index or a condition before it do no harm.
                local.extend(
                    words(&l.text[..i])
                        .into_iter()
                        .filter(|(w, _)| {
                            !SPECIAL.contains(&w.as_str()) || l.text.starts_with(w.as_str())
                        })
                        .map(|x| x.0),
                );
            }
        }
        // `d` is the datastore throughout.
        let assigned = lines.iter().skip(1).any(|l| {
            let t = l.text.trim_start();
            t.starts_with("d =") && !t.starts_with("d ==")
                || t.starts_with("d=")
                || t.starts_with("for d ")
        });
        if assigned {
            return Err(unsupported("`d` assigned"));
        }
        if !local.remove("d")
            && lines
                .iter()
                .skip(1)
                .any(|l| words(&l.text).iter().any(|w| w.0 == "d"))
        {
            return Err(unsupported("`d` without a parameter of that name"));
        }
        let names = Names {
            local,
            re: modules.contains("re"),
        };
        let mut r = Reader {
            lines: &lines,
            at: 1,
            names: &names,
        };
        let body = if inline.trim().is_empty() {
            r.block(head.indent)?
        } else {
            vec![r.simple(inline.trim())]
        };
        if r.at < lines.len() {
            return Err(unsupported("text after the definition"));
        }
        let mut shared = BTreeSet::new();
        find_shared(&body, &mut shared);
        Ok(PyDef {
            name: name.to_string(),
            params,
            body,
            shared,
        })
    }

    /// Calls it.
    pub(super) fn call(
        &self,
        args: Vec<PyVal>,
        kwargs: Vec<(String, PyVal)>,
        env: &mut dyn Env,
    ) -> Result<PyVal, Stop> {
        let wrong = || unsupported(format!("the arguments of {}()", self.name));
        if args.len() > self.params.len() {
            return Err(wrong());
        }
        let mut locals: HashMap<String, PyVal> = HashMap::new();
        for ((p, _), v) in self.params.iter().zip(args) {
            locals.insert(p.clone(), v);
        }
        for (k, v) in kwargs {
            if !self.params.iter().any(|(p, _)| *p == k) || locals.insert(k, v).is_some() {
                return Err(wrong());
            }
        }
        for (p, default) in &self.params {
            if !locals.contains_key(p) {
                locals.insert(p.clone(), default.clone().ok_or_else(wrong)?);
            }
            if (p == "d") != (locals.get(p) == Some(&PyVal::D)) {
                return Err(unsupported(format!(
                    "{}() with the datastore under another name than `d`",
                    self.name
                )));
            }
        }
        let depth = env.depth() + 1;
        if depth > MAX_DEPTH {
            return Err(unsupported("class functions calling each other too deeply"));
        }
        let mut f = Frame {
            outer: env,
            locals,
            depth,
            steps: 0,
            inner: false,
        };
        match run(self, &self.body, &mut f) {
            Ok(Flow::Return(v)) => Ok(v),
            Ok(_) => Ok(PyVal::None),
            // Says which function, once.
            Err(Stop::Unsupported(w)) if !w.ends_with("()") => {
                Err(unsupported(format!("{w}, in {}()", self.name)))
            }
            Err(e) => Err(e),
        }
    }
}

/// Whether the value of `n` may be the very list `name` stands for.
fn gives(n: &Node, name: &str) -> bool {
    match n {
        Node::Name(x) => x == name,
        Node::List(v) | Node::Tuple(v) => v.iter().any(|n| gives(n, name)),
        Node::Comp { elt, iter, .. } => gives(elt, name) || gives(iter, name),
        Node::And(a, b) | Node::Or(a, b) => gives(a, name) || gives(b, name),
        Node::IfElse { body, orelse, .. } => gives(body, name) || gives(orelse, name),
        Node::UserCall { args, kwargs, .. } => {
            args.iter().any(|n| gives(n, name)) || kwargs.iter().any(|(_, n)| gives(n, name))
        }
        // An item of a list that holds lists.
        Node::Index(a, _) | Node::Slice(a, ..) | Node::Reversed(a) => gives(a, name),
        Node::Add(a, b) => gives(a, name) || gives(b, name),
        _ => false,
    }
}

/// Whether the value of `n` is surely a list of its own, not one another name or list has.
fn fresh(n: &Node) -> bool {
    match n {
        Node::Name(_) | Node::Index(..) | Node::Unsupported(_) => false,
        Node::And(a, b) | Node::Or(a, b) => fresh(a) && fresh(b),
        Node::IfElse { body, orelse, .. } => fresh(body) && fresh(orelse),
        // It may return an argument.
        Node::UserCall { args, kwargs, .. } => {
            args.iter().all(fresh) && kwargs.iter().all(|(_, n)| fresh(n))
        }
        _ => true,
    }
}

/// The names in `n` whose list its value may be or hold.
fn given(n: &Node, all: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    out.extend(all.iter().filter(|x| gives(n, x)).cloned());
}

fn changed(body: &[Stmt], out: &mut BTreeSet<String>) {
    for s in body {
        match s {
            Stmt::Append(n, ..) | Stmt::Add(n, _) | Stmt::Assign(Target::Item(n, _), _) => {
                out.insert(n.clone());
            }
            Stmt::If(arms, orelse) => {
                arms.iter().for_each(|(_, b)| changed(b, out));
                changed(orelse, out);
            }
            Stmt::For(_, _, b) => changed(b, out),
            _ => {}
        }
    }
}

/// The names whose list may be changed, or seen changed, through another name: changed in place
/// and given to another name, a list or a call; given a list something else has; changed while a
/// loop goes through them; or an item of what a loop goes through.
fn find_shared(body: &[Stmt], out: &mut BTreeSet<String>) {
    let mut all = BTreeSet::new();
    changed(body, &mut all);
    fn walk(body: &[Stmt], all: &BTreeSet<String>, out: &mut BTreeSet<String>) {
        for s in body {
            match s {
                Stmt::Assign(target, v) => {
                    given(v, all, out);
                    match (target, v) {
                        (Target::Name(n), v) if !fresh(v) => {
                            out.insert(n.clone());
                        }
                        (Target::Tuple(_), Node::Tuple(items)) if items.iter().all(fresh) => {}
                        (Target::Tuple(names), _) => out.extend(names.iter().cloned()),
                        _ => {}
                    }
                }
                Stmt::Append(_, v, _) | Stmt::Expr(v) => given(v, all, out),
                Stmt::Add(_, v) => given(v, all, out),
                Stmt::If(arms, orelse) => {
                    arms.iter().for_each(|(_, b)| walk(b, all, out));
                    walk(orelse, all, out);
                }
                Stmt::For(names, iter, b) => {
                    let mut inside = BTreeSet::new();
                    changed(b, &mut inside);
                    given(iter, &inside, out);
                    out.extend(names.iter().cloned());
                    walk(b, all, out);
                }
                _ => {}
            }
        }
    }
    walk(body, &all, out);
}

// ---- running ----

/// The names of a running function, or of a comprehension in one (`inner`).
pub(super) struct Frame<'a> {
    outer: &'a mut dyn Env,
    locals: HashMap<String, PyVal>,
    depth: usize,
    steps: usize,
    inner: bool,
}

impl<'a> Frame<'a> {
    /// For a comprehension: its names over those around it.
    pub(super) fn inner(outer: &'a mut dyn Env) -> Frame<'a> {
        let depth = outer.depth();
        Frame {
            outer,
            locals: HashMap::new(),
            depth,
            steps: 0,
            inner: true,
        }
    }

    pub(super) fn set(&mut self, names: &[String], v: PyVal) -> Result<(), Stop> {
        if let [one] = names {
            if size(&v) > MAX_TEXT {
                return Err(unsupported("a value too large"));
            }
            self.locals.insert(one.clone(), v);
            return Ok(());
        }
        let items = match v {
            PyVal::List(i) | PyVal::Tuple(i) if i.len() == names.len() => i,
            _ => return Err(unsupported("unpacking that does not fit")),
        };
        for (n, v) in names.iter().zip(items) {
            self.locals.insert(n.clone(), v);
        }
        Ok(())
    }
}

impl Env for Frame<'_> {
    fn get_var(&mut self, name: &str) -> Result<Option<String>, Stop> {
        self.outer.get_var(name)
    }
    fn get_var_flag(&mut self, name: &str, flag: &str) -> Result<Option<String>, Stop> {
        self.outer.get_var_flag(name, flag)
    }
    fn expand(&mut self, text: &str) -> Result<String, Stop> {
        self.outer.expand(text)
    }
    fn class_fn(&mut self, f: ClassFn) -> Result<(), Stop> {
        self.outer.class_fn(f)
    }
    fn inherits_class(&mut self, klass: &str) -> Result<bool, Stop> {
        self.outer.inherits_class(klass)
    }
    fn host(&mut self, read: HostRead) -> Result<String, Stop> {
        self.outer.host(read)
    }
    fn included(&mut self, needle: &str) -> Result<bool, Stop> {
        self.outer.included(needle)
    }
    fn class_def(&mut self, name: &str) -> Result<PyDef, Stop> {
        self.outer.class_def(name)
    }
    fn local(&mut self, name: &str) -> Option<PyVal> {
        match self.locals.get(name) {
            Some(v) => Some(v.clone()),
            None if self.inner => self.outer.local(name),
            None => None,
        }
    }
    fn depth(&self) -> usize {
        self.depth
    }
    fn step(&mut self) -> Result<(), Stop> {
        // Counted once for the whole evaluation, by the outermost frame.
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err(unsupported("too many steps"));
        }
        self.outer.step()
    }
}

enum Flow {
    Next,
    Break,
    Continue,
    Return(PyVal),
}

fn run(def: &PyDef, body: &[Stmt], f: &mut Frame<'_>) -> Result<Flow, Stop> {
    for s in body {
        f.step()?;
        match s {
            Stmt::Pass => {}
            Stmt::Break => return Ok(Flow::Break),
            Stmt::Continue => return Ok(Flow::Continue),
            Stmt::Unsupported(w) => return Err(unsupported(format!("{w} in {}()", def.name))),
            Stmt::Return(None) => return Ok(Flow::Return(PyVal::None)),
            Stmt::Return(Some(v)) => return Ok(Flow::Return(eval_node(v, f)?)),
            Stmt::Expr(v) => {
                eval_node(v, f)?;
            }
            Stmt::Assign(Target::Name(n), v) => {
                let v = eval_node(v, f)?;
                f.set(std::slice::from_ref(n), v)?;
            }
            Stmt::Assign(Target::Tuple(names), v) => {
                let v = eval_node(v, f)?;
                f.set(names, v)?;
            }
            Stmt::Assign(Target::Item(n, index), v) => {
                let v = eval_node(v, f)?;
                let index = eval_node(index, f)?;
                let mut items = own_list(def, n, f)?;
                let len = items.len() as i128;
                let slot = match index {
                    PyVal::Int(i) => usize::try_from(if i < 0 { i + len } else { i })
                        .ok()
                        .and_then(|i| items.get_mut(i)),
                    _ => None,
                };
                *slot.ok_or_else(|| unsupported("an item that is not there"))? = v;
                f.set(std::slice::from_ref(n), PyVal::List(items))?;
            }
            Stmt::Add(n, v) => {
                let old = local(n, f)?;
                let v = eval_node(v, f)?;
                let new = match (old, v) {
                    // In place, as `extend()`.
                    (PyVal::List(_), PyVal::List(more) | PyVal::Tuple(more)) => {
                        let mut items = own_list(def, n, f)?;
                        items.extend(more);
                        PyVal::List(items)
                    }
                    (old, v) => pyexpr::add(old, v)?,
                };
                f.set(std::slice::from_ref(n), new)?;
            }
            Stmt::Append(n, v, many) => {
                let v = eval_node(v, f)?;
                let mut items = own_list(def, n, f)?;
                if *many {
                    items.extend(pyexpr::items(v)?);
                } else {
                    items.push(v);
                }
                f.set(std::slice::from_ref(n), PyVal::List(items))?;
            }
            Stmt::If(arms, orelse) => {
                let mut taken = &orelse[..];
                for (cond, body) in arms {
                    if eval_node(cond, f)?.truthy()? {
                        taken = body;
                        break;
                    }
                }
                match run(def, taken, f)? {
                    Flow::Next => {}
                    other => return Ok(other),
                }
            }
            Stmt::For(names, iter, body) => {
                let iter = eval_node(iter, f)?;
                for v in pyexpr::items(iter)? {
                    f.step()?;
                    f.set(names, v)?;
                    match run(def, body, f)? {
                        Flow::Next | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                    }
                }
            }
        }
    }
    Ok(Flow::Next)
}

fn local(n: &str, f: &mut Frame<'_>) -> Result<PyVal, Stop> {
    f.local(n)
        .ok_or_else(|| unsupported(format!("`{n}` before it is set")))
}

/// The list `n` stands for, when nothing else can stand for it.
fn own_list(def: &PyDef, n: &str, f: &mut Frame<'_>) -> Result<Vec<PyVal>, Stop> {
    if def.shared.contains(n) || def.params.iter().any(|(p, _)| p == n) {
        return Err(unsupported(format!(
            "the list `{n}` changed where another name may stand for it"
        )));
    }
    match local(n, f)? {
        PyVal::List(items) => Ok(items),
        other => Err(unsupported(format!(
            "a change in place of {}",
            other.type_name()
        ))),
    }
}
