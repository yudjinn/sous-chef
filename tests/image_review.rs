//! `image` with `show=licenses` and `show=cves`, on an image that was never built.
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
FILESPATH = "${FILE_DIRNAME}/files"
PACKAGES = "${PN}-dev ${PN}"
PKGDATA_DIR = "${TMPDIR}/pkgdata/${MACHINE}"
DEPLOY_DIR_IMAGE = "${TMPDIR}/deploy/images/${MACHINE}"
PACKAGE_CLASSES ?= "package_rpm"
PREFERRED_PROVIDER_virtual/kernel = "kern"
SPDXLICENSEMAP[GPLv3] = "GPL-3.0-only"
CVE_CHECK_STATUSMAP[fixed-version] = "Patched"
CVE_CHECK_STATUSMAP[not-applicable-config] = "Ignored"
CVE_CHECK_STATUSMAP[vulnerable-investigating] = "Unpatched"
require conf/local.conf
"#;

struct Fx {
    _tmp: tempfile::TempDir,
    ctx: Ctx,
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn fixture(local: &str, edit: impl Fn(&Path)) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root: PathBuf = tmp.path().canonicalize().unwrap().join("ws");
    let local = format!("MACHINE ??= \"box\"\n{local}\n");
    for (p, t) in [
        (
            "build/conf/bblayers.conf",
            "BBPATH = \"${TOPDIR}\"\nBBFILES ?= \"\"\nBBLAYERS ?= \"${TOPDIR}/../meta-k\"\n",
        ),
        ("build/conf/local.conf", local.as_str()),
        (
            "meta-k/conf/layer.conf",
            "BBPATH .= \":${LAYERDIR}\"\nBBFILES += \"${LAYERDIR}/recipes-*/*/*.bb\"\nBBFILE_COLLECTIONS += \"k\"\nBBFILE_PATTERN_k = \"^${LAYERDIR}/\"\nLAYERSERIES_COMPAT_k = \"wrynose\"\n",
        ),
        ("meta-k/conf/bitbake.conf", BITBAKE_CONF),
        ("meta-k/classes/base.bbclass", "addtask configure\n"),
        (
            "meta-k/classes/image.bbclass",
            // As in OE-core, python that is not run may write the link name.
            "PACKAGE_INSTALL = \"${IMAGE_INSTALL}\"\nPACKAGES = \"\"\nIMAGE_LINK_NAME ?= \"${PN}-${MACHINE}.rootfs\"\npython () {\n    if unknown(d):\n        d.setVar(\"IMAGE_LINK_NAME\", \"x\")\n}\n",
        ),
        (
            "meta-k/recipes-x/x/files/CVE-2026-0001.patch",
            "Upstream-Status: Backport\nCVE: CVE-2026-0001 CVE-2026-0002\n",
        ),
    ] {
        put(&root, p, t);
    }
    for (name, body) in [
        (
            "demo-image_1.0",
            "LICENSE = \"MIT\"\ninherit image\nIMAGE_INSTALL = \"tool lib lib-extra\"\n",
        ),
        (
            "tool_1.0",
            "LICENSE = \"GPLv3 & MIT\"\nSRC_URI = \"file://CVE-2026-0001.patch\"\nCVE_STATUS[CVE-2026-0003] = \"not-applicable-config: no server\"\nCVE_STATUS[CVE-2026-0004] = \"vulnerable-investigating: asked\"\n",
        ),
        (
            "lib_2.0",
            "LICENSE = \"GPL-2.0-only | MIT\"\nPACKAGES += \"${PN}-extra\"\nLICENSE:${PN}-extra = \"ISC\"\nCVE_STATUS_GROUPS = \"OLD\"\nOLD = \"CVE-2020-0001 CVE-2020-0002\"\nOLD[status] = \"fixed-version: long ago\"\n",
        ),
        (
            "kern_6.1",
            "LICENSE = \"GPL-2.0-only WITH Linux-syscall-note\"\nPROVIDES = \"kern virtual/kernel\"\n",
        ),
        ("unused_1.0", "LICENSE = \"Zlib\"\n"),
    ] {
        put(
            &root,
            &format!("meta-k/recipes-x/x/{name}.bb"),
            &format!("SUMMARY = \"x\"\n{body}"),
        );
    }
    edit(&root);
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
        ctx: Ctx {
            config: Default::default(),
            workspace: ws,
            index: tokio::sync::Mutex::new(index),
            handles,
            jobs: JobTable::new(),
        },
    }
}

