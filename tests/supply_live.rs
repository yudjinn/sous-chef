//! `eval::supply` against BitBake's own parse cache: for every dependency of every recipe,
//! whether something provides it.
//!
//! `SOUS_CHEF_SUPPLY=<build directory> SOUS_CHEF_BBCACHE=<json of the cache> cargo test --release
//! --test supply_live -- --ignored --nocapture`. The JSON, made from the `CoreRecipeInfo`
//! entries of `bb_cache.dat` that are not skipped, is `{"build": {name: provided}, "run": ...}` for
//! every word of their `DEPENDS`, and of `RDEPENDS` and `RRECOMMENDS`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use sous_chef::config::Config;
use sous_chef::eval::supply::{By, Found, Supply};
use sous_chef::index::Index;
use sous_chef::workspace::Workspace;

#[test]
#[ignore = "needs the live environment and a dump of BitBake's cache"]
fn every_dependency_is_found_where_bitbake_finds_it() {
    let (Some(build), Some(json)) = (
        std::env::var_os("SOUS_CHEF_SUPPLY").map(PathBuf::from),
        std::env::var_os("SOUS_CHEF_BBCACHE").map(PathBuf::from),
    ) else {
        eprintln!("skipped: SOUS_CHEF_SUPPLY or SOUS_CHEF_BBCACHE is not set");
        return;
    };
    let ws = Workspace::discover(&Config {
        work_dir: build.parent().unwrap().to_path_buf(),
        build_dir: Some(build),
        ..Config::default()
    })
    .unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut index = Index::open_in(cache.path(), &ws).unwrap();
    index.refresh(&ws).unwrap();
    let started = std::time::Instant::now();
    let supply = Supply::collect(&index, &ws, None).unwrap();
    eprintln!(
        "collected in {:?}, failed: {:?}",
        started.elapsed(),
        supply.failed
    );

    let real: BTreeMap<String, BTreeMap<String, bool>> =
        serde_json::from_slice(&std::fs::read(json).unwrap()).unwrap();
    let (mut wrong, mut lost) = (Vec::new(), Vec::new());
    for (kind, names) in &real {
        let (mut yes, mut no, mut unsure) = (0, Vec::new(), Vec::new());
        for (n, theirs) in names {
            let ours = match kind.as_str() {
                "build" => supply.build(n),
                _ => supply.run(n),
            };
            match (theirs, &ours) {
                (true, Found::Yes) => yes += 1,
                (_, Found::Unsure { .. }) => unsure.push((n, ours, theirs)),
                // BitBake's cache does not apply ASSUME_PROVIDED.
                (false, _) => no.push((n, ours)),
                (true, _) => wrong.push((kind, n, ours)),
            }
        }
        eprintln!("{kind}: {yes} found, not in the cache: {no:#?}, unsure: {unsure:#?}");
    }
    // What the preview of an image asks.
    for (n, _) in real["run"].iter().filter(|(_, theirs)| **theirs) {
        if supply.runtime_providers(n) == By::Nothing {
            lost.push(n);
        }
    }
    assert!(lost.is_empty(), "{} without a recipe: {lost:?}", lost.len());
    assert!(
        wrong.is_empty(),
        "{} reported missing: {wrong:#?}",
        wrong.len()
    );
}
