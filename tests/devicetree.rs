//! The `devicetree` tool on a small kernel: a layer with the parts of `kernel.bbclass` and
//! `devicetree.bbclass` it looks at, a board in the layer, a patch, and an unpacked source.
//! The compiler itself is checked against `dtc` in tests/dts_live.rs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::path::{Path, PathBuf};

use sous_chef::bitbake::JobTable;
use sous_chef::config::Config;
use sous_chef::handles::HandleStore;
use sous_chef::index::Index;
use sous_chef::mcp::Ctx;
use sous_chef::mcp::tools::devicetree::{self, Args};
use sous_chef::workspace::Workspace;

const KERNEL: &str = "SUMMARY = \"k\"\nLICENSE = \"MIT\"\ninherit kernel\n\
    SRC_URI = \"git://example.org/linux;branch=x file://0001-led.patch file://mine.dts\"\n";

const SOC: &str = "#include <dt-bindings/irq.h>\n/ {\n\t#address-cells = <1>;\n\t#size-cells = <1>;\n\n\taliases {\n\t\tserial0 = &uart1;\n\t};\n\n\
    \tsoc {\n\t\tuart1: serial@1000 {\n\t\t\tcompatible = \"acme,uart\";\n\t\t\treg = <0x1000 0x100>;\n\t\t\tinterrupts = <1 IRQ_HIGH>;\n\
    \t\t\tstatus = \"disabled\";\n\t\t};\n\t\twdt: watchdog@2000 {\n\t\t\tcompatible = \"acme,wdt\";\n\t\t};\n\t};\n};\n";

/// With the patch applied.
const BOARD: &str = "/dts-v1/;\n#include \"soc.dtsi\"\n\n/ {\n\tmodel = \"Board\";\n\n\tled {\n\t\tcompatible = \"gpio-leds\";\n\t};\n};\n\n\
    &uart1 {\n\tstatus = \"okay\";\n};\n";

const PATCH: &str = "--- a/arch/arm/boot/dts/acme/board.dts\n+++ b/arch/arm/boot/dts/acme/board.dts\n@@ -4,5 +4,9 @@\n / {\n \tmodel = \"Board\";\n+\n\
    +\tled {\n+\t\tcompatible = \"gpio-leds\";\n+\t};\n };\n \n &uart1 {\n";

const MINE: &str = "#include \"board.dts\"\n\n/ {\n\tmodel = \"Mine\"; /* ours */\n};\n\n/delete-node/ &wdt;\n\n&uart1 {\n\t/delete-property/ interrupts;\n\tstatus = \"disabled\";\n\n\
    \tgps {\n\t\tcompatible = \"acme,gps\";\n\t};\n};\n";

const OVERLAY: &str = "/dts-v1/;\n/plugin/;\n\n&uart1 {\n\tcurrent-speed = <9600>;\n\tbluetooth {\n\t\tcompatible = \"acme,bt\";\n\t};\n};\n";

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

const SRC: &str = "build/tmp/src";
const DTS: &str = "build/tmp/src/arch/arm/boot/dts/acme";
const LINUX: &str = "meta-k/recipes-kernel/linux";

