//! The `impact` tool on copies of the fixture workspace: edits that are not made, and a git
//! revision. Every test checks that nothing in the workspace is written.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sous_chef::bitbake::JobTable;
use sous_chef::handles::HandleStore;
use sous_chef::index::Index;
use sous_chef::mcp::Ctx;
use sous_chef::mcp::tools::impact::{self, Args, Edit};
use sous_chef::workspace::Workspace;

struct Fx {
    _cache: tempfile::TempDir,
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ctx: Ctx,
}

fn fx(edit: impl FnOnce(&Path)) -> Fx {
    let (tmp, root) = common::temp_ws();
    let root = fs::canonicalize(root).unwrap();
    edit(&root);
    let config = common::ws_config(&root);
    let cache = tempfile::tempdir().unwrap();
    let workspace = Workspace::discover(&config).unwrap();
    let mut index = Index::open_in(cache.path(), &workspace).unwrap();
    index.refresh(&workspace).unwrap();
    let handles = HandleStore::open(&index.cache_dir().join("handles")).unwrap();
    Fx {
        _cache: cache,
        _tmp: tmp,
        root,
        ctx: Ctx {
            config,
            workspace,
            index: tokio::sync::Mutex::new(index),
            handles,
            jobs: JobTable::new(),
        },
    }
}

/// Every file under `root` with its bytes.
fn contents(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).unwrap() {
            let e = e.unwrap();
            if e.file_name() == ".git" {
                continue;
            }
            if e.file_type().unwrap().is_dir() {
                dirs.push(e.path());
            } else {
                out.insert(e.path(), fs::read(e.path()).unwrap_or_default());
            }
        }
    }
    out
}

async fn run(f: &Fx, mut a: Args) -> Result<String, String> {
    a.budget_tokens = Some(3000);
    let before = contents(&f.root);
    let out = impact::run(&f.ctx, a).await.map_err(|e| e.to_string());
    assert_eq!(before, contents(&f.root), "the workspace was written");
    let out = out?;
    assert!(!out.contains("souschef"), "a path of the copy: {out}");
    Ok(out)
}

fn edits(list: Vec<Edit>) -> Args {
    Args {
        edits: list,
        ..Args::default()
    }
}

fn content(file: &str, text: &str) -> Edit {
    Edit {
        file: file.into(),
        content: Some(text.into()),
        ..Edit::default()
    }
}

fn append(file: &str, text: &str) -> Edit {
    Edit {
        file: file.into(),
        append: Some(text.into()),
        ..Edit::default()
    }
}

fn rows(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.contains('\t')).skip(1).collect()
}

const APP: &str = "meta-mine:recipes-app/app/app_0.1.bb";

#[tokio::test]
async fn a_new_bbappend_is_applied() {
    let f = fx(|_| {});
    let out = run(
        &f,
        edits(vec![content(
            "meta-mine:recipes-vendor/libfoo-alt/libfoo-alt_%.bbappend",
            "SUMMARY = \"Ours\"\nEXTRA_OEMAKE:append = \" V=1\"\n",
        )]),
    )
    .await
    .unwrap();
    assert!(
        out.contains("libfoo-alt\t(bbappend)\tnow applies\tmeta-mine:recipes-vendor/libfoo-alt/libfoo-alt_%.bbappend"),
        "{out}"
    );
    assert!(
        rows(&out)
            .iter()
            .any(|r| r.starts_with("libfoo-alt\tSUMMARY\t")
                && r.contains("-> \"Ours\"")
                && r.ends_with("libfoo-alt_%.bbappend:1")),
        "{out}"
    );
}

#[tokio::test]
async fn a_new_version_is_chosen_and_a_deleted_recipe_is_gone() {
    let f = fx(|_| {});
    let text = fs::read_to_string(f.root.join("meta-mine/recipes-app/app/app_0.1.bb")).unwrap();
    let out = run(
        &f,
        edits(vec![content("meta-mine:recipes-app/app/app_0.2.bb", &text)]),
    )
    .await
    .unwrap();
    assert!(
        out.contains(&format!(
            "app\t(recipe file)\t{APP} -> meta-mine:recipes-app/app/app_0.2.bb"
        )),
        "{out}"
    );
    let out = run(
        &f,
        edits(vec![Edit {
            file: APP.into(),
            delete: true,
            ..Edit::default()
        }]),
    )
    .await
    .unwrap();
    assert!(
        out.contains(&format!("app\t(recipe)\tremoved\t{APP}")),
        "{out}"
    );
}

