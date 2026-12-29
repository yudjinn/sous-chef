//! Values BitBake itself puts in the datastore: `BBINCLUDED` (the files it read), the
//! variables it takes from its environment, and the hash server's address.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use sous_chef::eval::{self, DataStore, Target};
use sous_chef::index::Index;
use sous_chef::workspace::Workspace;

const TOOLS: &str = "TOOLS = \"a ${@'extra' if any(x in (d.getVar('BBINCLUDED') or '') for x in ['one.bbclass', 'probe.bbclass']) else ''}\"\n";

/// `hello` and the configuration, with `conf` at the end of `bitbake.conf` and `recipe` at
/// the end of the recipe; `classes/probe.bbclass` exists.
fn evaluate(conf: &str, recipe: &str) -> (DataStore, DataStore) {
    let (_tmp, root) = common::temp_ws();
    let root = fs::canonicalize(root).unwrap();
    let append = |rel: &str, text: &str| {
        let p = root.join(rel);
        let old = fs::read_to_string(&p).unwrap();
        fs::write(p, format!("{old}\n{text}")).unwrap();
    };
    append("meta-core/conf/bitbake.conf", conf);
    append("meta-core/recipes-core/hello/hello_1.0.bb", recipe);
    fs::write(
        root.join("meta-core/classes/probe.bbclass"),
        "PROBED = \"1\"\n",
    )
    .unwrap();
    let ws = Workspace::discover(&common::ws_config(&root)).unwrap();
    let cache = tempfile::tempdir().unwrap();
    let mut index = Index::open_in(cache.path(), &ws).unwrap();
    index.refresh(&ws).unwrap();
    let at = |r: Option<&str>| {
        let t = Target {
            recipe: r.map(str::to_string),
            ..Target::default()
        };
        eval::evaluate(&index, &ws, &t).unwrap()
    };
    (
        at(Some("meta-core:recipes-core/hello/hello_1.0.bb")),
        at(None),
    )
}

fn certain(ds: &DataStore, name: &str) -> Option<String> {
    let v = ds.value(name).unwrap();
    (!v.unevaluated_python && v.unresolved.is_empty()).then(|| v.text.trim().to_string())
}

/// OE-core's `HOSTTOOLS`: tools added when a class is among the files read. The recipe's own
/// classes count for the recipe, not for the configuration.
#[test]
fn a_class_is_looked_up_in_bbincluded() {
    let (recipe, conf) = evaluate(TOOLS, "inherit probe\n");
    assert_eq!(certain(&recipe, "TOOLS").as_deref(), Some("a extra"));
    assert_eq!(certain(&conf, "TOOLS").as_deref(), Some("a"));
    let (recipe, _) = evaluate(TOOLS, "");
    assert_eq!(certain(&recipe, "TOOLS").as_deref(), Some("a"));
    // While the recipe is parsed, BitBake has the configuration's list.
    let (recipe, _) = evaluate(TOOLS, "inherit probe\nNOW := \"${TOOLS}\"\n");
    assert_eq!(certain(&recipe, "NOW").as_deref(), Some("a"));
    assert_eq!(certain(&recipe, "TOOLS").as_deref(), Some("a extra"));
}

/// Not certain: a class reference that is not followed, and anything but a class name.
#[test]
fn bbincluded_is_not_guessed() {
    let (recipe, _) = evaluate(TOOLS, "inherit ${@os.getpid()}\n");
    assert_eq!(certain(&recipe, "TOOLS"), None);
    for text in [
        "${@d.getVar('BBINCLUDED')}",
        "${@len(d.getVar('BBINCLUDED').split())}",
        "${@'y' if 'meta-core' in d.getVar('BBINCLUDED') else 'n'}",
        "${@bb.utils.contains('BBINCLUDED', 'x', 'y', 'n', d)}",
        "${@'y' if d.getVar('BBINCLUDED') == '' else 'n'}",
        "${BBINCLUDED}",
    ] {
        let (recipe, _) = evaluate(&format!("X = \"{text}\"\n"), "");
        assert_eq!(certain(&recipe, "X"), None, "{text}");
    }
}

/// `SHELL ?= "bash"` does not apply when the environment has a `SHELL`; `=` replaces it.
#[test]
fn a_weak_default_of_an_environment_variable_is_not_certain() {
    let (ds, _) = evaluate("SHELL ?= \"bash\"\nTERMINAL = \"${SHELL}\"\n", "");
    for name in ["SHELL", "TERMINAL"] {
        assert_eq!(ds.value(name).unwrap().text, "bash");
        assert_eq!(certain(&ds, name), None, "{name}");
        let causes = ds.flag_causes(name);
        assert!(
            causes
                .iter()
                .any(|c| c.contains("takes SHELL from the environment")),
            "{causes:?}"
        );
    }
    let (ds, _) = evaluate("SHELL = \"bash\"\nTERMINAL = \"${SHELL}\"\n", "");
    assert_eq!(certain(&ds, "TERMINAL").as_deref(), Some("bash"));
}

#[test]
fn an_automatic_hash_server_gets_a_note() {
    let noted = |conf: &str| {
        let (ds, _) = evaluate(conf, "");
        ds.replay()
            .var_notes
            .get("BB_HASHSERVE")
            .is_some_and(|n| n.iter().any(|n| n.contains("hashserve.sock")))
    };
    assert!(noted("BB_HASHSERVE ??= \"auto\"\n"));
    assert!(!noted("BB_HASHSERVE = \"host:8686\"\n"));
}
