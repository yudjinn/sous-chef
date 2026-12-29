//! `AnonPython::unseen` against BitBake: a value that differs from `bitbake -e` and is not
//! flagged must come with a warning.
//!
//! `SOUS_CHEF_LIVE=<live environment> cargo test --release --test unseen_live -- --ignored
//! --nocapture`, after `SOUS_CHEF_DIFF_WS=survey scripts/differential.sh`. Reads the dumps of
//! the survey; starts no BitBake. Every variable of every dump is compared, not only the
//! ones the differential test tracks. `SOUS_CHEF_SAMPLE=<n>` takes every n-th recipe.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use sous_chef::bitbake::envdump;
use sous_chef::config::{BuildHost, Config};
use sous_chef::eval::{self, Target};
use sous_chef::index::Index;
use sous_chef::workspace::Workspace;

#[test]
#[ignore = "needs the live environment: set SOUS_CHEF_LIVE and run with --ignored"]
fn a_value_that_is_wrong_is_flagged_or_warned_about() {
    let Some(live) = std::env::var_os("SOUS_CHEF_LIVE").map(PathBuf::from) else {
        eprintln!("skipped: SOUS_CHEF_LIVE is not set");
        return;
    };
    let step: usize = std::env::var("SOUS_CHEF_SAMPLE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let mut recipes: Vec<String> = std::fs::read_dir(live.join("runs/survey/env"))
        .unwrap()
        .filter_map(|e| {
            let n = e.unwrap().file_name().into_string().unwrap();
            n.strip_suffix(".env").map(str::to_string)
        })
        .collect();
    recipes.sort();
    let recipes: Vec<String> = recipes.into_iter().step_by(step).collect();
    let build = live.join("oe/build-survey");
    let ws = Workspace::discover(&Config {
        work_dir: build.clone(),
        build_dir: Some(build),
        build_host: BuildHost {
            arch: Some("x86_64".into()),
            os: Some("linux".into()),
            logs: None,
        },
        ..Config::default()
    })
    .unwrap();
    let cache = tempfile::tempdir().unwrap();
    Index::open_in(cache.path(), &ws)
        .unwrap()
        .refresh(&ws)
        .unwrap();

    let next = AtomicUsize::new(0);
    // (recipe, name, theirs, ours) of values that differ without a flag.
    let silent = Mutex::new(Vec::new());
    let warned = Mutex::new(Vec::new());
    let reasons: Mutex<BTreeMap<String, usize>> = Mutex::default();
    let (values, targets, clear) = (
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    );
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get() / 2) {
            s.spawn(|| {
                let index = Index::open_in(cache.path(), &ws).unwrap();
                while let Some(r) = recipes.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let text =
                        std::fs::read(live.join(format!("runs/survey/env/{r}.env"))).unwrap();
                    let dump = envdump::parse_str(&String::from_utf8_lossy(&text));
                    if dump.value("PN").is_none() {
                        continue;
                    }
                    let target = Target {
                        recipe: Some(r.clone()),
                        ..Target::default()
                    };
                    let Ok(ds) = eval::evaluate(&index, &ws, &target) else {
                        continue;
                    };
                    targets.fetch_add(1, Ordering::Relaxed);
                    let unseen: Vec<_> = ds
                        .replay()
                        .anonymous
                        .iter()
                        .filter(|a| a.returns_early.is_none())
                        .flat_map(|a| a.unseen.iter().map(move |u| (a, u)))
                        .collect();
                    if unseen.iter().all(|(_, u)| u.prefix.is_some()) {
                        clear.fetch_add(1, Ordering::Relaxed);
                    }
                    for (a, u) in &unseen {
                        let k = format!(
                            "{} [{}] {}",
                            a.loc,
                            u.prefix.as_deref().unwrap_or("*"),
                            u.why
                        );
                        *reasons.lock().unwrap().entry(k).or_default() += 1;
                    }
                    for n in dump.variables.keys() {
                        let (Some(theirs), Some(ours)) = (dump.value(n), ds.value(n)) else {
                            continue;
                        };
                        if ds.is_function(n) {
                            continue;
                        }
                        values.fetch_add(1, Ordering::Relaxed);
                        let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
                        if norm(theirs) == norm(&ours.text)
                            || ours.unevaluated_python
                            || !ours.unresolved.is_empty()
                        {
                            continue;
                        }
                        let row = (r.clone(), n.to_string(), norm(theirs), norm(&ours.text));
                        if unseen.iter().any(|(_, u)| u.prefix.is_none()) {
                            warned.lock().unwrap().push(row);
                        } else {
                            silent.lock().unwrap().push(row);
                        }
                    }
                }
            });
        }
    });
    // Values of the machine BitBake ran on and of its server, not of the metadata; and
    // `BBFILES`, to which BitBake adds what `BBFILES_DYNAMIC` selects.
    const KNOWN: &[&str] = &["BBFILES", "BB_HASHSERVE", "DEVSHELL", "HOSTTOOLS"];
    let wrong: Vec<_> = silent
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, n, _, _)| !KNOWN.contains(&n.as_str()))
        .cloned()
        .collect();
    let count = |rows: &Mutex<Vec<(String, String, String, String)>>| {
        let mut m: BTreeMap<String, (usize, String)> = BTreeMap::new();
        for (r, n, t, o) in rows.lock().unwrap().iter() {
            let cut = |s: &str| s.chars().take(90).collect::<String>();
            m.entry(n.clone())
                .or_insert_with(|| (0, format!("{r}: bitbake {:?} static {:?}", cut(t), cut(o))))
                .0 += 1;
        }
        let mut v: Vec<_> = m.into_iter().collect();
        v.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
        v
    };
    eprintln!(
        "{} recipes, {} values; no unnamed write in {} recipes",
        targets.into_inner(),
        values.into_inner(),
        clear.into_inner()
    );
    eprintln!("== functions with a write their text does not name");
    for (k, n) in reasons.into_inner().unwrap() {
        eprintln!("{n}\t{k}");
    }
    for (title, rows) in [("warned", &warned), ("silent", &silent)] {
        eprintln!("== differs, not flagged, {title}");
        for (n, (c, e)) in count(rows).into_iter().take(60) {
            eprintln!("{c}\t{n}\t{e}");
        }
    }
    assert!(
        wrong.is_empty(),
        "differ from BitBake without a warning: {wrong:?}"
    );
}