#[tokio::test]
async fn moved_lines_are_no_change_and_a_changed_function_is() {
    let f = fx(|_| {});
    let rel = "meta-core/recipes-core/hello/hello.inc";
    let text = fs::read_to_string(f.root.join(rel)).unwrap();
    let file = "meta-core:recipes-core/hello/hello.inc";
    let out = run(
        &f,
        edits(vec![content(file, &format!("# one\n# two\n{text}"))]),
    )
    .await
    .unwrap();
    assert!(rows(&out).is_empty(), "{out}");
    assert!(out.contains("1 recipe evaluated, 0 with"), "{out}");
    let out = run(
        &f,
        edits(vec![append(file, "do_install:append() {\n\ttrue\n}")]),
    )
    .await
    .unwrap();
    assert!(
        rows(&out).len() == 1 && rows(&out)[0].starts_with("hello\tdo_install\tfunction changed"),
        "{out}"
    );
}

#[tokio::test]
async fn a_configuration_change_lists_the_configuration_and_the_recipes_it_names() {
    let f = fx(|_| {});
    let out = run(
        &f,
        edits(vec![append(
            "build:conf/local.conf",
            "MY_SETTING = \"1\"\nSUMMARY:pn-app = \"From local.conf\"",
        )]),
    )
    .await
    .unwrap();
    assert!(
        out.contains("(configuration)\tMY_SETTING\t(not set) -> \"1\"\tbuild:conf/local.conf:"),
        "{out}"
    );
    assert!(
        rows(&out)
            .iter()
            .any(|r| r.starts_with("app\tSUMMARY\t") && r.contains("From local.conf")),
        "{out}"
    );
    assert!(!out.contains("app\tMY_SETTING"), "listed once: {out}");
    assert!(out.contains("which every recipe reads"), "{out}");
}

#[tokio::test]
async fn machines_get_a_column() {
    let f = fx(|_| {});
    let mut a = edits(vec![append(APP, "ONLY_X:boardx = \"1\"\nBOTH = \"1\"")]);
    a.machines = vec!["qemux86".into(), "boardx".into()];
    let out = run(&f, a).await.unwrap();
    let r = rows(&out);
    assert!(
        r.iter()
            .any(|r| r.starts_with("app\tONLY_X\t") && r.ends_with("\tboardx")),
        "{out}"
    );
    assert!(
        r.iter()
            .any(|r| r.starts_with("app\tBOTH\t") && r.ends_with("\tall")),
        "{out}"
    );
    // On a machine it is not for, it changes nothing; a package's variable does.
    let out = run(
        &f,
        edits(vec![append(
            APP,
            "ONLY_X:boardx = \"1\"\nFILES:${PN} += \"/opt\"",
        )]),
    )
    .await
    .unwrap();
    let r = rows(&out);
    assert!(
        r.len() == 1 && r[0].starts_with("app\tFILES:app\t") && r[0].contains("/opt"),
        "{out}"
    );
    assert!(
        out.contains("no effect on what was evaluated") && out.contains("ONLY_X:boardx"),
        "{out}"
    );
}

#[tokio::test]
async fn bad_edits_are_refused() {
    let f = fx(|root| {
        std::os::unix::fs::symlink("/", root.join("meta-mine/recipes-app/out")).unwrap();
    });
    let replace = |old: &str| Edit {
        file: APP.into(),
        old: Some(old.into()),
        new: Some("x".into()),
        ..Edit::default()
    };
    for (edit, why) in [
        (content("nolayer:a.bb", ""), "a layer of the workspace"),
        (content("meta-mine:../a.bb", ""), "a layer of the workspace"),
        (content("/etc/a.conf", ""), "outside"),
        (
            content("meta-mine:recipes-app/out/etc/a.conf", ""),
            "outside",
        ),
        (content("meta-mine:a.patch", ""), "not a metadata file"),
        (
            append("build:conf/bblayers.conf", "X = \"1\""),
            "bblayers.conf",
        ),
        (replace("not in there"), "does not occur"),
        (replace("\n"), "occurs"),
        (
            Edit {
                file: APP.into(),
                ..Edit::default()
            },
            "give one of",
        ),
    ] {
        let what = format!("{edit:?}");
        let e = run(&f, edits(vec![edit])).await.unwrap_err();
        assert!(e.contains(why), "{what}: {e}");
    }
    let e = run(&f, Args::default()).await.unwrap_err();
    assert!(e.contains("either edits"), "{e}");
}

// ---- revisions ----

