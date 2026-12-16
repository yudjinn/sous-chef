//! What a person at a terminal sees instead of the tab-separated text.
//!
//! [`pretty`] works on the text a tool returned ([`crate::render`]), so a tool has one text
//! form and needs no second renderer: consecutive lines with the same number of tabs are a
//! table, header first; any other line is prose. Nothing is left out or reworded, only laid
//! out: columns are aligned and long cells wrap inside their column; a table with more
//! columns than the terminal has room for is written as one block per row, which leaves out
//! only the `-` of an empty cell. Only a few exceptionally long pointers are ever broken. Output that is not a terminal
//! never comes here, so scripts keep the documented format.

use std::io::IsTerminal;

/// Columns are separated by this much space.
const GAP: usize = 2;
/// No column is made narrower than this by wrapping.
const MIN_COLUMN: usize = 12;
/// A word longer than this (a URL, a long list without spaces) may be broken; a shorter one
/// is kept whole, so a column is at least as wide as its longest one.
const MAX_WORD: usize = 28;

/// How to lay out: the width to fit (none: as wide as needed) and whether to colour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    pub width: Option<usize>,
    pub color: bool,
}

impl Style {
    /// The style for stdout: the terminal's width, and colour unless `NO_COLOR` is set or
    /// `TERM` is `dumb`. Not a terminal: `COLUMNS` if set, no colour.
    pub fn stdout() -> Style {
        let tty = is_terminal();
        let columns = || std::env::var("COLUMNS").ok()?.parse().ok();
        let width = if tty {
            terminal_size::terminal_size().map(|(w, _)| usize::from(w.0))
        } else {
            None
        };
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
            || std::env::var_os("TERM").is_some_and(|t| t == "dumb");
        Style {
            width: width.or_else(columns).filter(|w| *w > 0),
            color: tty && !no_color,
        }
    }
}

/// Whether stdout is a terminal.
pub fn is_terminal() -> bool {
    std::io::stdout().is_terminal()
}

/// `text` (a tool's text output) laid out for a person.
pub fn pretty(text: &str, style: Style) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let tabs = |l: &str| l.matches('\t').count();
    let mut out = String::new();
    let mut i = 0;
    while i < lines.len() {
        let n = tabs(lines[i]);
        let mut end = i + 1;
        while n > 0 && end < lines.len() && tabs(lines[end]) == n {
            end += 1;
        }
        if end - i > 1 {
            table(&lines[i..end], style, &mut out);
        } else {
            prose(lines[i], style, &mut out);
        }
        i = end;
    }
    out
}

const BOLD: &str = "1";
const DIM: &str = "2";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const CYAN: &str = "36";

