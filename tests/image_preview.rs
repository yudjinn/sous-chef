//! `image` with `show=preview` on a small workspace: recipes that were built (package data
//! written here in the format of `oe.packagedata`) and recipes that were not.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use sous_chef::bitbake::JobTable;
use sous_chef::config::Config;
use sous_chef::handles::HandleStore;
use sous_chef::index::Index;
use sous_chef::mcp::Ctx;
use sous_chef::mcp::tools::image::{self, Args, Show};
use sous_chef::workspace::Workspace;

const BITBAKE_CONF: &str = r#"TOPDIR ?= ""
TMPDIR = "${TOPDIR}/tmp"
FILE_DIRNAME = "${@os.path.dirname(d.getVar('FILE', False))}"
PN = "${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[0] or 'defaultpkgname'}"
PV = "${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[1] or '1.0'}"
BPN = "${PN}"
OVERRIDES = "${MACHINE}:pn-${PN}"
PACKAGES = "${PN}-dev ${PN}"
PACKAGES_DYNAMIC = "^${PN}-locale-.*"
PKGDATA_DIR = "${TMPDIR}/pkgdata/${MACHINE}"
PACKAGE_CLASSES ?= "package_rpm"
require conf/local.conf
"#;

const IMAGE_CLASS: &str = r#"IMAGE_FEATURES ?= ""
IMAGE_FEATURES[type] = "list"
ROOTFS_BOOTSTRAP_INSTALL = "run-postinsts"
FEATURE_INSTALL = "${@' '.join(oe.packagegroup.required_packages(oe.data.typed_value('IMAGE_FEATURES', d), d))}"
FEATURE_PACKAGES_ssh-small = "small-ssh"
FEATURE_PACKAGES_ssh-big = "big-ssh"
IMAGE_FEATURES_REPLACES_ssh-big = "ssh-small"
COMPLEMENTARY_GLOB[dev-pkgs] = "*-dev"
IMAGE_INSTALL ?= ""
PACKAGE_INSTALL ?= "${IMAGE_INSTALL} ${ROOTFS_BOOTSTRAP_INSTALL} ${FEATURE_INSTALL}"
ROOTFS_RO_UNNEEDED ??= "${ROOTFS_BOOTSTRAP_INSTALL} alt"
PACKAGES = ""
DEPLOY_DIR_IMAGE ?= "${TMPDIR}/deploy/images/${MACHINE}"
IMAGE_LINK_NAME ?= "${PN}-${MACHINE}.rootfs"
"#;

struct Fx {
    _cache: tempfile::TempDir,
    _tmp: tempfile::TempDir,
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
        &format!("SUMMARY = \"x\"\nLICENSE = \"MIT\"\n{body}"),
    );
}

/// What `do_package` leaves of one package. `lib`: it holds a shared library.
fn built(root: &Path, pn: &str, pkg: &str, runtime: &str, size: u32, deps: &str, lib: bool) {
    let d = root.join("build/tmp/pkgdata/box");
    let rel = |p: &str| format!("build/tmp/pkgdata/box/{p}");
    let mut list = fs::read_to_string(d.join(pn)).unwrap_or_else(|_| "PACKAGES:".into());
    list = format!("{} {pkg}\n", list.trim_end());
    put(root, &rel(pn), &list);
    put(
        root,
        &rel(&format!("runtime/{pkg}")),
        &format!(
            "PN: {pn}\nPV: 1.0\nPKG:{pkg}: {runtime}\nRDEPENDS:{pkg}: {deps}\nPKGSIZE:{pkg}: {size}\n"
        ),
    );
    put(root, &rel(&format!("runtime/{pkg}.packaged")), "");
    for n in [pkg, runtime] {
        put(root, &rel(&format!("runtime-rprovides/{n}/{pkg}")), "");
    }
    fs::create_dir_all(d.join("runtime-reverse")).unwrap();
    std::os::unix::fs::symlink(
        format!("../runtime/{pkg}"),
        d.join("runtime-reverse").join(runtime),
    )
    .unwrap();
    if lib {
        put(
            root,
            &rel(&format!("shlibs2/{pkg}.list")),
            "libx.so.1:/usr/lib:1.0\n",
        );
    }
}

