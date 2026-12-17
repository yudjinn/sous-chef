//! The `kconfig` tool on a small kernel: a layer with the parts of `kernel.bbclass`,
//! `kernel-yocto.bbclass` and `cml1.bbclass` it looks at, feature files in the layer, and what
//! a build would have left (source tree, `.config`, unpacked metadata repository). Written by
//! hand; the same tool is checked against real builds in docs/bitbake-semantics.md ("Kernel
//! configuration") and tests/kmeta_live.rs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use sous_chef::bitbake::JobTable;
use sous_chef::config::Config;
use sous_chef::handles::HandleStore;
use sous_chef::index::Index;
use sous_chef::mcp::Ctx;
use sous_chef::mcp::tools::kconfig::{self, Args, Show};
use sous_chef::workspace::Workspace;

const CLASSES: &[(&str, &str)] = &[
    (
        "cml1.bbclass",
        "def find_cfgs(d):\n    return []\n\ncml1_do_configure() {\n\t:\n}\nEXPORT_FUNCTIONS do_configure\n",
    ),
    (
        "kernel.bbclass",
        "inherit cml1\nARCH = \"x86\"\nWORKDIR = \"${TOPDIR}/tmp/work/${PN}\"\nUNPACKDIR = \"${WORKDIR}/sources\"\n\
         S = \"${TOPDIR}/tmp/src\"\nB = \"${WORKDIR}/build\"\n",
    ),
    (
        "kernel-yocto.bbclass",
        "LINUX_KERNEL_TYPE ??= \"standard\"\nKMACHINE ?= \"${MACHINE}\"\ndo_kernel_metadata() {\n\
         \tscc --force -o x:cfg,merge,meta ${includes} $sccs_defconfig $bsp_definition $sccs $patches $KERNEL_FEATURES_FINAL\n}\n\
         do_kernel_configme() {\n\techo \"CONFIG_LOCALVERSION=\"\\\"${LINUX_VERSION_EXTENSION}\\\" >> ${B}/.config\n}\n",
    ),
];

const RECIPE: &str = "SUMMARY = \"k\"\nLICENSE = \"MIT\"\ninherit kernel kernel-yocto\n\
    SRC_URI = \"file://meta;type=kmeta;destsuffix=meta \\\n    git://example.org/cache;type=kmeta;destsuffix=cache;branch=x \\\n    \
    file://defconfig file://mine.cfg\"\nKERNEL_FEATURES = \"feat/usb.scc cfg/net.scc\"\n";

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

