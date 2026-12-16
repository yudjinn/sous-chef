//! `show=licenses` and `show=cves`: what an image ships, looked at for a review. The packages are
//! those of [`super::preview`], so the image need not be built, and beside them the recipes that
//! are deployed next to its root file system (the kernel, `EXTRA_IMAGEDEPENDS`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::preview::{self, Place, Planner, list};
use super::recipes::{self, Cve};
use super::{Args, LIMIT, certain, deployed};
use crate::bitbake::cve::{self, CheckPackage};
use crate::error::{Error, Result};
use crate::eval::supply::{By, for_the_target};
use crate::eval::{DataStore, fnmatch, refused_licenses};
use crate::handles::HandleKind;
use crate::index::Index;
use crate::mcp::Ctx;
use crate::mcp::tools::recipe;
use crate::render::Table;

const NOT_SET: &str = "(not set)";
const NOT_EVALUATED: &str = "(depends on python, not evaluated)";

/// Whether an argument is a CVE id rather than a package.
pub(super) fn is_cve(text: &str) -> bool {
    cve::is_cve_id(&text.trim().to_uppercase())
}

/// The recipes of an image and the packages it takes from each; none for a recipe that is
/// deployed beside the root file system.
struct Contents {
    recipes: BTreeMap<String, Vec<(String, String)>>,
    packages: usize,
}

fn contents(
    ctx: &Ctx,
    index: &Index,
    ds: &DataStore,
    args: &Args,
    dir: Option<&Path>,
    notes: &mut Vec<String>,
) -> Result<Contents> {
    let confine = |p: &Path| ctx.workspace.confine(p);
    let place = Place {
        ws: &ctx.workspace,
        index,
        data: dir,
        confine: &confine,
    };
    let p = preview::plan(place, ds, &args.add, &mut Vec::new())?;
    let mut recipes: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let (mut packages, mut perhaps) = (0, Vec::new());
    for (name, planned) in &p.plan {
        if planned.perhaps {
            perhaps.push(name.clone());
            continue;
        }
        packages += 1;
        recipes
            .entry(planned.pn.clone())
            .or_default()
            .push((name.clone(), planned.package.clone()));
    }
    for pn in beside(&p, ds) {
        recipes.entry(pn).or_default();
    }
    if !perhaps.is_empty() {
        notes.push(format!(
            "note: not looked at, because it is not certain that the image gets them (a recipe is not built yet): {}",
            list(&perhaps)
        ));
    }
    if !p.nothing.is_empty() {
        let names: Vec<String> = p.nothing.keys().cloned().collect();
        notes.push(format!(
            "warning: nothing provides {}: the build would stop (show=preview says more)",
            list(&names)
        ));
    }
    Ok(Contents { recipes, packages })
}

/// The kernel and what `EXTRA_IMAGEDEPENDS` deploys.
fn beside(p: &Planner<'_>, ds: &DataStore) -> BTreeSet<String> {
    let extra = certain(ds, "EXTRA_IMAGEDEPENDS").unwrap_or_default();
    let words = extra
        .split_whitespace()
        .map(|w| w.split(':').next().unwrap_or(w))
        .chain(["virtual/kernel"]);
    words
        .filter_map(|w| match p.supply.build_providers(w) {
            By::Name(by) => p.provider(w, &by),
            _ => None,
        })
        .filter(|pn| for_the_target(pn))
        .collect()
}

/// The licence names of an expression, and whether it offers a choice.
fn names(text: &str) -> (Vec<String>, bool) {
    if [NOT_SET, NOT_EVALUATED].contains(&text) {
        return (vec![text.to_string()], false);
    }
    let spaced = text
        .replace('&', " & ")
        .replace('|', " | ")
        .replace('(', " ( ")
        .replace(')', " ) ");
    let (mut out, mut choice): (Vec<String>, bool) = (Vec::new(), false);
    let mut words = spaced.split_whitespace();
    while let Some(w) = words.next() {
        match w {
            "|" | "OR" => choice = true,
            "&" | "AND" | "(" | ")" => {}
            "WITH" => {
                if let (Some(last), Some(exception)) = (out.last_mut(), words.next()) {
                    last.push_str(&format!(" WITH {exception}"));
                }
            }
            _ => out.push(w.to_string()),
        }
    }
    out.sort();
    out.dedup();
    (out, choice)
}