/// `edit` changes the workspace before it is read.
fn fixture(edit: impl Fn(&Path)) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root: PathBuf = tmp.path().canonicalize().unwrap().join("ws");
    for (p, t) in [
        (
            "build/conf/bblayers.conf",
            "BBPATH = \"${TOPDIR}\"\nBBFILES ?= \"\"\nBBLAYERS ?= \"${TOPDIR}/../meta-k\"\n",
        ),
        ("build/conf/local.conf", "MACHINE ??= \"box\"\n"),
        (
            "meta-k/conf/layer.conf",
            "BBPATH .= \":${LAYERDIR}\"\nBBFILES += \"${LAYERDIR}/recipes-*/*/*.bb\"\nBBFILE_COLLECTIONS += \"k\"\nBBFILE_PATTERN_k = \"^${LAYERDIR}/\"\nLAYERSERIES_COMPAT_k = \"wrynose\"\n",
        ),
        ("meta-k/conf/bitbake.conf", BITBAKE_CONF),
        ("meta-k/classes/base.bbclass", "addtask configure\n"),
        (
            "meta-k/classes/packagegroup.bbclass",
            "ALLOW_EMPTY:${PN} = \"1\"\n",
        ),
        ("meta-k/classes/image.bbclass", IMAGE_CLASS),
    ] {
        put(&root, p, t);
    }
    let r = |name: &str, body: &str| recipe(&root, name, body);
    r(
        "demo-image_1.0",
        "inherit image\nIMAGE_INSTALL = \"group\"\n",
    );
    r(
        "group_1.0",
        "inherit packagegroup\nRDEPENDS:${PN} = \"tool\"\n",
    );
    r(
        "tool_1.0",
        "DEPENDS = \"zed\"\nRRECOMMENDS:${PN} = \"extra\"\n",
    );
    r("extra_1.0", "");
    r("gone_1.0", "");
    r("zed_1.0", "");
    r("alt_1.0", "");
    r("run-postinsts_1.0", "RDEPENDS:${PN} = \"flock\"\n");
    r("flock_1.0", "");
    r("small-ssh_1.0", "");
    r("big-ssh_1.0", "");
    r(
        "fresh_1.0",
        "DEPENDS = \"zed other some-native virtual/libc\"\nRDEPENDS:${PN} = \"extra\"\n",
    );
    r("other_1.0", "");
    // `alt` is what a class adds: no statement names it. `gone` was in the group then.
    built(&root, "group", "group", "group", 0, "tool gone", false);
    built(
        &root,
        "tool",
        "tool",
        "tool",
        500,
        "libz1 (>= 1.0) alt",
        false,
    );
    built(&root, "tool", "tool-dev", "tool-dev", 7, "", false);
    built(&root, "extra", "extra", "extra", 40, "", false);
    built(&root, "gone", "gone", "gone", 60, "", false);
    built(&root, "zed", "zed", "libz1", 300, "", true);
    built(&root, "zed", "zed-dev", "libz-dev", 9, "", false);
    built(&root, "alt", "alt", "alt", 5, "", false);
    put(
        &root,
        "build/tmp/deploy/images/box/demo-image-box.rootfs.manifest",
        "alt all 1.0\nextra all 1.0\ngone all 1.0\ngroup all 1.0\nlibz1 all 1.0\ntool all 1.0\n",
    );
    edit(&root);

    let ws = Workspace::discover(&Config {
        work_dir: root.clone(),
        build_dir: Some(root.join("build")),
        ..Config::default()
    })
    .unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut index = Index::open_in(cache.path(), &ws).unwrap();
    index.refresh(&ws).unwrap();
    let handles = HandleStore::open(&cache.path().join("handles")).unwrap();
    Fx {
        _cache: cache,
        _tmp: tmp,
        ctx: Ctx {
            config: Default::default(),
            workspace: ws,
            index: tokio::sync::Mutex::new(index),
            handles,
            jobs: JobTable::new(),
        },
    }
}

async fn preview(f: &Fx, add: &[&str], package: Option<&str>) -> Result<String, String> {
    image::run(
        &f.ctx,
        Args {
            image: "demo-image".into(),
            show: Some(Show::Preview),
            package: package.map(str::to_string),
            add: add.iter().map(|s| s.to_string()).collect(),
            update: Vec::new(),
            from: None,
            to: None,
            budget_tokens: Some(5000),
            format: None,
        },
    )
    .await
    .map_err(|e| e.to_string())
}

fn rows(out: &str) -> Vec<&str> {
    out.lines().skip(1).filter(|l| l.contains('\t')).collect()
}

