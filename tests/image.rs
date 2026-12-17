//! The `image` tool on copies of the fixture workspace holding an image recipe, the recorded
//! package data tree (`tests/fixtures/outputs/pkgdata/`, see tests/pkgdata.rs), a manifest
//! in the format of `oe.utils.format_pkg_list(pkgs, "ver")`, and a buildhistory repository
//! with the files `buildhistory.bbclass` writes. Hand-written from OE-core Wrynose's source,
//! not from a build.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sous_chef::bitbake::JobTable;
use sous_chef::handles::HandleStore;
use sous_chef::index::Index;
use sous_chef::mcp::Ctx;
use sous_chef::mcp::tools::image::{self, Args, Show};
use sous_chef::workspace::Workspace;

/// The lines of OE-core Wrynose `classes-recipe/image.bbclass` (27-87) and
/// `image-artifact-names.bbclass` that decide what is installed and the manifest's name.
const IMAGE_CLASS: &str = r#"IMAGE_FEATURES ?= ""
IMAGE_FEATURES[type] = "list"
FEATURE_INSTALL = "${@' '.join(oe.packagegroup.required_packages(oe.data.typed_value('IMAGE_FEATURES', d), d))}"
FEATURE_INSTALL_OPTIONAL = "${@' '.join(oe.packagegroup.optional_packages(oe.data.typed_value('IMAGE_FEATURES', d), d))}"
FEATURE_PACKAGES_compat = "libfoo-compat"
FEATURE_PACKAGES_docs = "hello-doc"
FEATURE_PACKAGES_docs[optional] = "1"
IMAGE_INSTALL ?= ""
export PACKAGE_INSTALL ?= "${IMAGE_INSTALL} ${ROOTFS_BOOTSTRAP_INSTALL} ${FEATURE_INSTALL}"
PACKAGE_INSTALL_ATTEMPTONLY ?= "${FEATURE_INSTALL_OPTIONAL}"
PACKAGES = ""
DEPLOY_DIR_IMAGE ?= "${TMPDIR}/deploy/images/${MACHINE}"
IMAGE_BASENAME ?= "${PN}"
IMAGE_LINK_NAME ?= "${IMAGE_BASENAME}-${MACHINE}.rootfs"
"#;

struct Fx {
    _cache: tempfile::TempDir,
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ctx: Ctx,
}

fn put(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

/// Copies a directory, symlinks as symlinks.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let ty = e.file_type().unwrap();
        let dst = to.join(e.file_name());
        if ty.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(e.path()).unwrap(), &dst).unwrap();
        } else if ty.is_dir() {
            copy_tree(&e.path(), &dst);
        } else {
            fs::copy(e.path(), &dst).unwrap();
        }
    }
}

