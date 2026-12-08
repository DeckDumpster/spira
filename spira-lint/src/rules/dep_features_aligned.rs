//! `dep-features-aligned` — every member names a registry dependency with the same features.
//! Contract: DESIGN.md.

use crate::SyncCell as Cell;
use std::collections::{BTreeMap, BTreeSet};

use crate::{Entry, Finding, LintError, Rule, Tree};

const NAME: &str = "dep-features-aligned";

#[derive(Default)]
pub struct DepFeaturesAligned {
    checked: Cell<Option<usize>>,
}

struct Decl {
    manifest: String,
    features: BTreeSet<String>,
    default_features: bool,
}

fn declarations(manifest: &str, v: &toml::Value, out: &mut BTreeMap<String, Vec<Decl>>) {
    let mut tables: Vec<&toml::Value> = vec![v];
    tables.extend(
        v.get("target")
            .and_then(|t| t.as_table())
            .into_iter()
            .flat_map(|t| t.values()),
    );
    for t in tables {
        for kind in ["dependencies", "dev-dependencies"] {
            for (key, d) in t.get(kind).and_then(|d| d.as_table()).into_iter().flatten() {
                let registry = match d {
                    toml::Value::String(_) => true,
                    _ => {
                        d.get("path").is_none()
                            && d.get("workspace").and_then(|w| w.as_bool()) != Some(true)
                    }
                };
                if !registry {
                    continue;
                }
                let name = d
                    .get("package")
                    .and_then(|p| p.as_str())
                    .unwrap_or(key)
                    .to_string();
                let features = d
                    .get("features")
                    .and_then(|f| f.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_str().map(String::from))
                    .collect();
                let default_features = d
                    .get("default-features")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(true);
                out.entry(name).or_default().push(Decl {
                    manifest: manifest.into(),
                    features,
                    default_features,
                });
            }
        }
    }
}

fn judge(decls: BTreeMap<String, Vec<Decl>>) -> (usize, Vec<Finding>) {
    let mut out = Vec::new();
    let mut compared = 0;
    for (name, ds) in decls {
        let union: BTreeSet<&String> = ds.iter().flat_map(|d| d.features.iter()).collect();
        let default_features = ds.iter().any(|d| d.default_features);
        compared += ds.len();
        let mut seen = BTreeSet::new();
        for d in &ds {
            let missing: Vec<&str> = union
                .iter()
                .filter(|f| !d.features.contains(**f))
                .map(|f| f.as_str())
                .collect();
            let mut why = Vec::new();
            if !missing.is_empty() {
                why.push(format!("lacks feature(s) {}", missing.join(", ")));
            }
            if d.default_features != default_features {
                why.push(format!(
                    "sets default-features = {} where another member sets {default_features}",
                    d.default_features
                ));
            }
            if why.is_empty() || !seen.insert((d.manifest.clone(), why.clone())) {
                continue;
            }
            out.push(Finding {
                rule: NAME,
                path: d.manifest.clone(),
                line: None,
                message: format!("`{name}` {}", why.join("; ")),
            });
        }
    }
    (compared, out)
}

impl Rule for DepFeaturesAligned {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == "Cargo.toml" || e.path.ends_with("/Cargo.toml")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let mut decls = BTreeMap::new();
        let mut out = Vec::new();
        for e in crate::scope(tree, self)? {
            let Some(c) = tree.content(e) else { continue };
            match toml::from_str::<toml::Value>(&String::from_utf8_lossy(c)) {
                Ok(v) => declarations(&e.path, &v, &mut decls),
                Err(err) => out.push(Finding {
                    rule: NAME,
                    path: e.path.clone(),
                    line: None,
                    message: format!("does not parse: {err}"),
                }),
            }
        }
        let (compared, found) = judge(decls);
        if compared == 0 {
            return Err(LintError::Refused(
                "no manifest declares a registry dependency — nothing to lint".into(),
            ));
        }
        out.extend(found);
        if out.is_empty() {
            self.checked.set(Some(compared));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked
            .get()
            .map(|n| (n, "registry dependency declarations".into()))
    }

