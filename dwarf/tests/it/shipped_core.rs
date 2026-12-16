//! Every shipped rune's declared core statute is in the catalog a fresh installation is seeded with.

use dwarf::brief::missing_core;
use dwarf::conf::Rune;
use dwarf::ports::{Env, Seam};
use dwarf::seam::{parse_snapshot, BashSeam, SNAPSHOT_VARS};
use std::collections::BTreeMap;

fn home() -> std::path::PathBuf {
    testkit::manifest_dir().join("../spira")
}

/// The store a fresh `seed.sh` leaves: one key per `statutes/law-*.txt`, under its file name.
fn seeded_catalog() -> BTreeMap<String, String> {
    let mut cat = BTreeMap::new();
    for e in std::fs::read_dir(home().join("statutes")).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("law-") && name.ends_with(".txt") {
            let key = name.trim_end_matches(".txt").to_string();
            cat.insert(key, std::fs::read_to_string(&p).unwrap());
        }
    }
    cat
}

fn shipped_runes() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home().join("runes"))
        .unwrap()
        .filter_map(|e| {
            let n = e.unwrap().file_name().to_string_lossy().into_owned();
            n.strip_suffix(".rune").map(str::to_string)
        })
        .collect();
    names.sort();
    names
}

fn rune_as_a_worker_reads_it(name: &str) -> Rune {
    let dir = testkit::TempDir::new("dwarf-shipped-core");
    let lib = dir.path().join("lib.sh");
    let mut text = String::from("READY_ARGS=()\nrune_exclude() { :; }\n");
    for r in shipped_runes() {
        let src = std::fs::read_to_string(home().join(format!("runes/{r}.rune"))).unwrap();
        for w in src.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if w.starts_with("SPIRA_") && w.ends_with("_LABEL") {
                text.push_str(&format!("{w}=x\n"));
            }
        }
    }
    std::fs::write(&lib, text).unwrap();
    let env = Env::new(Default::default(), Default::default())
        .with_seam_path(vec![("PATH".into(), std::env::var("PATH").unwrap())]);
    let seam = BashSeam {
        lib,
        rune_file: home().join(format!("runes/{name}.rune")),
        rune: name.into(),
        env: &env,
    };
    let vars: Vec<String> = SNAPSHOT_VARS.iter().map(|s| s.to_string()).collect();
    let out = seam.call("_dwarf_snapshot", &vars);
    let snap = parse_snapshot(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", out.stderr));
    Rune::from_vars(name, &snap.vars)
}

fn shipped_default_core() -> String {
    let reg = spira_config::registry::Registry::from_dirs(&home()).unwrap();
    let key = reg
        .get("SPIRA_STATUTE_CORE")
        .expect("the key is registered");
    spira_config::registry::literal_default(key)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

/// `(rune, slug)` for every declared core slug the catalog does not hold.
fn unresolved(catalog: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let json = serde_json::to_string(catalog).unwrap();
    let default = shipped_default_core();
    let mut out = Vec::new();
    for name in shipped_runes() {
        let rune = rune_as_a_worker_reads_it(&name);
        let core = if rune.statute_core.is_empty() {
            default.clone()
        } else {
            rune.statute_core.clone()
        };
        for slug in missing_core(&json, &rune.memory_prefixes, &core) {
            out.push((name.clone(), slug));
        }
    }
    out
}

#[test_id(tshipcr)]
#[test]
fn every_shipped_runes_declared_core_is_in_the_seeded_catalog() {
    let catalog = seeded_catalog();
    assert!(!catalog.is_empty(), "the catalog read no statutes");
    assert!(shipped_runes().len() > 1, "no runes were read");
    assert!(
        !shipped_default_core().is_empty(),
        "the default core is empty"
    );
    assert_eq!(unresolved(&catalog), Vec::<(String, String)>::new());
}

#[test_id(tshippc)]
#[test]
fn the_core_check_names_a_declared_statute_taken_out_of_the_catalog() {
    let mut catalog = seeded_catalog();
    let slug = "law-a-skuld-draft-is-checked-against-its-source";
    catalog
        .remove(slug)
        .expect("the catalog holds the statute to remove");
    assert_eq!(
        unresolved(&catalog),
        vec![("source-check".to_string(), slug.to_string())]
    );
}