fn fx(features: &str, manifest: Option<&str>) -> Fx {
    let (tmp, root) = common::temp_ws();
    let root = fs::canonicalize(root).unwrap();
    put(&root, "meta-core/classes-recipe/image.bbclass", IMAGE_CLASS);
    put(
        &root,
        "meta-mine/recipes-image/demo/demo-image_1.0.bb",
        &format!(
            "SUMMARY = \"Demo\"\nLICENSE = \"MIT\"\ninherit image\nDEMO_BASE = \"hello\"\nIMAGE_INSTALL = \"${{DEMO_BASE}}\"\nIMAGE_FEATURES += \"{features}\"\n"
        ),
    );
    let bb = root.join("meta-core/conf/bitbake.conf");
    let mut s = fs::read_to_string(&bb).unwrap();
    s.push_str("PKGDATA_DIR = \"${TMPDIR}/pkgdata/${MACHINE}\"\n");
    fs::write(&bb, s).unwrap();
    copy_tree(
        &common::fixture_path("outputs/pkgdata/qemux86"),
        &root.join("build/tmp/pkgdata/qemux86"),
    );
    if let Some(m) = manifest {
        put(
            &root,
            "build/tmp/deploy/images/qemux86/demo-image-qemux86.rootfs.manifest",
            m,
        );
    }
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

fn args(show: Option<Show>, package: Option<&str>) -> Args {
    Args {
        image: "demo-image".into(),
        show,
        package: package.map(str::to_string),
        add: Vec::new(),
        update: Vec::new(),
        from: None,
        to: None,
        budget_tokens: Some(3000),
        format: None,
    }
}

async fn ok(f: &Fx, a: Args) -> String {
    image::run(&f.ctx, a)
        .await
        .unwrap()
        .replace(&f.root.display().to_string(), "<ws>")
}

async fn err(f: &Fx, a: Args) -> String {
    image::run(&f.ctx, a).await.unwrap_err().to_string()
}

const MANIFEST: &str =
    "hello i686 1.1-r0\nhello-dbg i686 1.1-r0\nhello-doc i686 1.1-r0\nlibfoo2 i686 2.0-r0\n";

#[tokio::test]
async fn contents_by_size_with_the_reason_for_each() {
    let f = fx("docs", Some(MANIFEST));
    let out = ok(&f, args(None, None)).await;
    insta::assert_snapshot!("image_contents", out);
}

#[tokio::test]
async fn why_follows_dependencies_to_the_statement_in_the_image() {
    let f = fx("docs", Some(MANIFEST));
    let out = ok(&f, args(None, Some("libfoo2"))).await;
    insta::assert_snapshot!("image_why", out);
    // By its recipe-space name, and by a name it provides.
    for n in ["libfoo", "libfoo-compat"] {
        let out = ok(&f, args(None, Some(n))).await;
        assert!(
            out.contains(&format!("note: {n} is installed as libfoo2")),
            "{out}"
        );
    }
}

#[tokio::test]
async fn a_second_reason_is_listed_and_counts() {
    // The feature asks for what libfoo2 provides, so hello no longer brings it in alone.
    let f = fx("compat", Some(MANIFEST));
    let out = ok(&f, args(None, Some("libfoo2"))).await;
    assert!(
        out.contains(
            "1\tlibfoo2\tFEATURE_PACKAGES_compat\tmeta-core:classes-recipe/image.bbclass:5; feature compat at meta-mine:recipes-image/demo/demo-image_1.0.bb:6"
        ),
        "{out}"
    );
    assert!(out.contains("also\tlibfoo2\tRDEPENDS of hello\t"), "{out}");
    let out = ok(&f, args(None, Some("hello"))).await;
    assert!(
        out.contains("brings in no package that nothing else asks for"),
        "{out}"
    );
}

#[tokio::test]
async fn a_package_nothing_asks_for_is_not_explained() {
    let f = fx("docs", Some(MANIFEST));
    let out = ok(&f, args(None, Some("hello-dbg"))).await;
    assert!(
        out.contains("-\thello-dbg\tnot reached from the image's variables\t-"),
        "{out}"
    );
    assert!(out.contains("complementary package"), "{out}");
}

#[tokio::test]
async fn what_is_missing_is_said() {
    let f = fx("docs", Some(MANIFEST));
    let e = err(&f, args(None, Some("hell"))).await;
    assert!(
        e.contains("it is not installed") && e.contains("hello"),
        "{e}"
    );
    let e = err(&f, args(Some(Show::Why), None)).await;
    assert!(e.contains("needs package"), "{e}");
    let e = err(&f, args(Some(Show::Changes), None)).await;
    assert!(e.contains("INHERIT += \"buildhistory\""), "{e}");
    let e = err(&fx("docs", None), args(None, None)).await;
    assert!(e.contains("build the image first"), "{e}");
}

// ---- buildhistory ----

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
        .env("GIT_AUTHOR_DATE", "2026-01-02T03:04:05+00:00")
        .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05+00:00")
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
}

fn record(f: &Fx, sizes: &str, total: u64) {
    let top = f.root.join("build/buildhistory");
    if !top.exists() {
        fs::create_dir_all(&top).unwrap();
        git(&top, &["init", "-q"]);
    }
    let d = "images/qemux86/glibc/demo-image";
    put(&top, &format!("{d}/installed-package-sizes.txt"), sizes);
    put(
        &top,
        &format!("{d}/image-info.txt"),
        &format!("DISTRO = testdistro\nIMAGESIZE = {total}\n"),
    );
    git(&top, &["add", "-A"]);
    git(&top, &["commit", "-q", "-m", "build"]);
}

#[tokio::test]
async fn changes_between_the_last_two_builds() {
    let f = fx("docs", Some(MANIFEST));
    record(&f, "69\tKiB\tlibfoo2\n15\tKiB\thello\n3\tKiB\told\n", 1000);
    let e = err(&f, args(Some(Show::Changes), None)).await;
    assert!(e.contains("nothing to compare yet"), "{e}");
    record(&f, "90\tKiB\tlibfoo2\n15\tKiB\thello\n7\tKiB\tnew\n", 1040);
    let out = ok(&f, args(Some(Show::Changes), None)).await;
    let re = regex::Regex::new(r"\b[0-9a-f]{12}\b").unwrap();
    insta::assert_snapshot!("image_changes", re.replace_all(&out, "COMMIT"));
    let mut a = args(Some(Show::Changes), None);
    a.from = Some("--output=x".into());
    assert!(image::run(&f.ctx, a).await.is_err());
}
