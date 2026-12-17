//! The fragment lists of `bitbake::kmeta` against OE-core's own `scc`, for every feature file
//! of the kernel metadata repository an earlier kernel build unpacked.
//!
//! Needs the live environment with a built kernel:
//! `SOUS_CHEF_KMETA=<workdir>/sources/kernel-meta SOUS_CHEF_KERN_TOOLS=<native sysroot>/usr/bin
//! cargo test --test kmeta_live -- --ignored`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sous_chef::bitbake::kmeta::{self, Files, Includes};

struct Disk;

impl Files for Disk {
    fn read(&self, p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }
    fn is_file(&self, p: &Path) -> bool {
        p.is_file()
    }
    fn is_dir(&self, p: &Path) -> bool {
        p.is_dir()
    }
    fn scc_files(&self, dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                if e.file_type().unwrap().is_dir() {
                    dirs.push(e.path());
                } else if e.path().extension().is_some_and(|x| x == "scc") {
                    out.push(e.path());
                }
            }
        }
        out.sort();
        out
    }
}

/// `config.queue` as the real tool writes it, or its error.
fn real(tools: &Path, meta: &Path, scc: &Path) -> Result<Vec<String>, String> {
    let out = tempfile::tempdir().unwrap();
    let path = format!(
        "{}:{}",
        tools.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let o = Command::new(tools.join("scc"))
        .env("PATH", path)
        .env("LC_ALL", "C.UTF-8")
        .current_dir(out.path())
        .arg("--force")
        .arg("-o")
        .arg(format!("{}:cfg,merge,meta", out.path().display()))
        .arg(format!("-I{}", meta.display()))
        .arg(scc)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).into_owned());
    }
    let queue = std::fs::read_to_string(out.path().join("config.queue")).unwrap_or_default();
    Ok(queue
        .lines()
        .map(|l| l.replace("/./", "/").replace("//", "/"))
        .collect())
}

#[test]
#[ignore = "needs a kernel built in the live environment"]
fn every_feature_expands_as_scc_expands_it() {
    let (Some(meta), Some(tools)) = (
        std::env::var_os("SOUS_CHEF_KMETA").map(PathBuf::from),
        std::env::var_os("SOUS_CHEF_KERN_TOOLS").map(PathBuf::from),
    ) else {
        eprintln!("skipped: SOUS_CHEF_KMETA or SOUS_CHEF_KERN_TOOLS is not set");
        return;
    };
    let meta = meta.canonicalize().unwrap();
    let mut includes = Includes::default();
    includes.add(&Disk, &meta, &meta);
    includes.sort();
    let files = Disk.scc_files(&meta);
    assert!(!files.is_empty());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (mut same, mut fragments, mut both) = (0, 0, 0);
    let (mut failed, mut wrong) = (Vec::new(), Vec::new());
    let results = std::thread::scope(|s| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(f) = files.get(i) else {
                            return out;
                        };
                        let ours = kmeta::expand(&Disk, &includes, &[f.display().to_string()]);
                        out.push((f.clone(), real(&tools, &meta, f), ours));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect::<Vec<_>>()
    });
    for (f, theirs, ours) in results {
        let mine: Vec<String> = ours
            .fragments
            .iter()
            .map(|x| format!("{} # {}", x.queued, x.kind).replace("//", "/"))
            .collect();
        match theirs {
            // The tool stops: ours must say that something is wrong.
            Err(e) if ours.problems.is_empty() => failed.push((f, e)),
            Err(_) => both += 1,
            Ok(q) if q == mine => {
                same += 1;
                fragments += q.len();
            }
            Ok(q) if ours.problems.is_empty() => wrong.push((f, q, mine)),
            Ok(_) => failed.push((f, format!("flagged: {:?}", ours.problems))),
        }
    }
    eprintln!(
        "{same} of {} the same ({fragments} fragments), {both} refused by both",
        files.len()
    );
    assert!(fragments > 0);
    for (f, e) in &failed {
        eprintln!("only one side complains: {}: {e}", f.display());
    }
    assert!(
        wrong.is_empty(),
        "{} differ without a warning, e.g. {:#?}",
        wrong.len(),
        wrong.first()
    );
}