/// `edit` changes the workspace before it is read.
fn fixture(edit: impl Fn(&Path)) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap().join("ws");
    put(
        &root,
        "build/conf/bblayers.conf",
        "BBPATH = \"${TOPDIR}\"\nBBFILES ?= \"\"\nBBLAYERS ?= \"${TOPDIR}/../meta-k\"\n",
    );
    put(&root, "build/conf/local.conf", "MACHINE ??= \"box\"\n");
    let l = "meta-k";
    put(
        &root,
        &format!("{l}/conf/layer.conf"),
        "BBPATH .= \":${LAYERDIR}\"\nBBFILES += \"${LAYERDIR}/recipes-*/*/*.bb\"\nBBFILE_COLLECTIONS += \"k\"\nBBFILE_PATTERN_k = \"^${LAYERDIR}/\"\nLAYERSERIES_COMPAT_k = \"wrynose\"\n",
    );
    put(
        &root,
        &format!("{l}/conf/bitbake.conf"),
        "TOPDIR ?= \"\"\nFILE_DIRNAME = \"${@os.path.dirname(d.getVar('FILE', False))}\"\nPN = \"${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[0] or 'defaultpkgname'}\"\nPV = \"1.0\"\nBPN = \"${PN}\"\nBP = \"${BPN}-${PV}\"\nFILESPATH = \"${FILE_DIRNAME}/${BPN}\"\nOVERRIDES = \"${MACHINE}:pn-${PN}\"\nrequire conf/local.conf\ninclude conf/machine/${MACHINE}.conf\n",
    );
    put(
        &root,
        &format!("{l}/conf/machine/box.conf"),
        "PREFERRED_PROVIDER_virtual/kernel ?= \"linux-mini\"\n",
    );
    put(
        &root,
        &format!("{l}/classes/base.bbclass"),
        "addtask configure\n",
    );
    for (name, text) in CLASSES {
        put(&root, &format!("{l}/classes/{name}"), text);
    }
    let r = format!("{l}/recipes-kernel/linux");
    put(&root, &format!("{r}/linux-mini_1.0.bb"), RECIPE);
    let f = format!("{r}/linux-mini");
    put(
        &root,
        &format!("{f}/defconfig"),
        "CONFIG_NET=y\nCONFIG_USB=n\n",
    );
    put(
        &root,
        &format!("{f}/mine.cfg"),
        "CONFIG_WIFI=y\nCONFIG_GONE=y\nCONFIG_CRC=n\n",
    );
    put(
        &root,
        &format!("{f}/meta/feat/usb.scc"),
        "define KFEATURE_DESCRIPTION \"usb\"\nkconf hardware usb.cfg\n",
    );
    put(&root, &format!("{f}/meta/feat/usb.cfg"), "CONFIG_USB=y\n");
    let cache = "build/tmp/work/linux-mini/sources/cache";
    put(
        &root,
        &format!("{cache}/bsp/box.scc"),
        "define KMACHINE box\ndefine KTYPE standard\nkconf hardware box.cfg\n",
    );
    put(&root, &format!("{cache}/bsp/box.cfg"), "CONFIG_BOX=y\n");
    put(
        &root,
        &format!("{cache}/cfg/net.scc"),
        "kconf non-hardware net.cfg\n",
    );
    put(&root, &format!("{cache}/cfg/net.cfg"), "CONFIG_NET=y\n");
    put(
        &root,
        "build/tmp/src/Kconfig",
        "config NET\n\tbool \"net\"\nconfig PCI\n\tbool \"pci\"\nconfig USB\n\ttristate \"usb\"\nconfig BOX\n\tbool \"box\"\n\tselect CRC\nconfig CRC\n\tbool \"crc\"\nsource \"net/Kconfig\"\n",
    );
    put(
        &root,
        "build/tmp/src/net/Kconfig",
        "config WIFI\n\ttristate \"wifi\"\n\tdepends on NET && PCI\n",
    );
    put(
        &root,
        "build/tmp/work/linux-mini/build/.config",
        "CONFIG_NET=y\nCONFIG_USB=y\nCONFIG_BOX=y\nCONFIG_CRC=y\n# CONFIG_PCI is not set\n",
    );
    edit(&root);

    let ws = Workspace::discover(&Config {
        work_dir: root.clone(),
        build_dir: Some(root.join("build")),
        ..Config::default()
    })
    .unwrap();
    let cache = tempfile::tempdir().unwrap();
    let index = Index::open_in(cache.path(), &ws).unwrap();
    let handles = HandleStore::open(&cache.path().join("handles")).unwrap();
    Fx {
        _cache: cache,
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

async fn run(f: &Fx, show: Option<Show>, option: Option<&str>) -> String {
    kconfig::run(
        &f.ctx,
        Args {
            show,
            option: option.map(String::from),
            budget_tokens: Some(5000),
            ..Args::default()
        },
    )
    .await
    .unwrap()
}

fn files(out: &str) -> Vec<String> {
    out.lines()
        .skip(1)
        .filter(|l| l.contains('\t'))
        .map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            format!("{} {} {}", c[0], c[1].rsplit('/').next().unwrap(), c[4])
        })
        .collect()
}

#[tokio::test]
async fn fragments_in_merge_order_with_what_asks_for_them() {
    let f = fixture(|_| {});
    let out = run(&f, None, None).await;
    assert_eq!(
        files(&out),
        [
            "1 defconfig SRC_URI",
            "2 box.cfg KMACHINE box",
            "3 mine.cfg SRC_URI",
            "4 usb.cfg KERNEL_FEATURES feat/usb.scc",
            "5 net.cfg KERNEL_FEATURES cfg/net.scc",
        ],
        "{out}"
    );
    assert!(out.contains("\tcache:bsp/box.cfg\thardware\t1\t"), "{out}");
    assert!(!out.contains("warning:"), "{out}");
}

#[tokio::test]
async fn an_option_with_every_place_that_sets_it() {
    let f = fixture(|_| {});
    let out = run(&f, None, Some("USB")).await;
    assert!(
        out.contains("overridden\tn\tmeta-k:recipes-kernel/linux/linux-mini/defconfig:2\t"),
        "{out}"
    );
    assert!(out.contains("applied\ty\tmeta-k:recipes-kernel/linux/linux-mini/meta/feat/usb.cfg:1\tKERNEL_FEATURES feat/usb.scc\tmeta-k:recipes-kernel/linux/linux-mini_1.0.bb:"), "{out}");
    assert!(
        out.contains("built: CONFIG_USB=y (build:tmp/work/linux-mini/build/.config:2)\n"),
        "{out}"
    );
    assert!(!out.contains("why:"), "{out}");

    let out = run(&f, None, Some("CONFIG_WIFI")).await;
    assert!(out.contains("why: depends on PCI (PCI=n)\n"), "{out}");
    assert!(
        out.contains("defined: net/Kconfig:1 tristate, depends on NET && PCI\n"),
        "{out}"
    );
    assert!(!out.contains("change it:"), "{out}");

    let out = run(&f, None, Some("PCI")).await;
    assert!(out.contains("to set it: a fragment is enough"), "{out}");
    assert!(
        out.contains("change it: scaffold kind=bbappend name=linux-mini"),
        "{out}"
    );
}