fn local(root: &Path, line: &str) {
    put(
        root,
        "build/conf/local.conf",
        &format!("MACHINE ??= \"box\"\n{line}\n"),
    );
}

#[tokio::test]
async fn against_the_last_image() {
    // The group no longer names `gone`: a package group has no files, so its recipe decides,
    // not what was recorded. `alt` and `libz1` are only recorded, and stay.
    let out = preview(&fixture(|_| {}), &[], None).await.unwrap();
    assert_eq!(
        rows(&out),
        ["remove\tgone\t60\tgone\tnothing found that needs it"],
        "{out}"
    );
    assert!(
        out.contains("demo-image: 5 packages, 845 bytes; the last image has 6, 905 bytes"),
        "{out}"
    );
    assert!(out.contains("5 packages stay as they are"), "{out}");
    assert!(
        out.contains("run-postinsts is left out") && !out.contains("flock"),
        "{out}"
    );
}

#[tokio::test]
async fn a_package_that_is_not_built() {
    let out = preview(&fixture(|_| {}), &["fresh"], None).await.unwrap();
    assert_eq!(
        rows(&out),
        [
            "add\tfresh\t-\tfresh\ttrial",
            "remove\tgone\t60\tgone\tnothing found that needs it",
            "perhaps\tother\t-\tother\tDEPENDS of fresh",
        ],
        "{out}"
    );
    assert!(
        out.contains("845 bytes, without 1 of unknown size"),
        "{out}"
    );
    assert!(out.contains("not known: fresh, other;"), "{out}");
    let out = preview(&fixture(|_| {}), &["nonsense"], None)
        .await
        .unwrap();
    assert!(
        out.contains("warning: nothing provides nonsense (trial): the build would stop"),
        "{out}"
    );
}

#[tokio::test]
async fn without_an_image_or_package_data() {
    let f = fixture(|root| fs::remove_dir_all(root.join("build/tmp")).unwrap());
    let out = preview(&f, &[], None).await.unwrap();
    assert_eq!(
        rows(&out),
        [
            "in\textra\t-\textra\tRRECOMMENDS of tool",
            "in\tgroup\t-\tgroup\tIMAGE_INSTALL",
            "in\ttool\t-\ttool\tRDEPENDS of group",
            "perhaps\tzed\t-\tzed\tDEPENDS of tool",
        ],
        "{out}"
    );
    assert!(out.contains("there is no image to compare with"), "{out}");
}

#[tokio::test]
async fn why_a_package_would_be_there() {
    let f = fixture(|_| {});
    // By its name in the recipe.
    let out = preview(&f, &[], Some("zed")).await.unwrap();
    assert_eq!(
        rows(&out),
        [
            "1\tgroup\tIMAGE_INSTALL\tmeta-k:recipes-x/x/demo-image_1.0.bb:4",
            "2\ttool\tRDEPENDS of group\tmeta-k:recipes-x/x/group_1.0.bb:4",
            "3\tlibz1\tRDEPENDS of tool\tadded by do_package",
        ],
        "{out}"
    );
    assert!(out.contains("note: zed is installed as libz1"), "{out}");
    let e = preview(&f, &[], Some("gone")).await.unwrap_err();
    assert!(e.contains("gone in the preview of demo-image"), "{e}");
}

#[tokio::test]
async fn features_and_complementary_packages() {
    let f = fixture(|root| {
        recipe(
            root,
            "demo-image_1.0",
            "inherit image\nIMAGE_INSTALL = \"group gone\"\nIMAGE_FEATURES = \"ssh-small ssh-big dev-pkgs\"\n",
        )
    });
    let out = preview(&f, &[], None).await.unwrap();
    let all = rows(&out);
    // `ssh-big` replaces `ssh-small`.
    assert!(
        all.contains(&"add\tbig-ssh\t-\tbig-ssh\tFEATURE_PACKAGES_ssh-big"),
        "{out}"
    );
    assert!(!out.contains("small-ssh"), "{out}");
    assert!(
        all.contains(&"add\ttool-dev\t7\ttool\tfeature dev-pkgs (optional)"),
        "{out}"
    );
    // `*-dev` of `libz1`, through its name in the recipe.
    assert!(
        all.contains(&"add\tlibz-dev\t9\tzed\tfeature dev-pkgs (optional)"),
        "{out}"
    );
}