fn paint(s: &str, code: &str, style: Style) -> String {
    if style.color && !s.is_empty() && !code.is_empty() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// Control characters out of a file or a log must not reach the terminal.
fn printable(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' => ' ',
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// The colour of a word that states a result, whole cells only.
fn word_color(cell: &str) -> &'static str {
    match cell {
        "applied" | "active" | "ok" | "ready" => GREEN,
        "inactive" | "shadowed" | "removed" | "-" | "info" => DIM,
        "error" | "missing" => RED,
        "warning" => YELLOW,
        _ => "",
    }
}

/// Whether a column holds pointers, by its header.
fn is_pointer_column(header: &str) -> bool {
    matches!(header, "loc" | "pointer" | "via" | "file" | "from" | "to")
}

fn table(lines: &[&str], style: Style, out: &mut String) {
    let rows: Vec<Vec<Vec<String>>> = lines
        .iter()
        .map(|l| {
            l.split('\t')
                .map(|c| {
                    crate::render::unescape_cell(c)
                        .split('\n')
                        .map(printable)
                        .collect()
                })
                .collect()
        })
        .collect();
    let columns = rows[0].len();
    let widest = |c: usize, f: &dyn Fn(&str) -> usize| {
        rows.iter()
            .flat_map(|r| r[c].iter().map(|l| f(l)))
            .max()
            .unwrap_or(0)
    };
    let natural: Vec<usize> = (0..columns)
        .map(|c| widest(c, &|l| l.chars().count()))
        .collect();
    let pointers: Vec<bool> = rows[0]
        .iter()
        .map(|h| is_pointer_column(h.first().map_or("", String::as_str)))
        .collect();
    let widths = match style.width {
        None => natural,
        Some(w) => {
            let floor: Vec<usize> = (0..columns)
                .map(|c| {
                    let word = usual_word(&rows, c);
                    let word = if pointers[c] {
                        word
                    } else {
                        word.min(MAX_WORD)
                    };
                    word.max(MIN_COLUMN).min(natural[c])
                })
                .collect();
            match fit(&natural, &floor, w.saturating_sub(GAP * (columns - 1))) {
                Some(widths) => widths,
                None => return blocks(&rows, w, style, out),
            }
        }
    };
    for (n, row) in rows.iter().enumerate() {
        let cells: Vec<Vec<String>> = row
            .iter()
            .zip(&widths)
            .map(|(cell, w)| cell.iter().flat_map(|l| wrap(l, *w)).collect())
            .collect();
        let height = cells.iter().map(Vec::len).max().unwrap_or(1);
        for y in 0..height {
            let mut line = String::new();
            let mut pad = 0;
            for (c, cell) in cells.iter().enumerate() {
                let s = cell.get(y).map_or("", String::as_str);
                let code = if n == 0 {
                    BOLD
                } else if cell.len() == 1 && !word_color(s).is_empty() {
                    word_color(s)
                } else if pointers[c] && row[c].concat().contains([':', '/']) {
                    CYAN
                } else {
                    ""
                };
                if !s.is_empty() {
                    line.push_str(&" ".repeat(pad));
                    line.push_str(&paint(s, code, style));
                    pad = 0;
                }
                pad += widths[c].saturating_sub(s.chars().count()) + GAP;
            }
            out.push_str(&line);
            out.push('\n');
        }
    }
}

/// The longest word of column `c`, not counting the one row in ten with the longest: a few
/// extreme cells are broken rather than set the width for all.
fn usual_word(rows: &[Vec<Vec<String>>], c: usize) -> usize {
    let mut longest: Vec<usize> = rows
        .iter()
        .map(|r| {
            r[c].iter()
                .flat_map(|l| l.split(' '))
                .map(|w| w.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    longest.sort_unstable();
    longest[(longest.len() - 1) - longest.len() / 10]
}

/// Column widths whose sum is at most `room`, none below its `floor`; the widest columns
/// give way first. `None` when there is no room for the floors.
fn fit(natural: &[usize], floor: &[usize], room: usize) -> Option<Vec<usize>> {
    let mut widths = natural.to_vec();
    while widths.iter().sum::<usize>() > room {
        let widest = (0..widths.len())
            .filter(|c| widths[*c] > floor[*c])
            .max_by_key(|c| widths[*c])?;
        widths[widest] -= 1;
    }
    Some(widths)
}

/// One block per row: the first cell, then the others as `name: value`, as many on a line
/// as fit.
fn blocks(rows: &[Vec<Vec<String>>], width: usize, style: Style, out: &mut String) {
    const INDENT: usize = 2;
    let Some((header, body)) = rows.split_first() else {
        return;
    };
    let room = width.saturating_sub(INDENT).max(MIN_COLUMN);
    // The first column that is not just numbers (`depth`, `step`) names the row.
    let title = (0..header.len())
        .find(|c| !body.iter().all(|r| r[*c].concat().parse::<u64>().is_ok()))
        .unwrap_or(0);
    for row in body {
        out.push_str(&paint(&row[title].join(" "), BOLD, style));
        out.push('\n');
        let mut used = 0;
        for (c, (name, cell)) in header.iter().zip(row).enumerate() {
            if c == title {
                continue;
            }
            if cell.len() == 1 && (cell[0] == "-" || cell[0].is_empty()) {
                continue;
            }
            let name = format!("{}: ", name.concat());
            let len = name.chars().count() + cell.iter().map(|l| l.chars().count()).sum::<usize>();
            let single = cell.len() == 1 && len <= room;
            if used > 0 && !(single && used + 3 + len <= room) {
                out.push('\n');
                used = 0;
            }
            out.push_str(&" ".repeat(if used == 0 { INDENT } else { 3 }));
            out.push_str(&paint(&name, DIM, style));
            if single {
                out.push_str(&paint(&cell[0], word_color(&cell[0]), style));
                used += len + if used == 0 { 0 } else { 3 };
                continue;
            }
            // A long value has its own lines, indented under its name.
            let lines: Vec<String> = cell
                .iter()
                .flat_map(|l| wrap(l, room.saturating_sub(name.chars().count()).max(MIN_COLUMN)))
                .collect();
            let indent = " ".repeat(INDENT + name.chars().count());
            out.push_str(&lines.join(&format!("\n{indent}")));
            out.push('\n');
        }
        if used > 0 {
            out.push('\n');
        }
    }
}

/// `s` in lines of at most `width` characters: broken after a space, else after `/` or `,`,
/// else anywhere. No character is lost but the spaces at a break.
fn wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rest: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    while rest.len() > width {
        let space = rest[..=width].iter().rposition(|c| *c == ' ');
        let (end, next) = match space.filter(|i| *i > 0) {
            Some(i) => (i, i + 1),
            None => {
                let cut = rest[..width]
                    .iter()
                    .rposition(|c| matches!(c, '/' | ','))
                    .map_or(width, |i| i + 1);
                (cut, cut)
            }
        };
        let line: String = rest[..end].iter().collect();
        out.push(line.trim_end().to_string());
        rest.drain(..next);
        let blank = rest.iter().take_while(|c| **c == ' ').count();
        rest.drain(..blank);
    }
    if !rest.is_empty() || out.is_empty() {
        out.push(rest.into_iter().collect());
    }
    out
}

fn prose(line: &str, style: Style, out: &mut String) {
    let text = printable(&line.replace('\t', "  "));
    let code = if text.starts_with("warning:") || text.starts_with("final (uncertain)") {
        YELLOW
    } else if text.starts_with("final") {
        BOLD
    } else if text.starts_with("note:") {
        DIM
    } else {
        ""
    };
    // Continuation lines are indented, so where the next note begins stays visible.
    let lines = match style.width {
        Some(w) if text.chars().count() > w => wrap_hanging(&text, w),
        _ => vec![text],
    };
    for l in lines {
        let body = l.trim_start();
        out.push_str(&l[..l.len() - body.len()]);
        out.push_str(&paint(body, code, style));
        out.push('\n');
    }
}

fn wrap_hanging(s: &str, width: usize) -> Vec<String> {
    const INDENT: &str = "  ";
    let width = width.max(MIN_COLUMN);
    let mut lines = wrap(s, width);
    if lines.len() > 1 {
        // What follows the first line, wrapped again for the indent.
        let first = lines.remove(0);
        let consumed = first.chars().count();
        let rest: String = s.chars().skip(consumed).collect();
        lines = std::iter::once(first)
            .chain(
                wrap(rest.trim_start(), width - INDENT.len())
                    .into_iter()
                    .map(|l| format!("{INDENT}{l}")),
            )
            .collect();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(width: Option<usize>) -> Style {
        Style {
            width,
            color: false,
        }
    }

    #[test]
    fn columns_line_up_and_prose_is_kept() {
        let t = "2 findings\nstatus\tloc\napplied\tmeta:a.bb:1\n-\tb\nfinal: \"x\"\n";
        assert_eq!(
            pretty(t, plain(None)),
            "2 findings\nstatus   loc\napplied  meta:a.bb:1\n-        b\nfinal: \"x\"\n"
        );
    }

    #[test]
    fn long_cells_wrap_and_pointers_stay_whole() {
        let t = "loc\tvalue\nmeta:recipes/a/a_1.0.bb:10\tone two three four five six seven\n";
        let p = pretty(t, plain(Some(45)));
        assert!(p.lines().all(|l| l.chars().count() <= 45), "{p}");
        assert!(p.contains("meta:recipes/a/a_1.0.bb:10  one two"), "{p}");
        let words: Vec<&str> = p.split_whitespace().collect();
        assert_eq!(words.len(), 2 + 1 + 7, "{p}");
    }

    #[test]
    fn a_table_without_room_becomes_blocks() {
        let t = "task\tstate\tafter\tpieces\tloc\n\
                 do_fetch\t-\tdo_qa\tmeta:classes/base.bbclass:182-193\tmeta:classes/base.bbclass:175\n\
                 do_x\tdeleted\t-\t-\tmeta:a.bb:1\n";
        assert_eq!(
            pretty(t, plain(Some(60))),
            "do_fetch\n  after: do_qa   pieces: meta:classes/base.bbclass:182-193\n  \
             loc: meta:classes/base.bbclass:175\n\
             do_x\n  state: deleted   loc: meta:a.bb:1\n"
        );
    }

    #[test]
    fn escapes_become_lines_and_control_characters_do_not_reach_the_terminal() {
        let t = "field\tvalue\na\tone\\ntwo\\\\x\x1b[31m\n";
        assert_eq!(
            pretty(t, plain(None)),
            "field  value\na      one\n       two\\x\u{fffd}[31m\n"
        );
    }

    #[test]
    fn wrapping_loses_nothing() {
        for (s, w) in [("aaaa/bbbb/cccc", 6), ("abcdefghij", 3), ("a  b   c", 2)] {
            let joined: String = wrap(s, w).concat();
            assert_eq!(joined.replace(' ', ""), s.replace(' ', ""));
            assert!(wrap(s, w).iter().all(|l| l.chars().count() <= w));
        }
        let note = "note: several words that go over the width";
        let p = pretty(note, plain(Some(20)));
        assert_eq!(p.split_whitespace().collect::<Vec<_>>().join(" "), note);
        assert!(p.lines().skip(1).all(|l| l.starts_with("  ")), "{p}");
    }

    #[test]
    fn colour_marks_results_only_when_asked() {
        let t = "status\tn\napplied\t1\n";
        assert!(!pretty(t, plain(None)).contains('\x1b'));
        let c = pretty(
            t,
            Style {
                width: None,
                color: true,
            },
        );
        assert!(c.contains("\x1b[32mapplied\x1b[0m"), "{c}");
    }
}
