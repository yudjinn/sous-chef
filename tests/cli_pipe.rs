//! A reader that stops early (`sous-chef ... | head`) is no error: the command ends with its
//! own exit status and says nothing about it.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::process::{Command, Stdio};

use common::*;

/// Runs `args` in the fixture with the closed ends of pipes as stdout, and as stderr if
/// `both`. Returns the exit status and what stderr got.
fn closed(args: &[&str], both: bool) -> (Option<i32>, String) {
    let cache = tempfile::tempdir().unwrap();
    let shut = || {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        writer
    };
    let mut c = Command::new(env!("CARGO_BIN_EXE_sous-chef"));
    c.args(args)
        .current_dir(fixture_path("ws"))
        .args(["--build-dir", "build"])
        .env("XDG_CACHE_HOME", cache.path())
        .stdin(Stdio::null())
        .stdout(shut());
    if both {
        c.stderr(shut());
    } else {
        c.stderr(Stdio::piped());
    }
    let out = c.spawn().unwrap().wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_closed_pipe_changes_nothing() {
    for (args, code) in [
        (&["index"][..], 0),
        (&["var", "SRC_URI", "hello"], 0),
        (&["lint", "--all", "--fail-on", "error"], 1),
        (
            &["lint", "--all", "--fail-on", "error", "--format", "json"],
            1,
        ),
        (
            &["lint", "--all", "--fail-on", "error", "--format", "github"],
            1,
        ),
        (&["lint", "--all", "--fix"], 1),
        (&["audit"], 0),
        (&["recipe", "nosuchrecipe"], 2),
    ] {
        let (status, err) = closed(args, false);
        assert_eq!(status, Some(code), "{args:?}: {err}");
        assert!(
            !err.contains("roken pipe") && !err.contains("panicked"),
            "{args:?}: {err}"
        );
        // `2>&1 | head`
        assert_eq!(closed(args, true).0, Some(code), "{args:?}");
    }
}