async fn review(f: &Fx, show: Option<Show>, what: Option<&str>) -> Result<String, String> {
    image::run(
        &f.ctx,
        Args {
            image: "demo-image".into(),
            show,
            package: what.map(str::to_string),
            add: Vec::new(),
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

fn rows(out: &str) -> Vec<String> {
    out.lines()
        .skip(1)
        .filter(|l| l.contains('\t'))
        .map(|l| l.replace('\t', " | "))
        .collect()
}

#[tokio::test]
async fn licences_with_their_packages() {
    let f = fixture("", |_| {});
    let out = review(&f, Some(Show::Licenses), None).await.unwrap();
    assert_eq!(
        rows(&out),
        [
            "MIT | 2 | lib (a choice), tool",
            "GPL-2.0-only | 1 | lib (a choice)",
            "GPLv3 | 1 | tool",
            "ISC | 1 | lib",
            "GPL-2.0-only WITH Linux-syscall-note | 0 | kern",
        ],
        "{out}"
    );
    assert!(
        out.contains("3 packages of 2 recipes, 5 licences; INCOMPATIBLE_LICENSE is not set"),
        "{out}"
    );
    assert!(
        out.contains("beside the root file system, and counted without packages: kern"),
        "{out}"
    );
    let out = review(&f, Some(Show::Licenses), Some("GPL*"))
        .await
        .unwrap();
    assert_eq!(
        rows(&out),
        [
            "- | kern | GPL-2.0-only WITH Linux-syscall-note | meta-k:recipes-x/x/kern_6.1.bb",
            "lib | lib | GPL-2.0-only | MIT | meta-k:recipes-x/x/lib_2.0.bb",
            "tool | tool | GPLv3 & MIT | meta-k:recipes-x/x/tool_1.0.bb",
        ],
        "{out}"
    );
}

#[tokio::test]
async fn refused_licences() {
    // Only some packages of `lib` are refused, so BitBake does not skip the recipe; `do_rootfs`
    // stops. The image has the last word on its exceptions.
    let f = fixture(
        "INCOMPATIBLE_LICENSE:pn-demo-image = \"ISC GPL-3.0-only\"",
        |_| {},
    );
    let out = review(&f, Some(Show::Licenses), None).await.unwrap();
    assert!(
        out.contains("warning: do_rootfs would stop: INCOMPATIBLE_LICENSE refuses lib-extra (ISC), tool (GPL-3.0-only)"),
        "{out}"
    );
    let f = fixture(
        "INCOMPATIBLE_LICENSE:pn-demo-image = \"ISC GPL-2.0-only\"\nINCOMPATIBLE_LICENSE_EXCEPTIONS = \"lib-extra:ISC\"",
        |_| {},
    );
    let out = review(&f, Some(Show::Licenses), None).await.unwrap();
    assert!(!out.contains("warning"), "{out}");
}

#[tokio::test]
async fn cves_of_the_metadata() {
    let f = fixture("", |_| {});
    let out = review(&f, Some(Show::Cves), None).await.unwrap();
    assert_eq!(
        rows(&out),
        [
            "tool | 1.0 | 1 | 2 | 1 | CVE-2026-0004 (vulnerable-investigating: asked) | meta-k:recipes-x/x/tool_1.0.bb",
            "lib | 2.0 | ? | 2 | 0 | - | meta-k:recipes-x/x/lib_2.0.bb",
        ],
        "{out}"
    );
    assert!(
        out.contains("3 recipes: 1 CVEs open by CVE_STATUS, others not known, 4 patched, 1 ignored; 1 recipes name none"),
        "{out}"
    );
    assert!(out.contains("no CVE report of a build was found"), "{out}");

    // A CVE id is enough, in any case.
    let out = review(&f, None, Some("cve-2026-0002")).await.unwrap();
    assert_eq!(
        rows(&out),
        ["tool | 1.0 | Patched | patched: CVE-2026-0001.patch | meta-k:recipes-x/x/tool_1.0.bb"],
        "{out}"
    );
    let out = review(&f, None, Some("CVE-2019-9999")).await.unwrap();
    assert!(rows(&out).is_empty(), "{out}");
    assert!(
        out.contains("names CVE-2019-9999. That does not say it is not affected"),
        "{out}"
    );
    let e = review(&f, Some(Show::Cves), Some("tool"))
        .await
        .unwrap_err();
    assert!(e.contains("is no CVE id"), "{e}");
}

#[tokio::test]
async fn cves_with_the_report_of_a_build() {
    let f = fixture("", |root| {
        put(
            root,
            "build/tmp/deploy/images/box/demo-image-box.rootfs.sbom-cve-check.yocto.json",
            r#"{"version": "1", "package": [
                {"name": "tool", "version": "1.0", "issue": [
                    {"id": "CVE-2026-0001", "status": "Unpatched", "scorev3": "9.8"},
                    {"id": "CVE-2026-0008", "status": "Unpatched", "scorev2": "0.0", "scorev3": "5.0"},
                    {"id": "CVE-2026-0009", "status": "Unpatched", "scorev3": "7.5", "scorev4": "8.4", "detail": "version-in-range", "description": "Needs backporting (fixed from 2.6.0)"}]},
                {"name": "lib", "version": "1.9", "issue": [
                    {"id": "CVE-2018-0001", "status": "Patched", "detail": "version-not-in-range"}]}]}"#,
        );
    });
    let out = review(&f, Some(Show::Cves), None).await.unwrap();
    // The patch was added after the report.
    assert!(
        rows(&out)[0].starts_with(
            "tool | 1.0 | 3 | 2 | 1 | CVE-2026-0004 (vulnerable-investigating: asked), CVE-2026-0009 (8.4), CVE-2026-0008 (5)"
        ),
        "{out}"
    );
    assert!(
        rows(&out)[1].starts_with("lib | 2.0 | 0 | 3 | 0 | -"),
        "{out}"
    );
    assert!(out.contains("3 recipes: 3 CVEs open, 5 patched"), "{out}");
    assert!(out.contains("for 2 of 3 recipes"), "{out}");
    assert!(
        out.contains("warning: the report is of another version of: lib (1.9)"),
        "{out}"
    );
    let out = review(&f, None, Some("CVE-2026-0009")).await.unwrap();
    assert!(
        rows(&out)[0].starts_with("tool | 1.0 | Unpatched | v4 8.4, v3 7.5, version-in-range, Needs backporting (fixed from 2.6.0)"),
        "{out}"
    );
}

#[tokio::test]
async fn the_report_of_cve_check() {
    // Other JSON files of the image are beside it, and newer.
    let f = fixture("", |root| {
        let dir = "build/tmp/deploy/images/box/demo-image-box.rootfs";
        put(
            root,
            &format!("{dir}.json"),
            r#"{"version": "1", "package": [{"name": "tool", "version": "1.0", "issue": [
                {"id": "CVE-2026-0009", "status": "Unpatched", "scorev3": "7.5"}]}]}"#,
        );
        put(root, &format!("{dir}.testdata.json"), "{}");
        put(root, &format!("{dir}.spdx.json"), "{}");
    });
    let out = review(&f, Some(Show::Cves), None).await.unwrap();
    assert!(out.contains("for 1 of 3 recipes"), "{out}");
    assert!(out.contains("CVE-2026-0009 (7.5)"), "{out}");
    assert!(!out.contains("was not read"), "{out}");
}
