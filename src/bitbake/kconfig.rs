//! Kconfig: where a symbol is defined, what it depends on, and why a `.config` does not have
//! the value a fragment asked for.
//!
//! Reads the `Kconfig` files of an unpacked source tree from its root, following `source`, so
//! the `if` and `menu` a file is included under count. It evaluates `depends on` with the
//! values of a finished `.config`; it does not compute a configuration. An expression it
//! cannot evaluate (a `$(...)` macro) is unknown and never given as a reason.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 60;

/// One definition of a symbol (there may be several).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Definition {
    /// Relative to the source tree.
    pub file: PathBuf,
    pub line: u32,
    /// `bool`, `tristate`, `string`, `int`, `hex`, or empty when this one gives none.
    pub kind: String,
    /// Has a prompt: only then can a fragment set it.
    pub prompt: bool,
    /// `depends on` of the symbol and of every `if` and `menu` around it, and the `if` of
    /// its prompt. All must hold.
    pub depends: Vec<String>,
}

/// `select`: `by` forces the symbol to at least its own value when `condition` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Select {
    pub by: String,
    pub condition: Option<String>,
}

/// The symbols of a source tree, by name without `CONFIG_`.
#[derive(Debug, Clone, Default)]
pub struct Symbols {
    pub definitions: HashMap<String, Vec<Definition>>,
    pub selects: HashMap<String, Vec<Select>>,
    /// `source` lines whose file was not found or whose path was not resolved.
    pub missing: usize,
}

/// Reads the tree whose root file is `root` (relative), through `read`. `srcarch` is
/// `$(SRCARCH)`.
pub fn read_tree(root: &str, srcarch: &str, read: &dyn Fn(&Path) -> Option<String>) -> Symbols {
    let mut p = Parser {
        out: Symbols::default(),
        around: Vec::new(),
        srcarch,
        read,
    };
    p.file(Path::new(root), 0);
    p.out
}

struct Parser<'a> {
    out: Symbols,
    /// The conditions of the open `if`, `menu` and `choice` blocks.
    around: Vec<Vec<String>>,
    srcarch: &'a str,
    read: &'a dyn Fn(&Path) -> Option<String>,
}

/// What the attribute lines (`depends on`, a type) belong to.
enum Owner {
    None,
    Symbol(String, Definition),
    /// The innermost open block.
    Block,
}

