//! The `compare` tool, the lookup subcommands (`query_cli`) and the not-enabled note of
//! `layers`, on the fixture workspace.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use sous_chef::bitbake::JobTable;
use sous_chef::config::Config;
use sous_chef::handles::HandleStore;
use sous_chef::index::Index;
use sous_chef::mcp::Ctx;
use sous_chef::mcp::tools::{compare, layers};
use sous_chef::workspace::Workspace;

struct Fixture {
    _cache: tempfile::TempDir,
    ctx: Ctx,
}

fn fixture_with(config: Config) -> Fixture {
    let cache = tempfile::tempdir().unwrap();
    let workspace = Workspace::discover(&config).unwrap();
    let mut index = Index::open_in(cache.path(), &workspace).unwrap();
    index.refresh(&workspace).unwrap();
    let handles = HandleStore::open(&index.cache_dir().join("handles")).unwrap();
    let ctx = Ctx {
        config,
        workspace,
        index: tokio::sync::Mutex::new(index),
        handles,
        jobs: JobTable::new(),
    };
    Fixture { _cache: cache, ctx }
}

fn args(recipe: Option<&str>, name: Option<&str>, machines: &[&str]) -> compare::Args {
    compare::Args {
        name: name.map(str::to_string),
        recipe: recipe.map(str::to_string),
        machines: machines.iter().map(|m| m.to_string()).collect(),
        budget_tokens: Some(4000),
        ..Default::default()
    }
}

async fn ok(f: &Fixture, a: compare::Args) -> String {
    compare::run(&f.ctx, a).await.unwrap()
}

#[tokio::test]
async fn a_variable_across_two_machines() {
    let f = fixture_with(common::fixture_config());
    let out = ok(
        &f,
        args(Some("hello"), Some("SRC_URI"), &["qemux86", "boardx"]),
    )
    .await;
    insta::assert_snapshot!("compare_src_uri", out);
}

#[tokio::test]
async fn a_whole_recipe_lists_what_its_own_files_set() {
    let f = fixture_with(common::fixture_config());
    let out = ok(&f, args(Some("hello"), None, &["boardx"])).await;
    insta::assert_snapshot!("compare_hello", out);
    // Without the recipe the configuration's own differences are the answer.
    let out = ok(&f, args(None, None, &["boardx"])).await;
    assert!(out.contains("KERNEL_IMAGETYPE\tmeta-core:conf/machine/boardx.conf"));
    assert!(!out.contains("EXTRA_OECONF\t"), "{out}");
}

#[tokio::test]
async fn equal_values_are_said_to_be_equal() {
    let f = fixture_with(common::fixture_config());
    let out = ok(&f, args(Some("hello"), Some("LICENSE"), &["boardx"])).await;
    assert!(out.contains("LICENSE is the same in all 2\n"), "{out}");
    assert!(out.contains("final default, boardx: \"MIT\""), "{out}");
}

#[tokio::test]
async fn equal_text_of_an_uncertain_value_is_not_called_the_same() {
    let f = fixture_with(common::fixture_config());
    let out = ok(&f, args(Some("hello"), Some("FILESPATH"), &["boardx"])).await;
    assert!(out.contains("uncertain in default, boardx"), "{out}");
    assert!(!out.contains("is the same"), "{out}");
}

#[tokio::test]
async fn a_difference_through_a_reference_names_it() {
    let f = fixture_with(common::fixture_config());
    let out = ok(&f, args(Some("app"), Some("APP_GREETING"), &["boardx"])).await;
    assert!(out.contains("final boardx: \"hi\""), "{out}");
    assert!(
        out.contains("no statement of its own differs: the difference comes through MACHINE"),
        "{out}"
    );
}

