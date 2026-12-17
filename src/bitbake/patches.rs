//! Which lines of a source file a patch wrote: the hunks of a unified diff, looked up in the
//! file they were applied to.

use std::path::{Path, PathBuf};

/// What a patch does to one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilePatch {
    /// Below the directory the patch is applied in.
    pub path: PathBuf,
    /// The patch creates it.
    pub new: bool,
    hunks: Vec<Hunk>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Hunk {
    /// The first line in the result, counted from 1.
    start: usize,
    /// The result, and whether the patch wrote the line.
    lines: Vec<(String, bool)>,
}

/// The files of a patch. `strip`: how many leading parts of the paths are dropped (`-p`).
pub fn parse(text: &str, strip: usize) -> Vec<FilePatch> {
    let mut out: Vec<FilePatch> = Vec::new();
    let mut new = false;
    // Lines the hunk still has: of the old file, of the new one.
    let mut left = (0usize, 0usize);
    for l in text.lines() {
        if left != (0, 0)
            && let Some(h) = out.last_mut().and_then(|f| f.hunks.last_mut())
        {
            let (kind, rest) = l.split_at_checked(1).unwrap_or((" ", ""));
            match kind {
                "+" => {
                    left.1 = left.1.saturating_sub(1);
                    h.lines.push((rest.to_string(), true));
                }
                "-" => left.0 = left.0.saturating_sub(1),
                "\\" => {}
                _ => {
                    left = (left.0.saturating_sub(1), left.1.saturating_sub(1));
                    h.lines.push((rest.to_string(), false));
                }
            }
        } else if let Some(p) = l.strip_prefix("--- ") {
            new = p.starts_with("/dev/null");
        } else if let Some(p) = l.strip_prefix("+++ ") {
            let p = p.split('\t').next().unwrap_or(p).trim_end();
            out.push(FilePatch {
                path: Path::new(p).iter().skip(strip).collect(),
                new,
                hunks: Vec::new(),
            });
        } else if let Some(h) = l.strip_prefix("@@ -")
            && let Some((old, rest)) = h.split_once(" +")
            && let Some(f) = out.last_mut()
        {
            let range = |r: &str| -> (usize, usize) {
                let (a, n) = r.split_once(',').unwrap_or((r, "1"));
                (a.parse().unwrap_or(0), n.parse().unwrap_or(0))
            };
            let (start, lines) = range(rest.split(' ').next().unwrap_or(rest));
            left = (range(old).1, lines);
            f.hunks.push(Hunk {
                start,
                lines: Vec::new(),
            });
        }
    }
    out
}

impl FilePatch {
    /// The text of a file the patch creates.
    pub fn text(&self) -> Option<String> {
        self.new.then(|| {
            self.hunks
                .iter()
                .flat_map(|h| &h.lines)
                .map(|(l, _)| format!("{l}\n"))
                .collect()
        })
    }

    /// The lines of `text` (counted from 1) that the patch wrote; `None` when no hunk is in
    /// it: the patch is not applied, or what it wrote was changed since.
    pub fn lines_in(&self, text: &str) -> Option<Vec<usize>> {
        let file: Vec<&str> = text.lines().collect();
        let mut found = false;
        let mut out = Vec::new();
        for h in &self.hunks {
            let here = |at: usize| {
                file.get(at..at + h.lines.len())
                    .is_some_and(|f| f.iter().zip(&h.lines).all(|(a, (b, _))| *a == b))
            };
            // Of several places, the one closest to what the hunk says.
            let at = (0..file.len())
                .filter(|at| !h.lines.is_empty() && here(*at))
                .min_by_key(|at| (at + 1).abs_diff(h.start));
            if let Some(at) = at {
                found = true;
                out.extend(
                    h.lines
                        .iter()
                        .enumerate()
                        .filter(|(_, (_, wrote))| *wrote)
                        .map(|(i, _)| at + i + 1),
                );
            }
        }
        found.then_some(out)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    const PATCH: &str = "From: x\n---\n a | 2 +-\n\ndiff --git a/d/a.dts b/d/a.dts\n--- a/d/a.dts\n+++ b/d/a.dts\n@@ -2,3 +2,4 @@ x\n b\n-c\n+C\n+--- no header\n d\ndiff --git a/n b/n\nnew file mode 100644\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+one\n-- \n2.40\n";

    #[test]
    fn hunks_are_found_where_they_are() {
        let p = parse(PATCH, 1);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].path, Path::new("d/a.dts"));
        assert_eq!(p[0].text(), None);
        let applied = "a\nnew\nb\nC\n--- no header\nd\n";
        assert_eq!(p[0].lines_in(applied), Some(vec![4, 5]));
        assert_eq!(p[0].lines_in("a\nb\nc\nd\n"), None);
        assert_eq!(p[1].text().as_deref(), Some("one\n"));
    }
}
