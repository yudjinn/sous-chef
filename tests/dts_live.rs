//! `timber-core`, with the files `bitbake::devicetree` gives it, against the real `cpp` and
//! `dtc`: the same tree for every device tree of an unpacked kernel.
//!
//! `SOUS_CHEF_KERNEL=<kernel source> SOUS_CHEF_DTC=<dtc> cargo test --release --test dts_live
//! -- --ignored --nocapture`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use sous_chef::bitbake::devicetree::Sources;
use timber_core::{NodeId, Tree, dtb, dts};

/// The same nodes, properties, values and order.
fn same(a: &Tree, an: NodeId, b: &Tree, bn: NodeId) -> bool {
    let (x, y) = (a.node(an), b.node(bn));
    x.name == y.name
        && x.props == y.props
        && x.children.len() == y.children.len()
        && x.children
            .iter()
            .zip(&y.children)
            .all(|(c, d)| same(a, *c, b, *d))
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if e.file_type().unwrap().is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "dts" || x == "dtso") {
            out.push(p);
        }
    }
}

fn dtc(dtc: &str, input: &Path, out: &Path, dirs: &[&Path]) -> Result<Vec<u8>, String> {
    let mut c = Command::new(dtc);
    c.args(["-q", "-q", "-I", "dts", "-O", "dtb", "-b", "0", "-o"])
        .arg(out);
    for d in dirs {
        c.arg("-i").arg(d);
    }
    let o = c.arg(input).stdin(Stdio::null()).output().unwrap();
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).into_owned());
    }
    Ok(std::fs::read(out).unwrap())
}

#[test]
#[ignore = "needs an unpacked kernel and dtc"]
fn same_blobs_as_dtc() {
    let kernel = PathBuf::from(std::env::var("SOUS_CHEF_KERNEL").unwrap());
    let tool = std::env::var("SOUS_CHEF_DTC").unwrap();
    let prefixes = kernel.join("scripts/dtc/include-prefixes");
    let mut all = Vec::new();
    for arch in std::fs::read_dir(kernel.join("arch")).unwrap().flatten() {
        sources(&arch.path().join("boot/dts"), &mut all);
    }
    all.sort();
    let next = AtomicUsize::new(0);
    let counts = [const { AtomicUsize::new(0) }; 3];
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().unwrap().get() {
            s.spawn(|| {
                let tmp = tempfile::tempdir().unwrap();
                while let Some(p) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let pre = tmp.path().join("a.pre");
                    let o = Command::new("cpp")
                        .args([
                            "-nostdinc",
                            "-undef",
                            "-D__DTS__",
                            "-x",
                            "assembler-with-cpp",
                            "-I",
                        ])
                        .arg(&prefixes)
                        .arg(p)
                        .arg("-o")
                        .arg(&pre)
                        .output()
                        .unwrap();
                    let dir = p.parent().unwrap();
                    let real = if o.status.success() {
                        dtc(&tool, &pre, &tmp.path().join("a"), &[dir, &prefixes])
                    } else {
                        Err(String::from_utf8_lossy(&o.stderr).into_owned())
                    };
                    let open = |p: &Path| Some((p.to_path_buf(), std::fs::read(p).ok()?));
                    let files = Sources::new(&open);
                    let c = dts::compile_with(
                        &files,
                        &Sources::name(p),
                        &dts::Options {
                            include_dirs: Some(&[&Sources::name(&prefixes)]),
                            ..dts::Options::default()
                        },
                    );
                    let ours = c.tree;
                    let name = p.strip_prefix(&kernel).unwrap().display();
                    let first = |e: &str| e.lines().take(2).collect::<Vec<_>>().join(" | ");
                    let problem = c
                        .diagnostics
                        .iter()
                        .find(|d| d.severity == timber_core::Severity::Error)
                        .map(ToString::to_string);
                    match (&real, &ours) {
                        (Err(e), _) => {
                            counts[1].fetch_add(1, Ordering::Relaxed);
                            println!("dtc refuses {name}: {} / ours: {problem:?}", first(e));
                        }
                        (Ok(a), b) => {
                            let a = dtb::parse(a).unwrap();
                            if same(&a, 0, b, 0) && problem.is_none() {
                                counts[0].fetch_add(1, Ordering::Relaxed);
                            } else {
                                counts[2].fetch_add(1, Ordering::Relaxed);
                                println!("DIFFERS {name}: {problem:?}");
                            }
                        }
                    }
                }
            });
        }
    });
    let [same, refused, differ] = counts.map(AtomicUsize::into_inner);
    println!("{same} the same, {differ} differ, {refused} refused by dtc");
    assert!(same > 0);
    assert_eq!(differ, 0);
}