fn git(dir: &Path, a: &[&str]) {
    let o = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(a)
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
}

fn since(base: &str) -> Args {
    Args {
        base: Some(base.into()),
        ..Args::default()
    }
}

#[tokio::test]
async fn the_working_tree_and_commits_against_a_revision() {
    let f = fx(|root| {
        let l = root.join("meta-mine");
        git(&l, &["init", "-q", "-b", "main"]);
        git(&l, &["add", "-A"]);
        git(&l, &["commit", "-q", "-m", "base"]);
        git(&l, &["checkout", "-q", "-b", "topic"]);
        let app = l.join("recipes-app/app/app_0.1.bb");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(&app, format!("{text}COMMITTED = \"1\"\n")).unwrap();
        fs::write(l.join("recipes-app/app/files/x.patch"), "x").unwrap();
        git(&l, &["add", "-A"]);
        git(&l, &["commit", "-q", "-m", "topic"]);
        // main moves on: not part of the topic's change.
        git(&l, &["checkout", "-q", "main"]);
        fs::write(&app, format!("{text}ON_MAIN = \"1\"\n")).unwrap();
        git(&l, &["commit", "-q", "-am", "main"]);
        git(&l, &["checkout", "-q", "topic"]);
        // Not committed: a change and a new file.
        fs::write(&app, format!("{text}COMMITTED = \"1\"\nDIRTY = \"1\"\n")).unwrap();
        fs::create_dir(l.join("recipes-app/new")).unwrap();
        fs::write(
            l.join("recipes-app/new/new_1.0.bb"),
            "SUMMARY = \"New\"\nLICENSE = \"MIT\"\n",
        )
        .unwrap();
    });
    let out = run(&f, since("main")).await.unwrap();
    for want in [
        "app\tCOMMITTED\t(not set) -> \"1\"\tmeta-mine:",
        "app\tDIRTY\t",
        "new\t(recipe)\tadded\tmeta-mine:recipes-app/new/new_1.0.bb",
        "1 file changed that is not metadata",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
    assert!(!out.contains("ON_MAIN"), "{out}");

    let mut a = since("main");
    a.to = Some("topic".into());
    let out = run(&f, a).await.unwrap();
    assert!(out.contains("app\tCOMMITTED\t"), "{out}");
    assert!(!out.contains("DIRTY") && !out.contains("new\t"), "{out}");

    let e = run(&f, since("no-such-branch")).await.unwrap_err();
    assert!(e.contains("nothing is fetched"), "{e}");
    assert!(run(&f, since("--output=x")).await.is_err());
}

/// `BBCLASSEXTEND` variants are evaluated too; only what differs from the recipe's own rows
/// is listed for them.
#[tokio::test]
async fn variants_are_evaluated() {
    let f = fx(|root| {
        fs::write(
            root.join("meta-core/classes/native.bbclass"),
            "CLASSOVERRIDE = \"class-native\"\n",
        )
        .unwrap();
        let p = root.join("meta-mine/recipes-app/tool/tool_1.0.bb");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(
            p,
            "LICENSE = \"CLOSED\"\nSUMMARY = \"a\"\nOPTS = \"x\"\nBBCLASSEXTEND = \"native\"\n",
        )
        .unwrap();
    });
    let file = "meta-mine:recipes-app/tool/tool_1.0.bb";
    let out = run(
        &f,
        edits(vec![append(
            file,
            "SUMMARY = \"b\"\nOPTS:append:class-native = \" y\"",
        )]),
    )
    .await
    .unwrap();
    let rows = rows(&out);
    assert!(
        rows.iter().any(|r| r.starts_with("tool\tSUMMARY\t")),
        "{out}"
    );
    assert!(
        !rows.iter().any(|r| r.starts_with("tool-native\tSUMMARY\t")),
        "{out}"
    );
    assert!(
        rows.iter().any(|r| r.starts_with("tool-native\tOPTS\t")),
        "{out}"
    );
    assert!(!rows.iter().any(|r| r.starts_with("tool\tOPTS\t")), "{out}");
    assert!(
        out.contains("note: 1 variant evaluated too")
            && out.contains("for the recipe: tool-native"),
        "{out}"
    );
}

/// A layer listed through a symlink: values carry the `BBLAYERS` path, on both sides alike,
/// so the copy's location never shows as a change.
#[tokio::test]
async fn a_layer_listed_through_a_symlink_shows_no_false_change() {
    let f = fx(|root| {
        fs::create_dir(root.join("links")).unwrap();
        std::os::unix::fs::symlink(root.join("meta-mine"), root.join("links/mine")).unwrap();
        let conf = root.join("build/conf/bblayers.conf");
        let text = fs::read_to_string(&conf).unwrap();
        fs::write(
            &conf,
            text.replace("${TOPDIR}/../meta-mine", "${TOPDIR}/../links/mine"),
        )
        .unwrap();
        let app = root.join("meta-mine/recipes-app/app/app_0.1.bb");
        let text = fs::read_to_string(&app).unwrap();
        fs::write(&app, format!("{text}WHERE := \"${{THISDIR}}\"\n")).unwrap();
    });
    let out = run(&f, edits(vec![append(APP, "SUMMARY = \"Ours\"")]))
        .await
        .unwrap();
    let rows = rows(&out);
    assert!(
        rows.iter().any(|r| r.starts_with("app\tSUMMARY\t")),
        "{out}"
    );
    assert_eq!(rows.len(), 1, "{out}");
    assert!(!out.contains("souschef"), "{out}");
}

fn warnings(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.starts_with("warning: ")).collect()
}

