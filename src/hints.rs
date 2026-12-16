//! Tool calls named in notes and errors, as shell commands.
//!
//! The tools write a follow-up the way an MCP client calls it: `scaffold kind=bbappend
//! name=curl options={"set":{...}}`, `slice handle=h:12 page=2`, `show=unmet`. Printed by a
//! command, the same text names the command: `sous-chef scaffold bbappend curl --option
//! 'set={...}'`. Names and values are checked against the tool's argument schema, so text
//! that only looks like a call (a `;name=tarball` in a `SRC_URI`) stays as it is.

use rmcp::model::JsonObject;
use serde_json::Value;

use crate::mcp;
use crate::query_cli::{COMMANDS, Kind, ToolCommand, kind_of, option_name, properties};

/// A command and its tool's arguments.
struct Known {
    command: &'static ToolCommand,
    props: JsonObject,
    required: Vec<String>,
}

fn known(tool: &str) -> Option<Known> {
    let command = COMMANDS.iter().find(|c| c.tool == tool)?;
    let (props, required) = properties(mcp::find_tool(tool)?);
    Some(Known {
        command,
        props,
        required,
    })
}

/// `text`, the answer of the command `tool`, with the calls in its notes as commands.
pub fn as_commands(tool: &str, text: &str) -> String {
    let own = known(tool);
    let mut files = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        // A scaffold's files follow: their text is not ours.
        files |= line.starts_with("--- ");
        let note = [
            "note: ",
            "warning: ",
            "dry run: ",
            "change it: ",
            "slice handle=",
        ]
        .iter()
        .any(|p| line.starts_with(p));
        if files {
            out.push_str(line);
        } else if note {
            if line.starts_with("slice handle=") {
                out.push_str("more: ");
            }
            out.push_str(&sentence(own.as_ref(), line));
        } else {
            out.push_str(&handles(line));
        }
    }
    out
}

/// The message of an error of the command `tool`, likewise.
pub fn error(tool: &str, message: &str) -> String {
    sentence(known(tool).as_ref(), message)
}