/// `edit` changes the workspace before it is read.
fn fixture(edit: impl Fn(&Path)) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root: PathBuf = tmp.path().canonicalize().unwrap().join("ws");
    let files = [
        (
            "build/conf/bblayers.conf",
            "BBPATH = \"${TOPDIR}\"\nBBFILES ?= \"\"\nBBLAYERS ?= \"${TOPDIR}/../meta-k\"\n",
        ),
        ("build/conf/local.conf", "MACHINE ??= \"box\"\n"),
        (
            "meta-k/conf/layer.conf",
            "BBPATH .= \":${LAYERDIR}\"\nBBFILES += \"${LAYERDIR}/recipes-*/*/*.bb\"\nBBFILE_COLLECTIONS += \"k\"\nBBFILE_PATTERN_k = \"^${LAYERDIR}/\"\nLAYERSERIES_COMPAT_k = \"wrynose\"\n",
        ),
        (
            "meta-k/conf/bitbake.conf",
            "TOPDIR ?= \"\"\nFILE_DIRNAME = \"${@os.path.dirname(d.getVar('FILE', False))}\"\nPN = \"${@bb.parse.vars_from_file(d.getVar('FILE', False),d)[0] or 'defaultpkgname'}\"\nPV = \"1.0\"\nBPN = \"${PN}\"\nBP = \"${BPN}-${PV}\"\nFILESPATH = \"${FILE_DIRNAME}/${BPN}\"\nOVERRIDES = \"${MACHINE}:pn-${PN}\"\nARCH = \"arm\"\nSTAGING_KERNEL_DIR = \"${TOPDIR}/tmp/src\"\nrequire conf/local.conf\ninclude conf/machine/${MACHINE}.conf\n",
        ),
        (
            "meta-k/conf/machine/box.conf",
            "PREFERRED_PROVIDER_virtual/kernel ?= \"linux-mini\"\nBOARDS = \"board mine\"\nKERNEL_DEVICETREE = \"${@' '.join('acme/%s.dtb' % d for d in '${BOARDS}'.split())} acme/kit.dtb\"\n",
        ),
        (
            "meta-k/conf/machine/bare.conf",
            "PREFERRED_PROVIDER_virtual/kernel ?= \"linux-mini\"\n",
        ),
        ("meta-k/classes/base.bbclass", "addtask configure\n"),
        (
            "meta-k/classes/kernel.bbclass",
            "S = \"${STAGING_KERNEL_DIR}\"\nKERNEL_DEVICETREE ?= \"\"\n",
        ),
        (
            "meta-k/classes/devicetree.bbclass",
            "UNPACKDIR = \"${TOPDIR}/tmp/work/${PN}/sources\"\nS = \"${UNPACKDIR}\"\nDT_FILES_PATH ?= \"${S}\"\nDT_FILES ?= \"\"\nKERNEL_INCLUDE ??= \"${STAGING_KERNEL_DIR}/arch/${ARCH}/boot/dts/* ${STAGING_KERNEL_DIR}/scripts/dtc/include-prefixes\"\nDT_INCLUDE ?= \"${DT_FILES_PATH} ${KERNEL_INCLUDE}\"\nDTC_PPFLAGS ?= \"-nostdinc -undef -D__DTS__\"\n",
        ),
        (
            "meta-k/recipes-bsp/own/own-dts_1.0.bb",
            "SUMMARY = \"o\"\nLICENSE = \"MIT\"\ninherit devicetree\nSRC_URI = \"file://ext.dts file://add-on.dts file://part.dtsi\"\nDTC_PPFLAGS += \"-DSPEED=115200\"\n",
        ),
        (
            "meta-k/recipes-bsp/own/own-dts/ext.dts",
            "/dts-v1/;\n#include <board.dts>\n#include \"part.dtsi\"\n",
        ),
        (
            "meta-k/recipes-bsp/own/own-dts/part.dtsi",
            "&uart1 { current-speed = <SPEED>; };\n",
        ),
        ("meta-k/recipes-bsp/own/own-dts/add-on.dts", OVERLAY),
    ];
    for (p, t) in files {
        put(&root, p, t);
    }
    put(&root, &format!("{LINUX}/linux-mini_1.0.bb"), KERNEL);
    put(&root, &format!("{LINUX}/linux-mini/0001-led.patch"), PATCH);
    put(&root, &format!("{LINUX}/linux-mini/mine.dts"), MINE);
    put(
        &root,
        &format!("{SRC}/scripts/dtc/include-prefixes/dt-bindings/irq.h"),
        "#define IRQ_HIGH 4\n",
    );
    put(&root, &format!("{DTS}/soc.dtsi"), SOC);
    put(&root, &format!("{DTS}/board.dts"), BOARD);
    put(&root, &format!("{DTS}/bt.dtso"), OVERLAY);
    put(
        &root,
        &format!("{DTS}/other.dts"),
        "/dts-v1/;\n/ { model = \"Other\"; };\n",
    );
    put(
        &root,
        &format!("{DTS}/Makefile"),
        "dtb-$(CONFIG_ARCH_ACME) += board.dtb other.dtb\nkit-dtbs := board.dtb bt.dtbo\ndtb-$(CONFIG_ARCH_ACME) += kit.dtb\n",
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
        ctx: Ctx {
            config: Default::default(),
            workspace: ws,
            index: tokio::sync::Mutex::new(index),
            handles,
            jobs: JobTable::new(),
        },
    }
}