impl Parser<'_> {
    fn file(&mut self, path: &Path, depth: usize) {
        let Some(text) = (depth < MAX_DEPTH).then(|| (self.read)(path)).flatten() else {
            self.out.missing += 1;
            return;
        };
        let opened = self.around.len();
        let mut owner = Owner::None;
        // The indentation of a help text, once its first line is seen.
        let mut help: Option<Option<usize>> = None;
        let mut lines = text.lines().enumerate();
        while let Some((i, raw)) = lines.next() {
            let indent = indentation(raw);
            if let Some(h) = &mut help {
                if raw.trim().is_empty() {
                    continue;
                }
                match h {
                    None if indent > 0 => {
                        *h = Some(indent);
                        continue;
                    }
                    Some(n) if indent >= *n => continue,
                    _ => help = None,
                }
            }
            let mut line = raw.trim().to_string();
            while line.ends_with('\\') {
                line.pop();
                match lines.next() {
                    Some((_, l)) => line.push_str(l.trim()),
                    None => break,
                }
            }
            let line = strip_comment(&line);
            let (word, rest) = match line.split_once(char::is_whitespace) {
                Some((w, r)) => (w, r.trim()),
                None => (line, ""),
            };
            match word {
                "config" | "menuconfig" => {
                    self.close(&mut owner);
                    owner = Owner::Symbol(
                        rest.to_string(),
                        Definition {
                            file: path.to_path_buf(),
                            line: u32::try_from(i + 1).unwrap_or(u32::MAX),
                            ..Definition::default()
                        },
                    );
                }
                "if" => {
                    self.close(&mut owner);
                    self.around.push(vec![rest.to_string()]);
                }
                "menu" | "choice" => {
                    self.close(&mut owner);
                    self.around.push(Vec::new());
                    owner = Owner::Block;
                }
                "endif" | "endmenu" | "endchoice" => {
                    self.close(&mut owner);
                    if self.around.len() > opened {
                        self.around.pop();
                    }
                }
                "comment" | "mainmenu" => self.close(&mut owner),
                "source" | "rsource" | "osource" | "orsource" => {
                    self.close(&mut owner);
                    self.source(word, rest, path, depth);
                }
                "help" | "---help---" => help = Some(None),
                "depends" => {
                    let e = rest.strip_prefix("on").unwrap_or(rest).trim().to_string();
                    match &mut owner {
                        Owner::Symbol(_, d) => d.depends.push(e),
                        Owner::Block => {
                            if let Some(b) = self.around.last_mut() {
                                b.push(e);
                            }
                        }
                        Owner::None => {}
                    }
                }
                "bool" | "tristate" | "string" | "int" | "hex" | "def_bool" | "def_tristate"
                | "prompt" => {
                    if let Owner::Symbol(_, d) = &mut owner {
                        match word {
                            "prompt" => {}
                            w => d.kind = w.trim_start_matches("def_").to_string(),
                        }
                        if !word.starts_with("def_")
                            && let Some(after) = after_quoted(rest)
                        {
                            d.prompt = true;
                            if let Some(c) = after.strip_prefix("if ") {
                                d.depends.push(c.trim().to_string());
                            }
                        }
                    }
                }
                "select" => {
                    if let Owner::Symbol(by, _) = &owner {
                        let (target, condition) = match rest.split_once(" if ") {
                            Some((t, c)) => (t.trim(), Some(c.trim().to_string())),
                            None => (rest, None),
                        };
                        self.out
                            .selects
                            .entry(target.to_string())
                            .or_default()
                            .push(Select {
                                by: by.clone(),
                                condition,
                            });
                    }
                }
                _ => {}
            }
        }
        self.close(&mut owner);
        self.around.truncate(opened);
    }

    /// Records the symbol whose attributes end here.
    fn close(&mut self, owner: &mut Owner) {
        if let Owner::Symbol(name, mut d) = std::mem::replace(owner, Owner::None) {
            let mut all: Vec<String> = self.around.iter().flatten().cloned().collect();
            all.append(&mut d.depends);
            d.depends = all;
            self.out.definitions.entry(name).or_default().push(d);
        }
    }

    fn source(&mut self, word: &str, rest: &str, from: &Path, depth: usize) {
        let name = rest
            .trim_matches('"')
            .replace("$(SRCARCH)", self.srcarch)
            .replace("$SRCARCH", self.srcarch)
            .replace("$(srctree)/", "");
        if name.contains(['$', '*', '?']) {
            self.out.missing += 1;
            return;
        }
        let path = match (word.contains('r') && word != "source", from.parent()) {
            (true, Some(dir)) if word.starts_with('r') || word == "orsource" => dir.join(name),
            _ => PathBuf::from(name),
        };
        if word.starts_with('o') && (self.read)(&path).is_none() {
            return;
        }
        self.file(&path, depth + 1);
    }
}

fn indentation(line: &str) -> usize {
    let mut n = 0;
    for c in line.chars() {
        match c {
            ' ' => n += 1,
            '\t' => n = (n / 8 + 1) * 8,
            _ => break,
        }
    }
    n
}

/// `line` without a `# comment` outside quotes.
fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '#') => return line[..i].trim_end(),
            _ => {}
        }
    }
    line
}

/// What follows the quoted text `s` starts with; `None` when it does not start with one.
fn after_quoted(s: &str) -> Option<&str> {
    let q = s.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let end = s[1..].find(q)?;
    Some(s[end + 2..].trim())
}

/// The values of a `.config`, by name without `CONFIG_`. One that is absent is `n`.
pub type Values = BTreeMap<String, String>;

const N: u8 = 0;
const Y: u8 = 2;

fn tri(value: &str) -> Option<u8> {
    match value {
        "n" | "" => Some(N),
        "m" => Some(1),
        "y" => Some(Y),
        _ => None,
    }
}

fn tri_name(v: u8) -> &'static str {
    match v {
        N => "n",
        1 => "m",
        _ => "y",
    }
}

