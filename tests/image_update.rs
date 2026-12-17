//! `image` with `update`: what moving a layer to another revision does to an image. The core
//! layer `meta-k` is a git repository with the tags `old` and `new`; `meta-own` is not in one.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sous_chef::bitbake::JobTable;
use sous_chef::config::Config;
use sous_chef::handles::HandleStore;
use sous_chef::index::Index;
use sous_chef::mcp::Ctx;
use sous_chef::mcp::tools::image::{self, Args};
use sous_chef::workspace::Workspace;

const BITBAKE_CONF: &str = r#"TOPDIR ?= ""
TMPDIR = "${TOPDIR}/tmp"
FILE_DIRNAME = "${@os.path.dirname(d.getVar('FILE', False))}"
PN = "${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[0] or 'defaultpkgname'}"
PV = "${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[1] or '1.0'}"
BPN = "${PN}"
BP = "${BPN}-${PV}"
OVERRIDES = "${MACHINE}:pn-${PN}"
FILESPATH = "${FILE_DIRNAME}/files"
PACKAGES = "${PN}-dev ${PN}"
PKGDATA_DIR = "${TMPDIR}/pkgdata/${MACHINE}"
PACKAGE_CLASSES ?= "package_rpm"
require conf/local.conf
"#;

const LAYER_CONF: &str = r#"BBPATH .= ":${LAYERDIR}"
BBFILES += "${LAYERDIR}/recipes-*/*/*.bb ${LAYERDIR}/recipes-*/*/*.bbappend"
BBFILE_COLLECTIONS += "NAME"
BBFILE_PATTERN_NAME = "^${LAYERDIR}/"
LAYERSERIES_COMPAT_NAME = "wrynose"
"#;

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ctx: Ctx,
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn recipe(root: &Path, name: &str, body: &str) {
    put(
        root,
        &format!("meta-k/recipes-x/x/{name}.bb"),
        &format!("SUMMARY = \"x\"\n{body}"),
    );
}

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

/// The workspace at `old`; `next` makes `new` of it.
fn fixture(next: impl Fn(&Path)) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root: PathBuf = tmp.path().canonicalize().unwrap().join("ws");
    let core = LAYER_CONF.replace("NAME", "k") + "LAYERSERIES_CORENAMES = \"wrynose\"\n";
    for (p, t) in [
        (
            "build/conf/bblayers.conf",
            "BBPATH = \"${TOPDIR}\"\nBBFILES ?= \"\"\nBBLAYERS ?= \"${TOPDIR}/../meta-k ${TOPDIR}/../meta-own\"\n",
        ),
        ("build/conf/local.conf", "MACHINE ??= \"box\"\n"),
        ("meta-k/conf/layer.conf", core.as_str()),
        ("meta-k/conf/bitbake.conf", BITBAKE_CONF),
        ("meta-k/classes/base.bbclass", "addtask configure\n"),
        (
            "meta-k/classes/image.bbclass",
            "PACKAGE_INSTALL = \"${IMAGE_INSTALL}\"\nPACKAGES = \"\"\n",
        ),
        (
            "meta-own/conf/layer.conf",
            &LAYER_CONF.replace("NAME", "own"),
        ),
        ("meta-own/recipes-x/x/tool_1.%.bbappend", "EXTRA = \"1\"\n"),
        (
            "meta-k/recipes-x/x/files/fix.patch",
            "Upstream-Status: Backport\nCVE: CVE-2026-0001\n",
        ),
    ] {
        put(&root, p, t);
    }
    recipe(
        &root,
        "demo-image_1.0",
        "LICENSE = \"MIT\"\ninherit image\nIMAGE_INSTALL = \"tool lib\"\n",
    );
    recipe(
        &root,
        "tool_1.0",
        "LICENSE = \"MIT & Zlib\"\nDEPENDS = \"gen\"\nSRC_URI = \"file://fix.patch\"\nPACKAGECONFIG = \"a b\"\n",
    );
    recipe(&root, "lib_1.0", "LICENSE = \"MIT\"\n");
    recipe(&root, "gen_1.0", "LICENSE = \"MIT\"\n");
    recipe(&root, "unused_1.0", "LICENSE = \"MIT\"\n");
    let k = root.join("meta-k");
    git(&k, &["init", "-q", "-b", "main"]);
    git(&k, &["add", "-A"]);
    git(&k, &["commit", "-q", "-m", "old"]);
    git(&k, &["tag", "old"]);
    next(&root);
    git(&k, &["add", "-A"]);
    git(&k, &["commit", "-q", "--allow-empty", "-m", "new"]);
    git(&k, &["tag", "new"]);
    git(&k, &["checkout", "-q", "old"]);

    let ws = Workspace::discover(&Config {
        work_dir: root.clone(),
        build_dir: Some(root.join("build")),
        ..Config::default()
    })
    .unwrap();
    let cache = root.join("cache");
    let mut index = Index::open_in(&cache, &ws).unwrap();
    index.refresh(&ws).unwrap();
    let handles = HandleStore::open(&cache.join("handles")).unwrap();
    Fx {
        _tmp: tmp,
        root,
        ctx: Ctx {
            config: Default::default(),
            workspace: ws,
            index: tokio::sync::Mutex::new(index),
            handles,
            jobs: JobTable::new(),
        },
    }
}