/// Only `slice handle=h:...`, which no metadata holds.
fn handles(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(i) = rest.find("slice handle=h:") {
        let (before, at) = rest.split_at(i);
        out.push_str(before);
        match call(at) {
            Some((text, len)) => {
                out.push_str(&text);
                rest = &at[len..];
            }
            None => {
                out.push_str("slice");
                rest = &at["slice".len()..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn sentence(own: Option<&Known>, line: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < line.len() {
        let rest = &line[i..];
        let starts = i == 0 || line[..i].ends_with([' ', '(', '`', '\t']);
        if starts && !line[..i].ends_with("sous-chef ") {
            let found = call(rest).or_else(|| own.and_then(|o| own_argument(o, rest)));
            if let Some((text, len)) = found {
                out.push_str(&text);
                i += len;
                continue;
            }
        }
        let Some(c) = rest.chars().next() else { break };
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// `name=value` at the start of `text`: the name, the value and the length.
fn argument(text: &str) -> Option<(&str, &str, usize)> {
    let eq = text.find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))?;
    if eq == 0 || !text[eq..].starts_with('=') {
        return None;
    }
    let value = &text[eq + 1..];
    let end = match value.chars().next()? {
        '{' => json_end(value)?,
        '<' => value.find('>')? + 1,
        _ => {
            let end = value
                .find(|c: char| c.is_whitespace() || "`;,)]".contains(c))
                .unwrap_or(value.len());
            value[..end].trim_end_matches(['.', ':']).len()
        }
    };
    (end > 0).then(|| (&text[..eq], &value[..end], eq + 1 + end))
}

/// The length of the JSON object `text` starts with.
fn json_end(text: &str) -> Option<usize> {
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for (i, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => depth += 1,
            '}' if !quoted => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// `tool name=value ...` at the start of `text`, with ` | name=value` alternatives, as a
/// command, and its length.
fn call(text: &str) -> Option<(String, usize)> {
    let end = text.find(' ')?;
    let k = known(&text[..end])?;
    let mut given = Vec::new();
    let mut len = end;
    while let Some((name, value, n)) = text[len..].strip_prefix(' ').and_then(argument) {
        if !k.props.contains_key(name) {
            break;
        }
        given.push((name, value));
        len += 1 + n;
    }
    if given.is_empty() {
        return None;
    }
    let mut others = Vec::new();
    while let Some((name, value, n)) = text[len..].strip_prefix(" | ").and_then(argument) {
        if !k.props.contains_key(name) {
            break;
        }
        others.push(option(&k, name, value));
        len += 3 + n;
    }
    let mut out = command(&k, &given);
    if !others.is_empty() {
        out.push_str(&format!(" (or {})", others.join(", ")));
    }
    Some((out, len))
}

/// An argument of the running command alone: `show=unmet`, `write=true`, `name=<variable>`,
/// "pass `version`", "(option `summary`)".
fn own_argument(own: &Known, text: &str) -> Option<(String, usize)> {
    let word = |prefix: &str| {
        let r = text.strip_prefix(prefix)?;
        let end = r.find('`')?;
        let w = &r[..end];
        (!w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
        .then_some((w, prefix.len() + end + 1))
    };
    let has_options = own.props.contains_key("options");
    if let Some((w, n)) = word("pass `") {
        return match own.props.get(w) {
            Some(_) if own.command.positional.contains(&w) => {
                Some((format!("give {}", w.to_uppercase()), n))
            }
            Some(_) => Some((format!("pass `--{}`", option_name(w)), n)),
            None if has_options => Some((format!("pass `--option {w}=...`"), n)),
            None => None,
        };
    }
    if has_options && let Some((w, n)) = word("option `") {
        return Some((format!("`--option {w}=...`"), n));
    }
    // `compare` takes `-` there.
    if own.command.required.contains(&"recipe") && text.starts_with("omit recipe") {
        return Some(("give - as RECIPE".into(), "omit recipe".len()));
    }
    // Only `var` has it; other commands refer to it.
    if own.command.tool != "var"
        && let Some(r) = text.strip_prefix("authoritative=true")
    {
        let with = r.strip_prefix(" with var").unwrap_or(r);
        return Some((
            "sous-chef var NAME --authoritative".into(),
            text.len() - with.len(),
        ));
    }
    let (name, value, n) = argument(text)?;
    let p = own.props.get(name)?;
    let listed = p
        .get("enum")
        .and_then(Value::as_array)
        .is_some_and(|l| l.iter().any(|v| v == value));
    if !(listed || value.starts_with('<') || kind_of(p) == Kind::Switch && value == "true") {
        return None;
    }
    let out = if own.command.positional.contains(&name) {
        command(own, &[(name, value)])
    } else {
        option(own, name, value)
    };
    Some((out, n))
}

fn command(k: &Known, given: &[(&str, &str)]) -> String {
    let mut out = format!("sous-chef {}", k.command.tool);
    let value = |name: &str| given.iter().find(|g| g.0 == name).map(|g| g.1);
    let last = k
        .command
        .positional
        .iter()
        .rposition(|p| value(p).is_some());
    for (i, p) in k.command.positional.iter().enumerate() {
        let must = k.command.required.contains(p) || k.required.iter().any(|r| r == p);
        match value(p) {
            Some(v) => out.push_str(&format!(" {}", quoted(v))),
            None if must => out.push_str(&format!(" {}", p.to_uppercase())),
            // Left out, but another follows.
            None if last.is_some_and(|l| i < l) => out.push_str(" -"),
            None => {}
        }
    }
    for (name, v) in given {
        if !k.command.positional.contains(name) {
            out.push_str(&format!(" {}", option(k, name, v)));
        }
    }
    out
}

fn option(k: &Known, name: &str, value: &str) -> String {
    let name_on_line = match name {
        "budget_tokens" => "budget".into(),
        n => option_name(n),
    };
    match k.props.get(name).map(kind_of) {
        Some(Kind::Switch) => format!("--{name_on_line}"),
        Some(Kind::Object) => match serde_json::from_str::<JsonObject>(value) {
            Ok(o) => o
                .iter()
                .map(|(key, v)| {
                    let v = match v {
                        Value::String(s) => s.clone(),
                        v => v.to_string(),
                    };
                    format!("--{name_on_line} {}", quoted(&format!("{key}={v}")))
                })
                .collect::<Vec<_>>()
                .join(" "),
            // `options={"set": ...}`: a form, not JSON.
            Err(_) => {
                let inner = value.trim_start_matches('{').trim_end_matches('}');
                match inner.split_once(':') {
                    Some((key, v)) => format!(
                        "--{name_on_line} {}={}",
                        key.trim().trim_matches('"'),
                        v.trim()
                    ),
                    None => format!("--{name_on_line} {}", quoted(value)),
                }
            }
        },
        _ => format!("--{name_on_line} {}", quoted(value)),
    }
}

/// `s` as one word of a shell; a placeholder (`<name>`) is to be replaced and stays bare.
fn quoted(s: &str) -> String {
    let placeholder = s.starts_with('<') && s.find('>') == Some(s.len() - 1);
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c);
    if placeholder || !s.is_empty() && s.chars().all(plain) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn calls_become_commands() {
        for (tool, from, to) in [
            (
                "log",
                "slice handle=h:12 failures=true | grep=RE | lines=A-B",
                "more: sous-chef slice h:12 --failures (or --grep RE, --lines A-B)",
            ),
            (
                "scaffold",
                r#"note: scaffold: scaffold kind=bbappend name=curl layer=meta-demo options={"set":{"<VARIABLE>:append":" ..."}}"#,
                r#"note: scaffold: sous-chef scaffold bbappend curl --in-layer meta-demo --option 'set={"<VARIABLE>:append":" ..."}'"#,
            ),
            (
                "kconfig",
                r#"change it: scaffold kind=bbappend name=linux-yocto options={"files":[{"name":"<name>.cfg","content":"CONFIG_A=<value>\n"}]}"#,
                r#"change it: sous-chef scaffold bbappend linux-yocto --option 'files=[{"content":"CONFIG_A=<value>\n","name":"<name>.cfg"}]'"#,
            ),
            (
                "scaffold",
                "note: by hand; scaffold kind=bbappend refuses X in `set` (`scaffold kind=bbappend name=img options={\"set\": ...}` creates it)",
                "note: by hand; sous-chef scaffold bbappend refuses X in `set` (`sous-chef scaffold bbappend img --option set=...` creates it)",
            ),
            (
                "scaffold",
                "dry run: nothing written; call again with write=true to create 1 file",
                "dry run: nothing written; call again with --write to create 1 file",
            ),
            (
                "scaffold",
                "note: pass `version` to choose, or pass `category`; supply X (option `sha256sum`)",
                "note: pass `--recipe-version` to choose, or pass `--option category=...`; supply X (`--option sha256sum=...`)",
            ),
            (
                "kconfig",
                "note: the configuration is x; show=unmet lists the rest (recipe show=outline lists them)",
                "note: the configuration is x; --show unmet lists the rest (sous-chef recipe NAME --show outline lists them)",
            ),
            (
                "devicetree",
                "note: tree=<tree> lists the files; node=<node> shows a node",
                "note: --tree <tree> lists the files; sous-chef devicetree <node> shows a node",
            ),
            (
                "compare",
                "note: name=<variable> shows every one; omit recipe to list them",
                "note: sous-chef compare RECIPE <variable> shows every one; give - as RECIPE to list them",
            ),
            (
                "var",
                "note: 1 value was not evaluated; use authoritative=true",
                "note: 1 value was not evaluated; use --authoritative",
            ),
            (
                "overrides",
                "warning: may be wrong; use authoritative=true with var",
                "warning: may be wrong; use sous-chef var NAME --authoritative",
            ),
            (
                "var",
                "applied\tvery long ... [+900 chars; slice handle=h:ab12]",
                "applied\tvery long ... [+900 chars; sous-chef slice h:ab12]",
            ),
        ] {
            assert_eq!(as_commands(tool, from), to);
        }
    }

    #[test]
    fn other_text_stays() {
        for (tool, text) in [
            (
                "var",
                "final: \"https://x/y.tar.gz;name=tarball name=<b> flags=true\"\n",
            ),
            ("var", "note: SRC_URI is `a;name=tarball name=x`\n"),
            ("var", "applied\tA = \"scaffold kind=bbappend\"\n"),
            ("var", "note: bitbake op=status job=3 shows it\n"),
            ("scaffold", "--- create a:b\nnote: write=true\n"),
            ("log", "note: use `sous-chef slice h:1`\n"),
            ("status", "note: 100 % größer = gut\n"),
        ] {
            assert_eq!(as_commands(tool, text), text);
        }
    }

    #[test]
    fn errors_too() {
        assert_eq!(
            error("scaffold", "ambiguous category; pass `category` (a name)"),
            "ambiguous category; pass `--option category=...` (a name)"
        );
        assert_eq!(
            error("image", "show=why needs package"),
            "--show why needs package"
        );
    }
}
