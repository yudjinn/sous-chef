//! What the views of an image ask of many recipes: one evaluation each, on several threads, and
//! the CVEs a recipe's metadata deals with.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::bitbake::cve::{self, CveRules};
use crate::error::{Error, Result};
use crate::eval::{self, DataStore, Target};
use crate::index::Index;
use crate::mcp::tools::recipe;
use crate::workspace::Workspace;

/// How [`Cve::how`] says that a patch of the recipe fixes a CVE.
pub(super) const PATCHED: &str = "patched";

/// `f` of each recipe that is there, with the label of its file, by recipe; and the recipes that
/// cannot be evaluated.
pub(super) fn each<T: Send>(
    ws: &Workspace,
    index: &Index,
    names: &BTreeSet<String>,
    f: impl Fn(&DataStore, String) -> T + Sync,
) -> Result<(BTreeMap<String, T>, Vec<String>)> {
    let names: Vec<&String> = names.iter().collect();
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, 16)
        .min(names.len().max(1));
    let path = index.path();
    let work = || -> Result<Vec<(String, Option<T>)>> {
        let index = Index::open_read_only(path, Duration::from_secs(5))?;
        let mut out = Vec::new();
        while let Some(pn) = names.get(next.fetch_add(1, Ordering::Relaxed)) {
            let Ok((row, _, v)) = recipe::resolve_selected_variant(&index, ws, pn, None) else {
                continue;
            };
            let target = Target {
                recipe: Some(recipe::eval_label(&row, v.as_ref())),
                ..Target::default()
            };
            let found = eval::evaluate(&index, ws, &target)
                .ok()
                .map(|ds| f(&ds, recipe::file_label(&row.file)));
            out.push((pn.to_string(), found));
        }
        Ok(out)
    };
    let parts: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        workers
            .into_iter()
            .map(|w| {
                w.join().unwrap_or_else(|_| {
                    Err(Error::Invalid {
                        msg: "evaluating the recipes failed".into(),
                    })
                })
            })
            .collect()
    });
    let (mut out, mut failed) = (BTreeMap::new(), Vec::new());
    for p in parts {
        for (pn, found) in p? {
            match found {
                Some(t) => {
                    out.insert(pn, t);
                }
                None => failed.push(pn),
            }
        }
    }
    failed.sort();
    Ok((out, failed))
}

/// How a recipe deals with a CVE.
#[derive(Debug, Clone)]
pub(super) struct Cve {
    /// [`PATCHED`], or the word of `CVE_STATUS` (`not-applicable-config`).
    pub how: String,
    /// What the CVE check makes of it: `Patched`, `Ignored`, `Unpatched` or `Unknown`.
    pub state: String,
    /// The patch's file name, or the text of the status.
    pub detail: String,
}

/// The CVEs the patches, `CVE_STATUS`, `CVE_STATUS_GROUPS` and `CVE_CHECK_IGNORE` of a recipe
/// name, as OE-core's `get_patched_cves` and `extend_cve_status` read them.
pub(super) fn cves(ws: &Workspace, ds: &DataStore, rules: CveRules) -> BTreeMap<String, Cve> {
    let words = |name: &str| -> Vec<String> {
        ds.value(name)
            .map(|v| v.text.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default()
    };
    let ignored = |detail: &str| Cve {
        how: "ignored".into(),
        state: "Ignored".into(),
        detail: detail.into(),
    };
    let mut status: BTreeMap<String, Cve> = BTreeMap::new();
    if rules.status {
        let products = ds
            .value("CVE_PRODUCT")
            .or_else(|| ds.value("BPN"))
            .map(|v| v.text)
            .unwrap_or_default();
        let read = |v: &eval::Value| -> Option<Cve> {
            if v.unevaluated_python {
                return Some(Cve {
                    how: "depends on python, not evaluated".into(),
                    state: "Unknown".into(),
                    detail: String::new(),
                });
            }
            let d = cve::decode_status(&v.text, rules);
            if rules.cpe && !cve::product_matches(&d, &products) {
                return None;
            }
            Some(Cve {
                state: ds
                    .flag("CVE_CHECK_STATUSMAP", &d.detail)
                    .map_or("Unpatched".into(), |v| v.text),
                how: d.detail,
                detail: d.description,
            })
        };
        for id in ds.flag_names("CVE_STATUS") {
            if let Some(c) = ds.flag("CVE_STATUS", &id).and_then(|v| read(&v)) {
                status.insert(id, c);
            }
        }
        for id in words("CVE_CHECK_IGNORE") {
            status.insert(id, ignored("CVE_CHECK_IGNORE"));
        }
        for g in words("CVE_STATUS_GROUPS") {
            if let Some(c) = ds.flag(&g, "status").and_then(|v| read(&v)) {
                status.extend(words(&g).into_iter().map(|id| (id, c.clone())));
            }
        }
    } else {
        for id in words("CVE_CHECK_IGNORE") {
            status.insert(id, ignored("CVE_CHECK_IGNORE"));
        }
    }
    status.retain(|id, _| cve::is_cve_id(id));
    for f in recipe::source_files(ws, ds)
        .0
        .into_iter()
        .filter(|f| f.patch)
    {
        let name = f.path.rsplit('/').next().unwrap_or(&f.path).to_string();
        let mut ids: Vec<String> = cve::cve_from_filename(&f.path, rules).into_iter().collect();
        if let Some(text) = f
            .found
            .and_then(|p| ws.confine(&p).ok())
            .and_then(|p| fs::read(p).ok())
        {
            ids.extend(cve::cves_from_patch_text(
                &String::from_utf8_lossy(&text),
                rules,
            ));
        }
        for id in ids {
            // A status goes before a patch; until the rules with CPEs, not one that says
            // `Unpatched`.
            if status
                .get(&id)
                .is_some_and(|c| c.how != PATCHED && (rules.cpe || c.state != "Unpatched"))
            {
                continue;
            }
            status.insert(
                id,
                Cve {
                    how: PATCHED.into(),
                    state: "Patched".into(),
                    detail: name.clone(),
                },
            );
        }
    }
    status
}