async fn update(f: &Fx, to: &[&str]) -> Result<String, String> {
    image::run(
        &f.ctx,
        Args {
            image: "demo-image".into(),
            show: None,
            package: None,
            add: Vec::new(),
            update: to.iter().map(|s| s.to_string()).collect(),
            from: None,
            to: None,
            budget_tokens: Some(5000),
            format: None,
        },
    )
    .await
    .map_err(|e| e.to_string())
}

/// The rows without their pointers.
fn rows(out: &str) -> Vec<String> {
    out.lines()
        .skip(1)
        .filter(|l| l.contains('\t'))
        .map(|l| l.rsplit_once('\t').unwrap().0.replace('\t', " | "))
        .collect()
}

fn remove(root: &Path, name: &str) {
    fs::remove_file(root.join(format!("meta-k/recipes-x/x/{name}.bb"))).unwrap();
}

#[tokio::test]
async fn versions_fixes_licences_and_options() {
    let f = fixture(|root| {
        remove(root, "tool_1.0");
        recipe(
            root,
            "tool_1.1",
            "LICENSE = \"Zlib AND MIT\"\nDEPENDS = \"gen\"\nSRC_URI = \"file://CVE-2026-0002.patch\"\nPACKAGECONFIG = \"b c\"\nCVE_STATUS[CVE-2026-0003] = \"fixed-version: it is\"\n",
        );
        put(root, "meta-k/recipes-x/x/files/CVE-2026-0002.patch", "x\n");
        recipe(root, "lib_1.0", "LICENSE = \"ISC\"\n");
        remove(root, "gen_1.0");
        recipe(root, "gen_2.0", "LICENSE = \"ISC\"\n");
        remove(root, "unused_1.0");
        recipe(root, "unused_2.0", "LICENSE = \"MIT\"\n");
    });
    let expected = [
        "lib | license | MIT -> ISC",
        "tool | version | 1.0 -> 1.1",
        "tool | cve | patched: CVE-2026-0002",
        "tool | cve | status set: CVE-2026-0003 (fixed-version)",
        "tool | cve | patch gone with the new version: CVE-2026-0001",
        "tool | PACKAGECONFIG | +c -a",
        "tool | bbappend | applies to tool_1.0 -> tool_1.1",
        "gen (build only) | version | 1.0 -> 2.0",
    ];
    let out = update(&f, &["meta-k=new"]).await.unwrap();
    assert_eq!(rows(&out), expected, "{out}");
    assert!(
        out.contains("2 packages -> 2; 2 of its recipes change, and 1 that are only used to build it; 1 CVEs newly patched"),
        "{out}"
    );
    assert!(!out.contains("warning") && !out.contains("unused"), "{out}");
    // Nothing was checked out.
    assert!(f.root.join("meta-k/recipes-x/x/tool_1.0.bb").is_file());

    // The same for an update that is made already.
    git(&f.root.join("meta-k"), &["checkout", "-q", "new"]);
    let out = update(&f, &["meta-k=old..HEAD"]).await.unwrap();
    assert_eq!(rows(&out), expected, "{out}");
    // And none between a revision and itself.
    let out = update(&f, &["meta-k=HEAD"]).await.unwrap();
    assert!(rows(&out).is_empty(), "{out}");
}