/// The value of a Kconfig expression: 0 (n), 1 (m) or 2 (y); `None` when it has a part that
/// cannot be evaluated and that decides the result.
pub fn evaluate(expr: &str, values: &Values) -> Option<u8> {
    let tokens = tokens(expr);
    let mut e = Expr {
        tokens: &tokens,
        at: 0,
        values,
    };
    let v = e.or()?;
    if e.at == tokens.len() { v } else { None }
}

fn tokens(s: &str) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let two: String = c[i..(i + 2).min(c.len())].iter().collect();
        if c[i].is_whitespace() {
            i += 1;
        } else if ["&&", "||", "!=", "<=", ">="].contains(&two.as_str()) {
            out.push(two);
            i += 2;
        } else if two == "$(" {
            // A macro, to its closing parenthesis: one token nothing can evaluate.
            let mut depth = 0;
            let start = i;
            while i < c.len() {
                match c[i] {
                    '(' => depth += 1,
                    ')' => depth -= 1,
                    _ => {}
                }
                i += 1;
                if depth == 0 && i > start + 1 {
                    break;
                }
            }
            out.push(c[start..i].iter().collect());
        } else if c[i] == '"' || c[i] == '\'' {
            let end = (i + 1..c.len()).find(|j| c[*j] == c[i]).unwrap_or(c.len());
            out.push(format!("\"{}", c[i + 1..end].iter().collect::<String>()));
            i = end + 1;
        } else if "!=()<>".contains(c[i]) {
            out.push(c[i].to_string());
            i += 1;
        } else {
            let start = i;
            while i < c.len() && !c[i].is_whitespace() && !"!=()<>&|".contains(c[i]) {
                i += 1;
            }
            if i == start {
                i += 1;
            }
            out.push(c[start..i].iter().collect());
        }
    }
    out
}

/// The outer `Option` is the syntax, the inner one whether the value is known.
struct Expr<'a> {
    tokens: &'a [String],
    at: usize,
    values: &'a Values,
}

impl Expr<'_> {
    fn take(&mut self, t: &str) -> bool {
        let hit = self.tokens.get(self.at).is_some_and(|x| x == t);
        self.at += usize::from(hit);
        hit
    }

    fn or(&mut self) -> Option<Option<u8>> {
        let mut v = self.and()?;
        while self.take("||") {
            let w = self.and()?;
            v = match (v, w) {
                (Some(Y), _) | (_, Some(Y)) => Some(Y),
                (Some(a), Some(b)) => Some(a.max(b)),
                _ => None,
            };
        }
        Some(v)
    }

    fn and(&mut self) -> Option<Option<u8>> {
        let mut v = self.not()?;
        while self.take("&&") {
            let w = self.not()?;
            v = match (v, w) {
                (Some(N), _) | (_, Some(N)) => Some(N),
                (Some(a), Some(b)) => Some(a.min(b)),
                _ => None,
            };
        }
        Some(v)
    }

    fn not(&mut self) -> Option<Option<u8>> {
        if self.take("!") {
            return Some(self.not()?.map(|v| Y - v));
        }
        if self.take("(") {
            let v = self.or()?;
            return self.take(")").then_some(v);
        }
        let a = self.text()?;
        for (op, f) in [
            ("=", (|a, b| a == b) as fn(&str, &str) -> bool),
            ("!=", |a, b| a != b),
        ] {
            if self.take(op) {
                let b = self.text()?;
                return Some(match (a, b) {
                    (Some(a), Some(b)) => Some(if f(&a, &b) { Y } else { N }),
                    _ => None,
                });
            }
        }
        if self
            .tokens
            .get(self.at)
            .is_some_and(|t| ["<", ">", "<=", ">="].contains(&t.as_str()))
        {
            self.at += 1;
            self.text()?;
            return Some(None);
        }
        Some(a.and_then(|a| tri(&a)))
    }

    /// The text of a symbol or constant; the inner `None` for a macro.
    fn text(&mut self) -> Option<Option<String>> {
        let t = self.tokens.get(self.at)?;
        self.at += 1;
        if ["&&", "||", "!", "=", "!=", "(", ")", "<", ">", "<=", ">="].contains(&t.as_str()) {
            return None;
        }
        Some(if t.contains('$') {
            None
        } else if let Some(s) = t.strip_prefix('"') {
            Some(s.to_string())
        } else if matches!(t.as_str(), "y" | "m" | "n")
            || t.starts_with(|c: char| c.is_ascii_digit())
        {
            Some(t.clone())
        } else {
            let v = self.values.get(t).map_or("n", String::as_str);
            Some(v.trim_matches('"').to_string())
        })
    }
}