#[tokio::test]
async fn what_did_not_end_up_in_the_config() {
    let f = fixture(|_| {});
    let out = run(&f, Some(Show::Unmet), None).await;
    let rows: Vec<&str> = out.lines().filter(|l| l.starts_with("CONFIG_")).collect();
    assert_eq!(rows.len(), 3, "{out}");
    assert!(
        rows[0].starts_with("CONFIG_CRC\tn\ty\tselected by BOX\t"),
        "{out}"
    );
    assert!(
        rows[1].starts_with("CONFIG_GONE\ty\tn\tno Kconfig file of this source defines it"),
        "{out}"
    );
    assert!(
        rows[2].starts_with("CONFIG_WIFI\ty\tn\tdepends on PCI (PCI=n)\t"),
        "{out}"
    );
}

#[tokio::test]
async fn without_the_unpacked_repository_the_rest_is_said_to_be_missing() {
    let f = fixture(|r| fs::remove_dir_all(r.join("build/tmp")).unwrap());
    let out = run(&f, None, None).await;
    assert_eq!(
        files(&out),
        [
            "1 defconfig SRC_URI",
            "2 mine.cfg SRC_URI",
            "3 usb.cfg KERNEL_FEATURES feat/usb.scc",
        ],
        "{out}"
    );
    assert!(
        out.contains(
            "warning: the kernel metadata repository git://example.org/cache is not unpacked"
        ),
        "{out}"
    );
    assert!(
        out.contains("what they set is not listed: cfg/net.scc\n"),
        "{out}"
    );
    let out = run(&f, None, Some("NET")).await;
    assert!(
        out.contains("built: no .config of a build is found"),
        "{out}"
    );
}

#[tokio::test]
async fn after_rm_work_the_last_builds_queue_is_used_and_called_so() {
    let f = fixture(|r| {
        fs::remove_dir_all(r.join("build/tmp/work")).unwrap();
        put(
            r,
            "build/tmp/src/.kernel-meta/config.queue",
            "configs/std/a.cfg # hardware\n",
        );
        put(
            r,
            "build/tmp/src/.kernel-meta/configs/std/a.cfg",
            "CONFIG_A=y\n",
        );
    });
    let out = run(&f, None, None).await;
    assert_eq!(files(&out), ["1 a.cfg the last build"], "{out}");
    assert!(out.contains("changes made since are not in it"), "{out}");
}

#[tokio::test]
async fn a_changed_list_is_told_from_the_last_build() {
    let f = fixture(|r| {
        put(
            r,
            "build/tmp/src/.kernel-meta/config.queue",
            "configs/./old.cfg # hardware\n",
        );
    });
    let out = run(&f, None, None).await;
    assert!(out.contains("the last build merged another list"), "{out}");
    assert!(out.contains("gone since: old.cfg"), "{out}");
}

#[tokio::test]
async fn a_plain_kernel_ignores_fragments_and_that_is_said() {
    let f = fixture(|r| {
        let bb = RECIPE.replace("inherit kernel kernel-yocto", "inherit kernel");
        put(r, "meta-k/recipes-kernel/linux/linux-mini_1.0.bb", &bb);
    });
    let out = run(&f, None, None).await;
    assert!(
        out.contains("-\tmeta-k:recipes-kernel/linux/linux-mini/mine.cfg\tignored\t"),
        "{out}"
    );
    assert!(out.contains("warning: nothing merges mine.cfg"), "{out}");
    let out = run(&f, None, Some("WIFI")).await;
    assert!(out.contains("ignored\ty\t"), "{out}");
    assert!(
        out.contains("asked for: no file listed here sets CONFIG_WIFI"),
        "{out}"
    );

    // With a function that merges them they count.
    let f = fixture(|r| {
        let bb = RECIPE.replace("inherit kernel kernel-yocto", "inherit kernel")
            + "do_configure:append() {\n\tmerge_config.sh -m .config ${@' '.join(find_cfgs(d))}\n}\n";
        put(r, "meta-k/recipes-kernel/linux/linux-mini_1.0.bb", &bb);
    });
    let out = run(&f, None, None).await;
    assert!(
        out.contains("2\tmeta-k:recipes-kernel/linux/linux-mini/mine.cfg\tfragment\t"),
        "{out}"
    );
}

#[tokio::test]
async fn bad_requests_say_what_is_wrong() {
    let f = fixture(|r| {
        put(
            r,
            "meta-k/recipes-core/plain/plain_1.0.bb",
            "LICENSE = \"MIT\"\n",
        );
    });
    for (a, want) in [
        (
            Args {
                recipe: Some("plain".into()),
                ..Args::default()
            },
            "inherits neither kernel nor cml1",
        ),
        (
            Args {
                option: Some("a b".into()),
                ..Args::default()
            },
            "not a Kconfig option name",
        ),
        (
            Args {
                show: Some(Show::Option),
                ..Args::default()
            },
            "needs option",
        ),
    ] {
        let e = kconfig::run(&f.ctx, a).await.unwrap_err().to_string();
        assert!(e.contains(want), "{e}");
    }
    assert!(f.root.is_dir());
}