#[tokio::test]
async fn what_would_stop_the_build() {
    let f = fixture(|root| {
        remove(root, "tool_1.0");
        recipe(
            root,
            "tool_2.0",
            "LICENSE = \"MIT\"\nDEPENDS = \"absent\"\nRDEPENDS:${PN} = \"missing more\"\n",
        );
        recipe(root, "more_1.0", "LICENSE = \"MIT\"\n");
        put(
            root,
            "meta-k/conf/layer.conf",
            &(LAYER_CONF
                .replace("NAME", "k")
                .replace("wrynose", "blacksail")
                + "LAYERSERIES_CORENAMES = \"blacksail\"\n"),
        );
    });
    let out = update(&f, &["meta-k=new"]).await.unwrap();
    for w in [
        "warning: would stop the build: nothing provides missing, which tool needs",
        "warning: would stop the build: nothing provides absent, which tool has in DEPENDS",
        "warning: would stop the build: meta-own:recipes-x/x/tool_1.%.bbappend matches no recipe any more",
        "warning: would stop the build: the core layer is then for blacksail, which LAYERSERIES_COMPAT of these layers does not name: meta-own;",
    ] {
        assert!(out.contains(w), "{w}\n{out}");
    }
    assert!(
        rows(&out)[0].starts_with("more | package added | more: "),
        "{out}"
    );
}

#[tokio::test]
async fn a_changed_patch_and_a_skipped_recipe() {
    let f = fixture(|root| {
        put(
            root,
            "meta-k/recipes-x/x/files/fix.patch",
            "Upstream-Status: Backport\nCVE: CVE-2026-0001\nmore\n",
        );
        recipe(
            root,
            "lib_1.0",
            "LICENSE = \"MIT\"\nSKIP_RECIPE[lib] = \"not here\"\n",
        );
    });
    let out = update(&f, &["meta-k=new"]).await.unwrap();
    assert!(
        out.contains("changed in other ways than shown here: tool;"),
        "{out}"
    );
    assert!(out.contains("nothing provides lib"), "{out}");
    assert!(out.contains("BitBake would skip lib: "), "{out}");
}

#[tokio::test]
async fn local_work_is_named() {
    let f = fixture(|_| {});
    let k = f.root.join("meta-k");
    git(&k, &["checkout", "-q", "-b", "mine"]);
    recipe(&f.root, "lib_1.0", "LICENSE = \"ISC\"\n");
    git(&k, &["commit", "-q", "-a", "-m", "mine"]);
    recipe(&f.root, "lib_1.0", "LICENSE = \"0BSD\"\n");
    let out = update(&f, &["meta-k=new"]).await.unwrap();
    assert_eq!(rows(&out), ["lib | license | 0BSD -> MIT"], "{out}");
    assert!(
        out.contains("note: 1 commits of meta-k are not in new"),
        "{out}"
    );
    assert!(out.contains("meta-k has uncommitted changes"), "{out}");
}

#[tokio::test]
async fn refusals() {
    let f = fixture(|root| {
        put(
            root,
            "meta-k/conf/layer.conf",
            "LAYERNAME = \"k\"\nLAYERSERIES_CORENAMES = \"garburn\"\nLAYERSERIES_COMPAT = \"garburn\"\n",
        );
    });
    for (to, why) in [
        ("meta-k", "no `=`"),
        ("meta-k=", "a revision is missing"),
        ("meta-k=--all", "refused"),
        ("meta-k=nowhere", "nothing is fetched"),
        ("meta-x=new", "meta-x"),
        ("meta-own=new", "in no git repository"),
        ("meta-k=new", "new layer.conf format"),
    ] {
        let e = update(&f, &[to]).await.unwrap_err();
        assert!(e.contains(why), "{to}: {e}");
    }
    let e = update(&f, &["meta-k=old", "meta-k=new"]).await.unwrap_err();
    assert!(e.contains("named twice"), "{e}");
}