const LIBFOO: &str = "meta-core:recipes-core/libfoo/libfoo_2.0.bb";

#[tokio::test]
async fn a_new_dependency_nothing_provides_is_reported() {
    let f = fx(|_| {});
    let out = run(
        &f,
        edits(vec![append(
            APP,
            "DEPENDS += \"libfoo-dev hello nosuch\"\nRDEPENDS:${PN} += \"hello libfoo-dev nopackage\"\n\
             PACKAGECONFIG = \"x\"\nPACKAGECONFIG[x] = \"--x,,libx\"",
        )]),
    )
    .await
    .unwrap();
    let w = warnings(&out);
    assert_eq!(w.len(), 4, "{out}");
    assert!(
        w[0].starts_with("warning: nothing provides libx, which app now needs (PACKAGECONFIG[x] at meta-mine:recipes-app/app/app_0.1.bb:"),
        "{out}"
    );
    assert!(
        w[1].contains("libfoo-dev, which app now needs (DEPENDS at ")
            && w[1].contains("it is a package, and DEPENDS takes the names recipes provide"),
        "{out}"
    );
    assert!(w[2].contains("nothing provides nosuch,"), "{out}");
    assert!(
        w[3].contains("nothing provides nopackage, which app now needs (RDEPENDS:app at ")
            && w[3].ends_with("\"Nothing RPROVIDES\""),
        "{out}"
    );
}

#[tokio::test]
async fn dependencies_that_exist_or_that_the_host_has_are_not_reported() {
    let f = fx(|_| {});
    let out = run(
        &f,
        edits(vec![
            append(APP, "DEPENDS += \"hello bash-native fresh\""),
            append("build:conf/local.conf", "ASSUME_PROVIDED = \"bash-native\""),
            content(
                "meta-mine:recipes-app/other/other_1.0.bb",
                "LICENSE = \"CLOSED\"\nPROVIDES += \"fresh\"\n",
            ),
        ]),
    )
    .await
    .unwrap();
    assert!(warnings(&out).is_empty(), "{out}");
}

#[tokio::test]
async fn a_removed_provider_others_need_is_reported() {
    let f = fx(|_| {});
    let out = run(
        &f,
        edits(vec![Edit {
            file: LIBFOO.into(),
            delete: true,
            ..Edit::default()
        }]),
    )
    .await
    .unwrap();
    let w = warnings(&out);
    assert!(
        w.iter().any(|l| l.contains(
            "libfoo no longer provides libfoo, nor does anything else, and 1 recipe still needs it to build: app"
        )),
        "{out}"
    );
    assert!(
        w.iter()
            .any(|l| l.contains("1 recipe still needs it at run time: app")),
        "{out}"
    );
}

#[tokio::test]
async fn a_recipe_the_change_makes_bitbake_skip_is_reported() {
    let f = fx(|_| {});
    let out = run(
        &f,
        edits(vec![append(LIBFOO, "SKIP_RECIPE[libfoo] = \"broken\"")]),
    )
    .await
    .unwrap();
    assert!(
        rows(&out)
            .iter()
            .any(|r| r.starts_with("libfoo\t(recipe)\tBitBake now skips it: SKIP_RECIPE[libfoo]")),
        "{out}"
    );
    assert!(
        warnings(&out)
            .iter()
            .any(|w| w.contains("libfoo no longer provides libfoo (skipped: ")),
        "{out}"
    );
}