/// `a && (b || c) && d` at its top-level `&&`.
fn conjuncts(expr: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut depth = 0;
    let mut chars = expr.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            '&' if depth == 0 && chars.peek() == Some(&'&') => {
                chars.next();
                out.push(String::new());
                continue;
            }
            // `a || b && c`: the parts do not stand alone.
            '|' if depth == 0 => return vec![expr.trim().to_string()],
            _ => {}
        }
        if let Some(last) = out.last_mut() {
            last.push(c);
        }
    }
    out.iter().map(|s| s.trim().to_string()).collect()
}

/// An expression with the values of the symbols in it: `NET && !FOO (NET=y, FOO=m)`.
fn with_values(expr: &str, values: &Values) -> String {
    let mut seen: Vec<String> = Vec::new();
    for t in tokens(expr) {
        let symbol = t.starts_with(|c: char| c.is_ascii_alphanumeric())
            && !matches!(t.as_str(), "y" | "m" | "n")
            && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !t.bytes().all(|b| b.is_ascii_digit());
        if symbol {
            let v = values.get(&t).map_or("n", String::as_str);
            let s = format!("{t}={v}");
            if !seen.contains(&s) {
                seen.push(s);
            }
        }
    }
    format!("{expr} ({})", seen.join(", "))
}

