//! The build host as an earlier build recorded it. BitBake writes its console log to
//! `${TMPDIR}/log/cooker/${MACHINE}/${DATETIME}.log` (`BB_CONSOLELOG`), and OE-core's
//! `base.bbclass` prints a "Build Configuration" there with `BUILD_SYS`, which is
//! `${BUILD_ARCH}${BUILD_VENDOR}-${BUILD_OS}`: what `os.uname()` gave on the host that ran
//! that build. See docs/bitbake-semantics.md, "The build host from a build's log".

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::bitbake::logs::tmp_dirs;
use crate::config::BuildHost;

/// The newest logs looked at. A log may be empty (a run that only parsed).
const MAX_LOGS: usize = 50;
/// How far into a log the header is looked for: only parse-time warnings come before it.
const MAX_HEAD: u64 = 256 * 1024;

/// The host the build directory's console logs name; empty when none names one, when two
/// differ, or when a `BUILD_SYS` is not exactly `<arch>-<os>`.
pub fn build_host(build_dir: &Path) -> BuildHost {
    let mut logs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for tmp in tmp_dirs(build_dir) {
        let cooker = tmp.join("log/cooker");
        // Only inside the build directory, as the `log` tool reads.
        if !fs::canonicalize(&cooker).is_ok_and(|c| c.starts_with(build_dir)) {
            continue;
        }
        for machine in entries(&cooker, |t| t.is_dir()) {
            for log in entries(&machine, |t| t.is_file()) {
                if log.extension().is_some_and(|e| e == "log") {
                    logs.push((cooker.clone(), log));
                }
            }
        }
    }
    // The name is the DATETIME, so names order the logs of every machine.
    logs.sort_by(|a, b| b.1.file_name().cmp(&a.1.file_name()));
    let mut found: Option<(PathBuf, &str, (String, String))> = None;
    let mut heads = Vec::new();
    for (cooker, log) in logs.into_iter().take(MAX_LOGS) {
        if let Some(text) = head(&log) {
            heads.push((cooker, text));
        }
    }
    for (cooker, text) in &heads {
        for sys in build_sys(text) {
            match &found {
                None => {
                    let Some(host) = split(sys) else {
                        return BuildHost::default();
                    };
                    found = Some((cooker.clone(), sys, host));
                }
                Some((_, first, _)) if *first == sys => {}
                Some(_) => return BuildHost::default(),
            }
        }
    }
    let Some((cooker, _, (arch, os))) = found else {
        return BuildHost::default();
    };
    let host = BuildHost {
        arch: Some(arch),
        os: Some(os),
        logs: Some(
            cooker
                .strip_prefix(build_dir)
                .map(Path::to_path_buf)
                .unwrap_or(cooker),
        ),
    };
    if host.check().is_empty() {
        host
    } else {
        BuildHost::default()
    }
}

/// The entries of `dir` whose own type (a symlink is not followed) passes `keep`.
fn entries(dir: &Path, keep: impl Fn(&fs::FileType) -> bool) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| keep(&t)))
        .map(|e| e.path())
        .collect()
}

fn head(log: &Path) -> Option<String> {
    let mut buf = Vec::new();
    File::open(log)
        .ok()?
        .take(MAX_HEAD)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The `BUILD_SYS` of each "Build Configuration" block (a multiconfig build has one for each
/// configuration). A line still being written (no newline yet) does not count.
fn build_sys(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in text.split_inclusive('\n') {
        let Some(line) = line.strip_suffix('\n') else {
            break;
        };
        let line = line.trim_end();
        if line.starts_with("Build Configuration") && line.ends_with(':') {
            in_block = true;
        } else if line.is_empty() {
            in_block = false;
        } else if in_block
            && let Some((name, value)) = line.split_once('=')
            && name.trim_end() == "BUILD_SYS"
        {
            out.push(value.trim().trim_matches('"'));
        }
    }
    out
}

/// `<arch>-<os>`. More parts mean a `BUILD_VENDOR`, and which part is which is not certain.
fn split(sys: &str) -> Option<(String, String)> {
    let (arch, os) = sys.split_once('-')?;
    (!arch.is_empty() && !os.is_empty() && !os.contains('-'))
        .then(|| (arch.to_string(), os.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(sys: &str) -> String {
        format!(
            "WARNING: BUILD_SYS = \"not-this\"\n\nBuild Configuration:\nBB_VERSION           = \"2.18.0\"\nBUILD_SYS            = \"{sys}\"\nTARGET_SYS           = \"x86_64-poky-linux\"\n\nNOTE: Executing Tasks\n"
        )
    }

    /// The host found with these logs (path under the build directory, text).
    fn from(logs: &[(&str, &str)]) -> BuildHost {
        let tmp = tempfile::tempdir().unwrap();
        let build = fs::canonicalize(tmp.path()).unwrap();
        for (path, text) in logs {
            let p = build.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        build_host(&build)
    }

    #[test]
    fn newest_log_with_a_header_gives_the_host() {
        let h = from(&[
            (
                "tmp/log/cooker/qemux86-64/20260101000000.log",
                &header("x86_64-linux"),
            ),
            ("tmp/log/cooker/qemuarm64/20260102000000.log", ""),
            (
                "tmp/log/cooker/qemuarm64/20260103000000.log",
                "NOTE: parsing\n",
            ),
        ]);
        assert_eq!(h.arch.as_deref(), Some("x86_64"));
        assert_eq!(h.os.as_deref(), Some("linux"));
        assert_eq!(h.logs.as_deref(), Some(Path::new("tmp/log/cooker")));
        let h = from(&[("tmp-glibc/log/cooker/m/1.log", &header("aarch64-linux"))]);
        assert_eq!(h.arch.as_deref(), Some("aarch64"));
    }

    #[test]
    fn a_multiconfig_header_counts() {
        let mc = header("x86_64-linux").replace("Configuration:", "Configuration (mc:one):");
        assert_eq!(
            from(&[("tmp/log/cooker/m/1.log", &mc)]).arch.as_deref(),
            Some("x86_64")
        );
    }

    #[test]
    fn anything_unclear_gives_nothing() {
        let none = BuildHost::default();
        assert_eq!(from(&[]), none);
        assert_eq!(from(&[("tmp/log/cooker/m/1.log", "")]), none);
        // Two hosts used the same build directory.
        assert_eq!(
            from(&[
                ("tmp/log/cooker/m/1.log", &header("x86_64-linux")),
                ("tmp/log/cooker/m/2.log", &header("aarch64-linux")),
            ]),
            none
        );
        for sys in [
            "x86_64-acme-linux",
            "x86_64",
            "-linux",
            "x86_64-",
            "${X}-linux",
            "",
        ] {
            assert_eq!(
                from(&[("tmp/log/cooker/m/1.log", &header(sys))]),
                none,
                "{sys}"
            );
        }
        // Outside a header, and a line cut short.
        for text in [
            "BUILD_SYS = \"x86_64-linux\"\n",
            "Build Configuration:\nBUILD_SYS            = \"x86_64-lin",
        ] {
            assert_eq!(from(&[("tmp/log/cooker/m/1.log", text)]), none, "{text}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn logs_outside_the_build_directory_are_not_read() {
        let out = tempfile::tempdir().unwrap();
        let logs = out.path().join("log/cooker/m");
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("1.log"), header("x86_64-linux")).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let build = fs::canonicalize(tmp.path()).unwrap();
        std::os::unix::fs::symlink(out.path(), build.join("tmp")).unwrap();
        assert_eq!(build_host(&build), BuildHost::default());
    }
}