    fn hint(&self) -> &'static str {
        "name the dependency with the union of the features every member names for it: that is what \
`cargo build --workspace` (the release) already resolves, and it makes a `-p` selection build the same unit"
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(DepFeaturesAligned::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn run(a: &str, b: &str) -> Result<Vec<Finding>, LintError> {
        let t = TempDir::new("dfa");
        t.write(
            "a/Cargo.toml",
            &format!("[package]\nname = \"a\"\n\n[dependencies]\n{a}\n"),
        );
        t.write(
            "b/Cargo.toml",
            &format!("[package]\nname = \"b\"\n\n[dev-dependencies]\n{b}\n"),
        );
        let tree = Tree::from_paths(
            t.path(),
            ["a/Cargo.toml", "b/Cargo.toml"],
            std::iter::empty::<&str>(),
        );
        let rule = DepFeaturesAligned::default();
        let r = rule.check(&tree);
        if matches!(&r, Ok(f) if f.is_empty()) {
            assert_eq!(rule.checked().map(|c| c.0), Some(2));
        }
        r
    }

    #[test_id(thpnyso)]
    #[test]
    fn a_manifest_missing_a_feature_another_names_is_refused() {
        let f = run(
            "serde_json = \"1\"",
            "serde_json = { version = \"1\", features = [\"preserve_order\"] }",
        )
        .unwrap();
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].path, "a/Cargo.toml");
        assert!(f[0].message.contains("preserve_order"), "{f:?}");
    }

    #[test_id(ttm2wus)]
    #[test]
    fn manifests_that_agree_pass_and_are_counted() {
        let f = run(
            "serde_json = { version = \"1\", features = [\"preserve_order\"] }",
            "serde_json = { version = \"1.0\", features = [\"preserve_order\"] }",
        )
        .unwrap();
        assert!(f.is_empty(), "{f:?}");
    }

    #[test_id(trble59)]
    #[test]
    fn a_default_features_split_is_refused() {
        let f = run(
            "rustls = { version = \"0.23\", default-features = false }",
            "rustls = \"0.23\"",
        )
        .unwrap();
        assert_eq!(f.len(), 1, "{f:?}");
        assert!(f[0].message.contains("default-features"), "{f:?}");
    }

    #[test_id(tm1esds)]
    #[test]
    fn a_tree_with_no_registry_dependency_refuses_rather_than_pass() {
        let t = TempDir::new("dfa-none");
        t.write(
            "a/Cargo.toml",
            "[package]\nname = \"a\"\n\n[dependencies]\nb = { path = \"../b\" }\n",
        );
        let tree = Tree::from_paths(t.path(), ["a/Cargo.toml"], std::iter::empty::<&str>());
        assert!(DepFeaturesAligned::default().check(&tree).is_err());
    }

    #[test_id(ty4bzku)]
    #[test]
    fn target_tables_and_renames_count_while_workspace_and_build_dependencies_do_not() {
        let t = TempDir::new("dfa-kinds");
        t.write("a/Cargo.toml", "[package]\nname = \"a\"\n\n[target.'cfg(unix)'.dependencies]\nserde_json = \"1\"\n\n[build-dependencies]\nsha2 = \"0.10\"\n");
        t.write("b/Cargo.toml", "[package]\nname = \"b\"\n\n[dependencies]\nsj = { package = \"serde_json\", version = \"1\", features = [\"preserve_order\"] }\nsha2 = { version = \"0.10\", features = [\"compress\"] }\nx = { workspace = true, features = [\"f\"] }\n\n[dev-dependencies]\nx = \"1\"\n");
        let tree = Tree::from_paths(
            t.path(),
            ["a/Cargo.toml", "b/Cargo.toml"],
            std::iter::empty::<&str>(),
        );
        let f = DepFeaturesAligned::default().check(&tree).unwrap();
        let got: Vec<_> = f
            .iter()
            .map(|f| (f.path.as_str(), f.message.as_str()))
            .collect();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "a/Cargo.toml");
        assert!(
            got[0].1.contains("serde_json") && got[0].1.contains("preserve_order"),
            "{got:?}"
        );
    }
}
