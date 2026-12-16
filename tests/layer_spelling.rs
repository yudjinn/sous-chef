//! Paths in values have the layer root as `BBLAYERS` writes it (BitBake `cookerdata.py`:
//! `LAYERDIR` is the word itself), while files are found under the resolved root.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use sous_chef::eval::{self, ConfigCache, Target};
use sous_chef::index::{Index, query};
use sous_chef::workspace::Workspace;

#[test]
fn values_keep_the_bblayers_spelling() {
    let (_tmp, root) = common::temp_ws();
    let root = fs::canonicalize(root).unwrap();
    fs::create_dir(root.join("links")).unwrap();
    std::os::unix::fs::symlink(root.join("meta-mine"), root.join("links/mine")).unwrap();
    let conf = root.join("build/conf/bblayers.conf");
    let text = fs::read_to_string(&conf).unwrap();
    fs::write(
        &conf,
        text.replace("${TOPDIR}/../meta-mine", "${TOPDIR}/../links/mine/"),
    )
    .unwrap();
    let dir = root.join("meta-mine/recipes-app/spelled");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("spelled_1.0.bb"),
        "LICENSE = \"CLOSED\"\nWHERE := \"${THISDIR}\"\n\
         require ${THISDIR}/by-value.inc\nrequire by-name.inc\n",
    )
    .unwrap();
    fs::write(dir.join("by-value.inc"), "BY_VALUE := \"${FILE}\"\n").unwrap();
    fs::write(dir.join("by-name.inc"), "BY_NAME := \"${FILE}\"\n").unwrap();
    // BBMASK is matched against the path as BitBake globs it.
    fs::write(dir.join("masked_1.0.bb"), "LICENSE = \"CLOSED\"\n").unwrap();
    let local = root.join("build/conf/local.conf");
    let text = fs::read_to_string(&local).unwrap();
    fs::write(
        &local,
        format!("{text}\nBBMASK = \"links/mine/.*/masked_\"\n"),
    )
    .unwrap();

    let ws = Workspace::discover(&common::ws_config(&root)).unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut idx = Index::open_in(cache.path(), &ws).unwrap();
    idx.refresh(&ws).unwrap();

    // `..` stays, the trailing `/` goes.
    let spelled = format!("{}/build/../links/mine/recipes-app/spelled", root.display());
    let ds = eval::evaluate_with(
        &ConfigCache::new(),
        &idx,
        &ws,
        &Target {
            recipe: Some("spelled".into()),
            ..Target::default()
        },
    )
    .unwrap();
    let value = |n: &str| ds.value(n).map(|v| v.text).unwrap_or_default();
    assert_eq!(value("FILE"), format!("{spelled}/spelled_1.0.bb"));
    assert_eq!(value("WHERE"), spelled);
    assert_eq!(value("BY_VALUE"), format!("{spelled}/by-value.inc"));
    assert_eq!(value("BY_NAME"), format!("{spelled}/by-name.inc"));
    assert_eq!(value("FILE_LAYERNAME"), "mine");

    let masked = query::find_recipes(&idx, "masked").unwrap();
    assert!(
        masked.is_empty()
            || query::not_collected(&idx, masked[0].file.id)
                .unwrap()
                .is_some(),
        "{masked:?}"
    );

    // Both spellings name the same file.
    let real = root.join("meta-mine/recipes-app/spelled/spelled_1.0.bb");
    let written = ws.written_path(&real);
    assert_eq!(written.to_string_lossy(), value("FILE"));
    assert_eq!(ws.real_path(&written), real);
    assert!(ws.confine(&written).is_ok());
}