#[tokio::test]
async fn an_unknown_machine_or_distro_is_an_error_and_nodistro_is_not() {
    let f = fixture_with(common::fixture_config());
    let e = compare::run(&f.ctx, args(Some("hello"), None, &["boradx"]))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("machine boradx") && e.contains("known: boardx, qemux86"),
        "{e}"
    );
    let mut a = args(None, Some("DISTRO_FEATURES"), &[]);
    a.distros = vec!["nodistro".into()];
    ok(&f, a.clone()).await;
    a.distros = vec!["testdistr0".into()];
    assert!(compare::run(&f.ctx, a).await.is_err());
}

#[tokio::test]
async fn a_machine_may_choose_another_recipe_file() {
    let (_tmp, root) = common::temp_ws();
    let conf = root.join("meta-core/conf/machine/boardx.conf");
    let text = fs::read_to_string(&conf).unwrap();
    fs::write(
        &conf,
        format!("{text}\nPREFERRED_VERSION_hello = \"1.0\"\n"),
    )
    .unwrap();
    let f = fixture_with(common::ws_config(&root));
    let out = ok(&f, args(Some("hello"), Some("PV"), &["qemux86", "boardx"])).await;
    assert!(out.contains("final qemux86: \"1.1\""), "{out}");
    assert!(out.contains("final boardx: \"1.0\""), "{out}");
    assert!(
        out.contains("different recipe files: qemux86: meta-core:recipes-core/hello/hello_1.1.bb; boardx: meta-core:recipes-core/hello/hello_1.0.bb"),
        "{out}"
    );
}

#[tokio::test]
async fn layers_names_those_on_disk_but_not_enabled() {
    let f = fixture_with(common::fixture_config());
    let out = layers::run(
        &f.ctx,
        layers::Args {
            show: layers::Show::List,
            budget_tokens: None,
            format: None,
        },
    )
    .await
    .unwrap();
    assert!(
        out.contains("note: 1 layer is on disk but not enabled (not in BBLAYERS), so not indexed and nothing in it applies: meta-legacy\n"),
        "{out}"
    );
}

// ---- the command line ----

fn cli(cache: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sous-chef"))
        .current_dir(common::fixture_ws_root())
        .env("XDG_CACHE_HOME", cache)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn lookups_answer_on_stdout_without_a_freshness_line() {
    let cache = tempfile::tempdir().unwrap();
    for (a, want) in [
        (
            vec!["var", "EXTRA_OECONF", "hello", "--machine", "boardx"],
            "final: \"--disable-nls --enable-local-debug --enable-boardx --with-mine\"",
        ),
        (vec!["recipe", "hello"], "recipe\thello 1.1"),
        (
            vec!["deps", "virtual/foo", "--kind", "providers"],
            "libfoo-alt",
        ),
        (
            vec![
                "compare",
                "hello",
                "EXTRA_OECONF",
                "--machines",
                "qemux86,boardx",
            ],
            "boardx against qemux86: adds --enable-boardx",
        ),
        (
            vec!["compare", "-", "TARGET_ARCH", "--machines", "boardx"],
            "final boardx: \"arm\"",
        ),
    ] {
        let o = cli(cache.path(), &a);
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "{a:?}: {o:?}");
        assert!(out.contains(want), "{a:?}: {out}");
        assert!(!out.contains("reindexed"), "{a:?}: {out}");
    }
}

#[test]
fn lookups_print_everything_unless_given_a_budget() {
    let cache = tempfile::tempdir().unwrap();
    let all = cli(cache.path(), &["recipe", "hello", "--show", "outline"]);
    let cut = cli(
        cache.path(),
        &["recipe", "hello", "--show", "outline", "--budget", "60"],
    );
    let (all, cut) = (
        String::from_utf8_lossy(&all.stdout).into_owned(),
        String::from_utf8_lossy(&cut.stdout).into_owned(),
    );
    assert!(!all.contains("over budget_tokens"), "{all}");
    assert!(cut.contains("over budget_tokens"), "{cut}");
    let json = cli(cache.path(), &["deps", "hello", "--format", "json"]);
    serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap();
}