#[tokio::test]
async fn what_is_kept_out() {
    let f = fixture(|root| {
        local(
            root,
            "PACKAGE_EXCLUDE = \"alt\"\nBAD_RECOMMENDATIONS = \"extra\"",
        )
    });
    let out = preview(&f, &[], None).await.unwrap();
    assert!(
        out.contains(
            "kept out by PACKAGE_EXCLUDE or BAD_RECOMMENDATIONS: alt (tool), extra (tool)"
        ),
        "{out}"
    );
    let removed = |out: &str| -> Vec<String> {
        rows(out)
            .iter()
            .filter(|l| l.starts_with("remove"))
            .map(|l| l.split('\t').nth(1).unwrap().to_string())
            .collect()
    };
    assert_eq!(removed(&out), ["gone", "extra", "alt"]);
    let f = fixture(|root| local(root, "NO_RECOMMENDATIONS = \"1\""));
    let out = preview(&f, &[], None).await.unwrap();
    assert_eq!(removed(&out), ["gone", "extra"], "{out}");
    let f = fixture(|root| local(root, "IMAGE_FEATURES = \"read-only-rootfs\""));
    let out = preview(&f, &[], None).await.unwrap();
    assert_eq!(removed(&out), ["gone", "alt"], "{out}");
}

#[tokio::test]
async fn scripts_for_the_first_boot() {
    let f = fixture(|root| {
        recipe(
            root,
            "fresh_1.0",
            "pkg_postinst_ontarget:${PN} () {\n\techo hi\n}\n",
        )
    });
    let out = preview(&f, &["fresh"], None).await.unwrap();
    assert!(
        out.contains("run-postinsts stays, for the scripts of fresh"),
        "{out}"
    );
    assert!(
        rows(&out).contains(&"add\tflock\t-\tflock\tRDEPENDS of run-postinsts"),
        "{out}"
    );
    // opkg takes out the package, not what it needed.
    let f = fixture(|root| local(root, "PACKAGE_CLASSES = \"package_ipk\""));
    let out = preview(&f, &[], None).await.unwrap();
    assert!(
        out.contains("add\tflock\t") && !out.contains("add\trun-postinsts"),
        "{out}"
    );
}

#[tokio::test]
async fn versions_and_packages_without_data() {
    let f = fixture(|root| {
        fs::rename(
            root.join("meta-k/recipes-x/x/tool_1.0.bb"),
            root.join("meta-k/recipes-x/x/tool_2.0.bb"),
        )
        .unwrap();
        let d = root.join("build/tmp/pkgdata/box");
        for p in [
            "zed",
            "runtime/zed",
            "runtime/zed.packaged",
            "runtime-reverse/libz1",
        ] {
            fs::remove_file(d.join(p)).unwrap();
        }
        fs::remove_dir_all(d.join("runtime-rprovides/libz1")).unwrap();
        fs::remove_dir_all(d.join("runtime-rprovides/zed")).unwrap();
    });
    let out = preview(&f, &[], None).await.unwrap();
    assert!(
        rows(&out).contains(&"update\ttool\t500\ttool\tversion 1.0 is now 2.0"),
        "{out}"
    );
    // Nothing says any more that `libz1` was zed's: no claim that it is removed.
    assert!(!out.contains("remove\tlibz1"), "{out}");
    assert!(out.contains("so not compared: libz1"), "{out}");
}

#[tokio::test]
async fn a_name_python_provides_is_not_called_missing() {
    // As mesa.inc gives `libegl-mesa` its `libegl`: nothing else sets RPROVIDES, and the tools'
    // variant of another recipe has the name too.
    let f = fixture(|root| {
        recipe(
            root,
            "mesh_1.0",
            "PACKAGES =+ \"libgl-mesh\"\npython () {\n    # It isn't there otherwise\n    for p in (\"libgl\", \"libgles\"):\n        fullp = p + \"-mesh\"\n        d.appendVar(\"RPROVIDES:\" + fullp, \" \" + p)\n}\n",
        );
        recipe(root, "vnd-native_1.0", "RPROVIDES:${PN} = \"libgl\"\n");
        recipe(root, "viewer_1.0", "RDEPENDS:${PN} = \"libgl absent\"\n");
    });
    let out = preview(&f, &["viewer"], None).await.unwrap();
    assert!(
        out.contains("nothing provides absent (viewer)") && !out.contains("provides libgl"),
        "{out}"
    );
    assert!(out.contains("perhaps\tlibgl\t-\tmesh\t"), "{out}");
}