/// Why `.config` does not have `wanted` for `name` (without `CONFIG_`), as far as the
/// definitions show. `None`: no reason found.
pub fn why_not(symbols: &Symbols, values: &Values, name: &str, wanted: &str) -> Option<String> {
    let Some(defs) = symbols.definitions.get(name) else {
        return Some(if symbols.missing == 0 {
            "no Kconfig file of this source defines it: misspelt, renamed or removed".into()
        } else {
            "not found in the Kconfig files read: misspelt, renamed, removed, or of another architecture".into()
        });
    };
    let actual = values.get(name).map_or("n", String::as_str);
    // Forced on: a select does not ask for dependencies.
    if let (Some(w), Some(a)) = (tri(wanted), tri(actual))
        && a > w
    {
        let by: Vec<&str> = symbols
            .selects
            .get(name)
            .into_iter()
            .flatten()
            .filter(|s| {
                let on = values.get(&s.by).and_then(|v| tri(v)).unwrap_or(N);
                let holds = s
                    .condition
                    .as_ref()
                    .is_none_or(|c| evaluate(c, values).is_some_and(|v| v > N));
                on > N && holds
            })
            .map(|s| s.by.as_str())
            .collect();
        if !by.is_empty() {
            let more = by.len().saturating_sub(3);
            let mut s = format!("selected by {}", by[..by.len() - more].join(", "));
            if more > 0 {
                s.push_str(&format!(" and {more} more"));
            }
            return Some(s);
        }
    }
    if defs.iter().all(|d| !d.prompt) {
        return Some(
            "has no prompt: a fragment cannot set it, only a default or a select of another option"
                .into(),
        );
    }
    let want = tri(wanted).unwrap_or(Y).max(1);
    let mut reasons = Vec::new();
    for d in defs.iter().filter(|d| d.prompt) {
        // `y` for a bool needs only `m` of what it depends on.
        let need = if d.kind == "tristate" { want } else { 1 };
        let mut unknown = false;
        let unmet: Vec<String> = d
            .depends
            .iter()
            .flat_map(|e| conjuncts(e))
            .filter(|c| match evaluate(c, values) {
                Some(v) => v < need,
                None => {
                    unknown = true;
                    false
                }
            })
            .collect();
        if unmet.is_empty() {
            if unknown {
                return Some(
                    "depends on an expression that is not evaluated here (a $(...) macro)".into(),
                );
            }
            return None;
        }
        let mut seen = Vec::new();
        for c in unmet {
            let t = format!("depends on {}", with_values(&c, values));
            if !seen.contains(&t) {
                seen.push(t);
            }
        }
        reasons.push(seen.join(" and "));
    }
    let limited = tri(wanted) == Some(Y) && actual == "m";
    (!reasons.is_empty()).then(|| {
        let r = reasons.join("; or ");
        if limited {
            format!("limited to {}: {r}", tri_name(1))
        } else {
            r
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(list: &[(&str, &str)]) -> Values {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn expressions() {
        let v = values(&[("A", "y"), ("M", "m"), ("S", "\"arm\"")]);
        for (e, want) in [
            ("A", Some(2)),
            ("M && A", Some(1)),
            ("!M", Some(1)),
            ("!A || B", Some(0)),
            ("(A || B) && !B", Some(2)),
            ("M!=n", Some(2)),
            ("B = n", Some(2)),
            ("S = \"arm\"", Some(2)),
            ("$(cc-option,-x (y)) && A", None),
            ("$(cc-option,-x) || A", Some(2)),
            ("A &&", None),
        ] {
            assert_eq!(evaluate(e, &v), want, "{e}");
        }
    }

    fn tree(main: &'static str, net: &'static str) -> Symbols {
        read_tree("Kconfig", "x86", &move |p: &Path| match p.to_str() {
            Some("Kconfig") => Some(main.to_string()),
            Some("arch/x86/Kconfig") => Some("config X86\n\tdef_bool y\n".into()),
            Some("net/Kconfig") => Some(net.to_string()),
            _ => None,
        })
    }

    #[test]
    fn a_file_inherits_the_conditions_it_is_included_under() {
        let s = tree(
            "source \"arch/$(SRCARCH)/Kconfig\"\nif NET\nsource \"net/Kconfig\"\nendif\nconfig LAST\n\tbool \"last\"\n",
            "menu \"things\"\n\tdepends on INET # why\nconfig WIFI\n\ttristate \"wifi\" if EXPERT\n\
             \tdepends on PCI || \\\n\t\tUSB\n\tselect CRC if PCI\n\thelp\n\t  It\n\t  depends on NOTHING\n\n\t  config FAKE\nendmenu\n",
        );
        assert_eq!(s.missing, 0);
        let d = &s.definitions["WIFI"][0];
        assert_eq!(d.depends, ["NET", "INET", "EXPERT", "PCI || USB"]);
        assert!(d.prompt && d.kind == "tristate" && d.line == 3);
        assert!(!s.definitions.contains_key("FAKE"));
        assert!(s.definitions["LAST"][0].depends.is_empty());
        assert!(!s.definitions["X86"][0].prompt);
        assert_eq!(s.selects["CRC"][0].by, "WIFI");
    }

    #[test]
    fn reasons() {
        let s = tree(
            "config A\n\ttristate \"a\"\n\tdepends on B && (C || D)\nconfig B\n\ttristate \"b\"\n\
             config H\n\tbool\nconfig F\n\tbool \"f\"\n\tselect G\nconfig G\n\tbool \"g\"\n",
            "",
        );
        let why = |v: &[(&str, &str)], n: &str, w: &str| why_not(&s, &values(v), n, w);
        assert_eq!(
            why(&[("B", "y")], "A", "y").unwrap(),
            "depends on (C || D) (C=n, D=n)"
        );
        assert_eq!(
            why(&[("A", "m"), ("B", "m"), ("C", "y")], "A", "y").unwrap(),
            "limited to m: depends on B (B=m)"
        );
        assert!(why(&[], "H", "y").unwrap().contains("no prompt"));
        assert!(why(&[], "NOPE", "y").unwrap().contains("misspelt"));
        assert_eq!(
            why(&[("F", "y"), ("G", "y")], "G", "n").unwrap(),
            "selected by F"
        );
        assert_eq!(why(&[("B", "y"), ("C", "y")], "A", "y"), None);
    }
}