async fn with(f: &Fx, args: Args) -> Result<String, String> {
    devicetree::run(
        &f.ctx,
        Args {
            budget_tokens: Some(5000),
            ..args
        },
    )
    .await
    .map_err(|e| e.to_string())
}

async fn run(f: &Fx, node: &str, tree: &str) -> String {
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    with(
        f,
        Args {
            node: some(node),
            tree: some(tree),
            ..Args::default()
        },
    )
    .await
    .unwrap()
}

/// The table, with pointers cut to the file name and line.
fn rows(out: &str) -> Vec<String> {
    out.lines()
        .skip(1)
        .filter(|l| l.contains('\t'))
        .map(|l| {
            l.split('\t')
                .map(|c| {
                    let words: Vec<&str> = c
                        .split(' ')
                        .map(|w| {
                            if w.contains(":") && w.contains('/') {
                                w.rsplit('/').next().unwrap()
                            } else {
                                w
                            }
                        })
                        .collect();
                    words.join(" ")
                })
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect()
}

#[tokio::test]
async fn the_trees_a_machine_builds() {
    let f = fixture(|_| {});
    let out = run(&f, "", "").await;
    assert_eq!(
        rows(&out),
        [
            "acme/board.dtb | linux-mini | board.dts | kernel, changed by 0001-led.patch | box.conf:3",
            "acme/mine.dtb | linux-mini | mine.dts | SRC_URI linux-mini_1.0.bb:4 | box.conf:3",
            "acme/kit.dtb | linux-mini | board.dts + bt.dtso | kernel, changed by 0001-led.patch | box.conf:3",
        ],
        "{out}"
    );
    assert!(out.contains("note: kernel: is build:tmp/src\n"), "{out}");
    assert!(out.contains("not listed here: own-dts;"), "{out}");

    let out = with(
        &f,
        Args {
            machine: Some("bare".into()),
            ..Args::default()
        },
    )
    .await
    .unwrap();
    assert!(rows(&out).is_empty());
    assert!(out.contains("KERNEL_DEVICETREE is not set"), "{out}");
}

#[tokio::test]
async fn the_files_of_a_tree() {
    let f = fixture(|_| {});
    let out = run(&f, "", "mine").await;
    assert_eq!(
        rows(&out),
        [
            "mine.dts | 8 | SRC_URI linux-mini_1.0.bb:4",
            "board.dts | 6 | kernel, changed by 0001-led.patch",
            "soc.dtsi | 10 | kernel",
        ],
        "{out}"
    );
    assert!(
        out.contains("1 more files of the kernel only define names"),
        "{out}"
    );
    // Any board of the kernel can be looked at.
    let out = run(&f, "/", "acme/other.dts").await;
    assert_eq!(
        rows(&out),
        ["applied | model | \"Other\" | other.dts:2 | kernel"]
    );
    assert!(out.contains("in acme/other.dtb (not built)"), "{out}");
}

#[tokio::test]
async fn what_sets_a_node() {
    let f = fixture(|_| {});
    let want = [
        "applied | compatible | \"acme,uart\" | soc.dtsi:12 | kernel",
        "applied | reg | <0x1000 0x100> | soc.dtsi:13 | kernel",
        "overridden | status | \"disabled\" | soc.dtsi:15 | kernel",
        "overridden | status | \"okay\" | board.dts:13 | kernel",
        "applied | status | \"disabled\" | mine.dts:11 | SRC_URI linux-mini_1.0.bb:4",
        "deleted | interrupts | - | mine.dts:10 | SRC_URI linux-mini_1.0.bb:4",
    ];
    for node in ["uart1", "&uart1", "/soc/serial@1000", "serial0"] {
        let out = run(&f, node, "mine.dtb").await;
        assert_eq!(rows(&out), want, "{node}: {out}");
        assert!(
            out.contains("node: /soc/serial@1000, labels uart1\n"),
            "{out}"
        );
        assert!(out.contains("children: gps\n"), "{out}");
        assert!(out.contains("used by: /aliases serial0\n"), "{out}");
        assert!(out.contains("its status is \"disabled\""), "{out}");
    }
    // Below a node that is disabled; by a part of its compatible.
    let out = run(&f, "acme,gps", "mine").await;
    assert!(
        out.contains("note: /soc/serial@1000 above it has the status \"disabled\""),
        "{out}"
    );
    // Macros as they are written.
    let out = run(&f, "uart1", "").await;
    assert!(out.contains("\tinterrupts\t<1 IRQ_HIGH>\t"), "{out}");
    assert!(
        out.contains("note: in acme/board.dtb; also in acme/mine.dtb, acme/kit.dtb, where"),
        "{out}"
    );
    // Lines of a patch.
    let out = run(&f, "/led", "board").await;
    assert_eq!(
        rows(&out),
        ["applied | compatible | \"gpio-leds\" | board.dts:8 | patch 0001-led.patch"]
    );
    // Several.
    let out = run(&f, "acme,", "board").await;
    assert_eq!(
        rows(&out),
        [
            "/soc/serial@1000 | uart1 | acme,uart | okay | soc.dtsi:11",
            "/soc/watchdog@2000 | wdt | acme,wdt | - | soc.dtsi:17",
        ]
    );
}

#[tokio::test]
async fn a_deleted_node_and_one_that_is_nowhere() {
    let f = fixture(|_| {});
    let out = run(&f, "/soc/watchdog@2000", "mine").await;
    assert_eq!(
        rows(&out),
        ["deleted | /delete-node/ &wdt; | mine.dts:7 | SRC_URI linux-mini_1.0.bb:4"]
    );
    let e = with(
        &f,
        Args {
            node: Some("/nope".into()),
            ..Args::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        e.contains("a node /nope in acme/board.dtb, acme/mine.dtb, acme/kit.dtb"),
        "{e}"
    );
    let e = with(
        &f,
        Args {
            tree: Some("nope".into()),
            ..Args::default()
        },
    )
    .await
    .unwrap_err();
    assert!(e.contains("the tree nope: built are acme/board.dtb"), "{e}");
}

#[tokio::test]
async fn overlays_the_build_applies() {
    let f = fixture(|_| {});
    let out = run(&f, "uart1", "kit").await;
    assert!(
        rows(&out).contains(&"applied | current-speed | <9600> | bt.dtso:5 | kernel".to_string()),
        "{out}"
    );
    let out = run(&f, "/soc/serial@1000/bluetooth", "kit").await;
    assert_eq!(
        rows(&out),
        ["applied | compatible | \"acme,bt\" | bt.dtso:7 | kernel"]
    );
}

#[tokio::test]
async fn a_recipe_with_device_trees_of_its_own() {
    let f = fixture(|_| {});
    let own = |node: Option<&str>, tree: Option<&str>| Args {
        recipe: Some("own-dts".into()),
        node: node.map(String::from),
        tree: tree.map(String::from),
        ..Args::default()
    };
    let out = with(&f, own(None, None)).await.unwrap();
    assert_eq!(
        rows(&out),
        [
            "add-on.dtbo | own-dts | add-on.dts | SRC_URI own-dts_1.0.bb:4 | own-dts_1.0.bb:4",
            "ext.dtb | own-dts | ext.dts | SRC_URI own-dts_1.0.bb:4 | own-dts_1.0.bb:4",
        ],
        "{out}"
    );
    let out = with(&f, own(Some("uart1"), Some("ext"))).await.unwrap();
    assert!(
        rows(&out).contains(
            &"applied | current-speed | <SPEED> | part.dtsi:1 | SRC_URI own-dts_1.0.bb:4"
                .to_string()
        ),
        "{out}"
    );
    assert!(!out.contains("warning"), "{out}");
    // An overlay alone: the node it changes is named by its label.
    let out = with(&f, own(Some("&uart1/bluetooth"), Some("add-on")))
        .await
        .unwrap();
    assert!(out.contains("node: &uart1/bluetooth\n"), "{out}");
    assert_eq!(
        rows(&with(&f, own(Some("uart1"), Some("add-on"))).await.unwrap()).len(),
        1
    );
    // Both recipes when it is the preferred provider.
    let f = fixture(|root| {
        put(
            root,
            "build/conf/local.conf",
            "MACHINE ??= \"box\"\nPREFERRED_PROVIDER_virtual/dtb = \"own-dts\"\n",
        );
    });
    assert_eq!(rows(&run(&f, "", "").await).len(), 5);
}

#[tokio::test]
async fn without_the_kernel_source() {
    let f = fixture(|root| fs::remove_dir_all(root.join(SRC)).unwrap());
    let out = run(&f, "", "").await;
    assert!(
        rows(&out)[0].starts_with("acme/board.dtb | linux-mini | - | not found"),
        "{out}"
    );
    assert!(
        rows(&out)[1].starts_with("acme/mine.dtb | linux-mini | mine.dts | SRC_URI"),
        "{out}"
    );
    assert!(
        out.contains("warning: the kernel source is not unpacked"),
        "{out}"
    );
    let out = run(&f, "uart1", "").await;
    assert!(
        rows(&out).contains(
            &"applied | status | \"disabled\" | mine.dts:11 | SRC_URI linux-mini_1.0.bb:4"
                .to_string()
        ),
        "{out}"
    );
    assert!(
        out.contains("mine.dts:1 cannot find include file `board.dts`"),
        "{out}"
    );
    assert!(
        out.contains("the nodes of the missing files are not known"),
        "{out}"
    );
}

#[tokio::test]
async fn the_layer_is_ahead_of_the_source() {
    // The layer's board was copied before it was changed, and the patch is new.
    let f = fixture(|root| {
        put(root, &format!("{DTS}/mine.dts"), "#include \"board.dts\"\n");
        put(
            root,
            &format!("{DTS}/board.dts"),
            "/dts-v1/;\n#include \"soc.dtsi\"\n\n/ {\n\tmodel = \"Board\";\n};\n\n&uart1 {\n\tstatus = \"okay\";\n};\n",
        );
    });
    let out = run(&f, "/", "mine").await;
    assert!(
        rows(&out).contains(
            &"applied | model | \"Mine\" | mine.dts:4 | SRC_URI linux-mini_1.0.bb:4".to_string()
        ),
        "{out}"
    );
    assert!(
        out.contains("mine.dts differs from the copy in the unpacked source"),
        "{out}"
    );
    assert!(
        out.contains("0001-led.patch writes to kernel:arch/arm/boot/dts/acme/board.dts is there"),
        "{out}"
    );
}

#[tokio::test]
async fn a_recipe_without_device_trees() {
    let f = fixture(|root| {
        put(
            root,
            "meta-k/recipes-x/x/x_1.0.bb",
            "SUMMARY = \"x\"\nLICENSE = \"MIT\"\n",
        );
    });
    let e = with(
        &f,
        Args {
            recipe: Some("x".into()),
            ..Args::default()
        },
    )
    .await
    .unwrap_err();
    // `S` comes from base.bbclass in OE-core; here the class check is first.
    assert!(e.contains("x builds no device trees"), "{e}");
}