/// A package, its recipe and its licence.
struct Shipped {
    package: String,
    pn: String,
    license: String,
    file: String,
    refused: std::result::Result<Vec<String>, String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn licenses(
    ctx: &Ctx,
    index: &Index,
    ds: &DataStore,
    image: &str,
    args: &Args,
    dir: Option<PathBuf>,
    full: bool,
    notes: &mut Vec<String>,
) -> Result<Table> {
    let c = contents(ctx, index, ds, args, dir.as_deref(), notes)?;
    let of = |v: &DataStore, name: &str| v.value(name).filter(|v| !v.text.trim().is_empty());
    let (found, failed) = recipes::each(
        &ctx.workspace,
        index,
        &c.recipes.keys().cloned().collect(),
        |r, file| {
            let text = |v: Option<crate::eval::Value>| match v {
                Some(v) if v.unevaluated_python => NOT_EVALUATED.into(),
                Some(v) => v.text.split_whitespace().collect::<Vec<_>>().join(" "),
                None => NOT_SET.to_string(),
            };
            let pn = of(r, "PN").map(|v| v.text).unwrap_or_default();
            let flags = of(r, "LICENSE_FLAGS").map(|v| text(Some(v)));
            // (runtime name, package, licence, what do_rootfs refuses)
            let packages: Vec<_> = c
                .recipes
                .get(&pn)
                .into_iter()
                .flatten()
                .map(|(name, package)| {
                    let own = of(r, &format!("LICENSE:{package}")).or_else(|| of(r, "LICENSE"));
                    (name.clone(), text(own), refused_licenses(ds, r, package))
                })
                .collect();
            (packages, text(of(r, "LICENSE")), flags, file)
        },
    )?;
    let mut all: Vec<Shipped> = Vec::new();
    let mut flagged: Vec<String> = Vec::new();
    for (pn, (packages, license, flags, file)) in found {
        if let Some(f) = flags {
            flagged.push(format!("{pn} ({f})"));
        }
        if packages.is_empty() {
            all.push(Shipped {
                package: "-".into(),
                pn: pn.clone(),
                license,
                file: file.clone(),
                refused: Ok(Vec::new()),
            });
        }
        for (package, license, refused) in packages {
            all.push(Shipped {
                package,
                pn: pn.clone(),
                license,
                file: file.clone(),
                refused,
            });
        }
    }

    let filter = args
        .package
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    let (header, rows): (&[&str], Vec<Vec<String>>) = match filter {
        Some(pat) => {
            let rows: Vec<Vec<String>> = all
                .iter()
                .filter(|s| {
                    names(&s.license).0.iter().any(|l| fnmatch(l, pat))
                        || fnmatch(&s.package, pat)
                        || fnmatch(&s.pn, pat)
                })
                .map(|s| {
                    vec![
                        s.package.clone(),
                        s.pn.clone(),
                        s.license.clone(),
                        s.file.clone(),
                    ]
                })
                .collect();
            (&["package", "recipe", "license", "loc"], rows)
        }
        None => {
            // Licence: packages, recipes, and those where it is one of a choice.
            let mut by: BTreeMap<String, (usize, BTreeSet<String>)> = BTreeMap::new();
            for s in &all {
                let (list, choice) = names(&s.license);

                for l in list {
                    let e = by.entry(l).or_default();
                    e.0 += usize::from(s.package != "-");
                    e.1.insert(if choice {
                        format!("{} (a choice)", s.pn)
                    } else {
                        s.pn.clone()
                    });
                }
            }
            let mut rows: Vec<_> = by.into_iter().collect();
            rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
            let rows = rows
                .into_iter()
                .map(|(l, (n, pns))| {
                    let pns: Vec<String> = pns.into_iter().collect();
                    vec![
                        l,
                        n.to_string(),
                        if full { pns.join(", ") } else { list(&pns) },
                    ]
                })
                .collect();
            (&["license", "packages", "recipes"], rows)
        }
    };
    let count = rows.len();
    let mut t = table(
        ctx,
        header,
        rows,
        full,
        &format!("licences of {image}"),
        notes,
    )?;

    let refused: Vec<String> = all
        .iter()
        .filter_map(|s| match &s.refused {
            Ok(l) if !l.is_empty() => Some(format!("{} ({})", s.package, l.join(" "))),
            _ => None,
        })
        .collect();
    let bad = ds.value("INCOMPATIBLE_LICENSE").map(|v| v.text);
    let bad = bad.as_deref().map(str::trim).filter(|b| !b.is_empty());
    if !refused.is_empty() {
        t.note(&format!(
            "warning: do_rootfs would stop: INCOMPATIBLE_LICENSE refuses {}",
            list(&refused)
        ));
    }
    let unknown: BTreeSet<String> = all
        .iter()
        .filter_map(|s| Some(format!("{}: {}", s.package, s.refused.as_ref().err()?)))
        .collect();
    if !unknown.is_empty() {
        t.note(&format!(
            "warning: whether INCOMPATIBLE_LICENSE refuses them cannot be told: {}",
            list(&unknown.into_iter().collect::<Vec<_>>())
        ));
    }
    match filter {
        Some(pat) => t.note(&format!(
            "{image}: {count} of {} packages and {} recipes beside the root file system match {pat}",
            c.packages,
            c.recipes.values().filter(|p| p.is_empty()).count()
        )),
        None => t.note(&format!(
            "{image}: {} packages of {} recipes, {count} licences; INCOMPATIBLE_LICENSE is {}",
            c.packages,
            c.recipes.values().filter(|p| !p.is_empty()).count(),
            bad.map_or("not set: nothing is refused".into(), |b| format!("\"{b}\""))
        )),
    }
    failed_note(&failed, notes);
    if !flagged.is_empty() {
        notes.push(format!(
            "note: LICENSE_FLAGS, accepted by LICENSE_FLAGS_ACCEPTED: {}",
            list(&flagged)
        ));
    }
    let beside: Vec<String> = c
        .recipes
        .iter()
        .filter(|(_, p)| p.is_empty())
        .map(|(pn, _)| pn.clone())
        .collect();
    if !beside.is_empty() {
        notes.push(format!(
            "note: deployed beside the root file system, and counted without packages: {}",
            list(&beside)
        ));
    }
    notes.push("note: what LICENSE says; the sources were not looked at".into());
    Ok(t)
}

fn failed_note(failed: &[String], notes: &mut Vec<String>) {
    if !failed.is_empty() {
        notes.push(format!(
            "warning: not in the answer, because they could not be evaluated: {}",
            list(failed)
        ));
    }
}

/// The rows, the first [`LIMIT`] unless `full`, the rest under a handle.
fn table(
    ctx: &Ctx,
    header: &[&str],
    rows: Vec<Vec<String>>,
    full: bool,
    what: &str,
    notes: &mut Vec<String>,
) -> Result<Table> {
    let mut t = Table::new(header);
    let shown = if full { rows.len() } else { LIMIT };
    for r in rows.iter().take(shown) {
        t.row(&r.iter().map(String::as_str).collect::<Vec<_>>());
    }
    if rows.len() > shown {
        let text: Vec<String> = rows.iter().map(|r| r.join("\t")).collect();
        let h = ctx
            .handles
            .put(HandleKind::Text, what, text.join("\n").as_bytes())?;
        t.limited(rows.len() - shown, shown);
        notes.push(format!(
            "note: all {} rows are stored under {h}: slice handle={h}",
            rows.len()
        ));
    }
    Ok(t)
}

/// What is known of a recipe's CVEs.
struct Known {
    version: String,
    declared: BTreeMap<String, Cve>,
    /// The build's report, and its file.
    report: Option<(CheckPackage, String)>,
    file: String,
}

impl Known {
    /// The report's score of a CVE.
    fn score(&self, id: &str) -> Option<f64> {
        let (p, _) = self.report.as_ref()?;
        p.issues.iter().find(|i| i.id == id)?.score()
    }