#[test]
fn a_lookup_that_cannot_answer_exits_2_with_nothing_on_stdout() {
    let cache = tempfile::tempdir().unwrap();
    for a in [
        vec!["var", "PV", "no-such-recipe"],
        vec!["deps", "hello", "--kind", "nope"],
        vec!["compare", "hello"],
        vec!["compare", "hello", "--machines", "boradx"],
    ] {
        let o = cli(cache.path(), &a);
        assert_eq!(o.status.code(), Some(2), "{a:?}");
        assert!(o.stdout.is_empty(), "{a:?}");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains(if a.contains(&"nope") {
                "invalid value"
            } else {
                a[0]
            }),
            "{a:?}"
        );
    }
}

#[test]
fn the_other_tools_are_commands_too() {
    let cache = tempfile::tempdir().unwrap();
    for (a, want) in [
        (vec!["layers"], "layer\tpriority\t"),
        (vec!["status"], "state\tready\n"),
        (vec!["overrides", "hello"], "\tpn-hello\t"),
        (
            vec!["search", "SRC_URI", "--in-layer", "meta-vendor"],
            "meta-vendor:recipes-core/hello/hello_%.bbappend:",
        ),
        (
            vec!["item", "meta-vendor:recipes-core/hello/hello_%.bbappend:5"],
            "SRC_URI:append:boardx = \" file://boardx.cfg\"",
        ),
        (
            vec![
                "scaffold",
                "recipe",
                "newthing",
                "--in-layer",
                "meta-mine",
                "--recipe-version",
                "1.10",
                "--option",
                "license=MIT",
                "--option",
                "category=recipes-core",
            ],
            "newthing_1.10.bb",
        ),
        // The option is the command's own, not the global `--layer DIR`.
        (
            vec!["impact", "--edit", "meta-mine:conf/layer.conf=/dev/null"],
            "",
        ),
    ] {
        let o = cli(cache.path(), &a);
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(o.status.success(), "{a:?}: {o:?}");
        assert!(out.contains(want), "{a:?}: {out}");
    }
}

#[test]
fn a_pipe_gets_tabs_and_a_table_can_be_asked_for() {
    let cache = tempfile::tempdir().unwrap();
    let text = cli(cache.path(), &["layers"]);
    let table = cli(cache.path(), &["layers", "--format", "table"]);
    assert!(text.stdout.contains(&b'\t'));
    assert!(!table.stdout.contains(&b'\t') && !table.stdout.contains(&b'\x1b'));
    let words = |o: &Output| -> Vec<String> {
        String::from_utf8_lossy(&o.stdout)
            .split_whitespace()
            .map(String::from)
            .collect()
    };
    assert_eq!(words(&text), words(&table));
}

#[test]
fn the_shell_completes_names_of_the_workspace() {
    let cache = tempfile::tempdir().unwrap();
    let complete = |words: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_sous-chef"))
            .current_dir(common::fixture_ws_root())
            .env("XDG_CACHE_HOME", cache.path())
            .env("COMPLETE", "zsh")
            .env("_CLAP_IFS", "\n")
            .env("_CLAP_COMPLETE_INDEX", words.len().to_string())
            .args(["--", "sous-chef"])
            .args(words)
            .output()
            .unwrap();
        assert!(o.status.success() && o.stderr.is_empty(), "{o:?}");
        String::from_utf8(o.stdout).unwrap()
    };
    // Before the first command there is no index: no names, and no message either.
    assert_eq!(complete(&["recipe", "hel"]), "");
    cli(cache.path(), &["index"]);
    assert!(complete(&["recipe", "hel"]).lines().any(|l| l == "hello"));
    assert!(complete(&["var", "SRC_"]).lines().any(|l| l == "SRC_URI"));
    assert_eq!(
        complete(&["compare", "hello", "--machines", "qemux86,boar"]),
        "qemux86,boardx"
    );
    assert!(complete(&["layers", "--show", "sha"]).contains("shadowed"));
}