    /// Every CVE with its state, and what is said about it: the metadata's word goes before the
    /// report's, which may be older.
    fn all(&self) -> BTreeMap<String, (String, String)> {
        let mut out: BTreeMap<String, (String, String)> = BTreeMap::new();
        for i in self.report.iter().flat_map(|(p, _)| &p.issues) {
            let mut text = i.score_text();
            for d in i.detail.iter().chain(&i.description) {
                text.push_str(&format!(", {d}"));
            }
            out.insert(i.id.clone(), (i.status.clone(), text));
        }
        for (id, c) in &self.declared {
            let text = if c.detail.is_empty() {
                c.how.clone()
            } else {
                format!("{}: {}", c.how, c.detail)
            };
            out.insert(id.clone(), (c.state.clone(), text));
        }
        out
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cves(
    ctx: &Ctx,
    index: &Index,
    ds: &DataStore,
    image: &str,
    args: &Args,
    dir: Option<PathBuf>,
    full: bool,
    notes: &mut Vec<String>,
) -> Result<Table> {
    let one = args
        .package
        .as_deref()
        .map(|p| p.trim().to_uppercase())
        .filter(|p| !p.is_empty());
    if let Some(id) = one.as_deref().filter(|id| !cve::is_cve_id(id)) {
        return Err(Error::Invalid {
            msg: format!(
                "{id:?} is no CVE id (CVE-2026-1234); for one recipe use the recipe tool with show=cve"
            ),
        });
    }
    let c = contents(ctx, index, ds, args, dir.as_deref(), notes)?;
    let ws = &ctx.workspace;
    let (rules, rules_note) = recipe::cve_rules(ws);
    let whole = image_report(ctx, ds, image, notes);
    let (found, failed) = recipes::each(
        ws,
        index,
        &c.recipes.keys().cloned().collect(),
        |r, file| {
            let text = |name: &str| {
                r.value(name)
                    .map(|v| v.text.trim().to_string())
                    .unwrap_or_default()
            };
            let pn = text("PN");
            let report = whole
                .as_ref()
                .and_then(|(all, file)| {
                    let p = all.iter().find(|p| p.name == pn)?;
                    Some((p.clone(), file.clone()))
                })
                .or_else(|| {
                    recipe::cve_reports(ws, r, &pn)
                        .into_iter()
                        .find_map(|p: PathBuf| {
                            let text = fs::read_to_string(ws.confine(&p).ok()?).ok()?;
                            let found = cve::read_check_json(&text, &pn).ok()??;
                            Some((found, p.display().to_string()))
                        })
                });
            Known {
                version: text("PV"),
                declared: recipes::cves(ws, r, rules),
                report,
                file,
            }
        },
    )?;

    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut total: BTreeMap<&str, usize> = BTreeMap::new();
    let (mut silent, mut reported) = (0, 0);
    let mut older: Vec<String> = Vec::new();
    let mut counted: Vec<(usize, Vec<String>)> = Vec::new();
    for (pn, k) in &found {
        if let Some((p, _)) = &k.report {
            reported += 1;
            // The report writes `1.2+git` as it is, with or without the revision.
            if !p.version.starts_with(&k.version) {
                older.push(format!("{pn} ({})", p.version));
            }
        }
        let all = k.all();
        if let Some(id) = &one {
            if let Some((state, text)) = all.get(id) {
                rows.push(vec![
                    pn.clone(),
                    k.version.clone(),
                    state.clone(),
                    text.clone(),
                    k.file.clone(),
                ]);
            }
            continue;
        }
        let (mut open, mut patched, mut ignored) = (Vec::new(), 0, 0);
        for (id, (state, text)) in &all {
            match state.as_str() {
                "Patched" => patched += 1,
                "Ignored" => ignored += 1,
                _ => open.push((k.score(id), id, text)),
            }
        }
        // The worst first; what the metadata calls open before all, as somebody looked at it.
        open.sort_by(|a, b| {
            let rank = |s: &Option<f64>| s.unwrap_or(0.0);
            k.declared
                .contains_key(b.1)
                .cmp(&k.declared.contains_key(a.1))
                .then(rank(&b.0).total_cmp(&rank(&a.0)))
                .then(a.1.cmp(b.1))
        });
        let open: Vec<String> = open
            .into_iter()
            .map(|(score, id, text)| match score {
                _ if k.declared.contains_key(id) => format!("{id} ({text})"),
                Some(s) => format!("{id} ({s})"),
                None => id.clone(),
            })
            .collect();
        *total.entry("open").or_default() += open.len();
        *total.entry("patched").or_default() += patched;
        *total.entry("ignored").or_default() += ignored;
        if all.is_empty() {
            silent += 1;
            continue;
        }
        counted.push((
            open.len(),
            vec![
                pn.clone(),
                k.version.clone(),
                // Without a report nobody has looked for the open ones.
                if open.is_empty() && k.report.is_none() {
                    "?".into()
                } else {
                    open.len().to_string()
                },
                patched.to_string(),
                ignored.to_string(),
                if open.is_empty() {
                    "-".into()
                } else if full {
                    open.join(", ")
                } else {
                    list(&open)
                },
                k.file.clone(),
            ],
        ));
    }
    let header: &[&str] = if one.is_some() {
        &["recipe", "version", "state", "detail", "loc"]
    } else {
        counted.sort_by_key(|(open, _)| std::cmp::Reverse(*open));
        rows = counted.into_iter().map(|(_, r)| r).collect();
        &[
            "recipe", "version", "open", "patched", "ignored", "open ids", "loc",
        ]
    };
    let none = rows.is_empty();
    let mut t = table(ctx, header, rows, full, &format!("CVEs of {image}"), notes)?;
    match &one {
        Some(id) if none => t.note(&format!(
            "{image}: none of its {} recipes names {id}{}. That does not say it is not affected: \
             the version may be fixed, the CVE may be of something else, or nobody looked",
            found.len(),
            if reported > 0 {
                ", nor does the build's CVE report"
            } else {
                ""
            }
        )),
        Some(_) => {}
        None => {
            let n = |k: &str| total.get(k).copied().unwrap_or(0);
            t.note(&format!(
                "{image}: {} recipes: {}, {} patched, {} ignored; {silent} recipes name none",
                found.len(),
                match (n("open"), reported) {
                    (0, 0) => "open CVEs are not known without a CVE report".into(),
                    (o, 0) => format!("{o} CVEs open by CVE_STATUS, others not known"),
                    (o, _) => format!("{o} CVEs open"),
                },
                n("patched"),
                n("ignored")
            ));
        }
    }
    failed_note(&failed, notes);
    if let Some(n) = rules_note {
        notes.push(n);
    }
    if reported == 0 {
        notes.push(format!(
            "note: only what the metadata names (patches, {}): no CVE report of a build was found, so CVEs nobody has dealt with are missing; {}",
            if rules.status {
                "CVE_STATUS"
            } else {
                "CVE_CHECK_IGNORE"
            },
            how_to_report(ctx, index)
        ));
    } else {
        let files: BTreeSet<&str> = found
            .values()
            .filter_map(|k| Some(k.report.as_ref()?.1.as_str()))
            .collect();
        notes.push(format!(
            "note: with the CVE report of the last build for {reported} of {} recipes ({}); where the metadata names a CVE, it counts",
            found.len(),
            match files.first() {
                Some(f) if files.len() == 1 => f.to_string(),
                Some(f) => format!("{f} and {} more", files.len() - 1),
                None => "-".into(),
            }
        ));
    }
    if !older.is_empty() {
        notes.push(format!(
            "warning: the report is of another version of: {}",
            list(&older)
        ));
    }
    Ok(t)
}

/// The CVE report of the whole image: what `sbom-cve-check.bbclass` or `cve-check.bbclass`
/// deploys beside it.
fn image_report(
    ctx: &Ctx,
    ds: &DataStore,
    image: &str,
    notes: &mut Vec<String>,
) -> Option<(Vec<CheckPackage>, String)> {
    // `<image>.json` is the report of `cve-check`; `<image>.testdata.json` and others are not.
    let link = |middle: &str| matches!(middle, "" | ".rootfs");
    let newest = [
        deployed(ctx, ds, image, ".sbom-cve-check.yocto.json", &|_| true).0,
        deployed(ctx, ds, image, ".json", &link).0,
    ];
    for p in newest.into_iter().flatten() {
        let Some(text) = ctx
            .workspace
            .confine(&p)
            .ok()
            .and_then(|p| fs::read_to_string(p).ok())
        else {
            continue;
        };
        match cve::read_check_packages(&text) {
            Ok(all) => return Some((all, p.display().to_string())),
            Err(e) => notes.push(format!("note: {} was not read: {e}", p.display())),
        }
    }
    None
}

/// What turns the report on in this OE-core.
fn how_to_report(ctx: &Ctx, index: &Index) -> String {
    let has = |name: &str| {
        crate::index::query::class_files(index, &ctx.workspace, name, false)
            .is_ok_and(|f| !f.is_empty())
    };
    if has("cve-check") {
        "INHERIT += \"cve-check\" and a build make one".into()
    } else if has("sbom-cve-check") {
        "OE_FRAGMENTS += \"core/yocto/sbom-cve-check\" and a build make one".into()
    } else {
        "this OE-core has no class that makes one".into()
    }
}
