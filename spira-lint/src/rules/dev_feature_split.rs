//! `dev-feature-split` — a dev-dependency never widens the features of a normal dependency of
//! the same manifest. Cargo resolves a test build with the dev entry unified in and a `--bins`
//! build without it, so the crate, and every crate above it, compiles once for each.

use crate::SyncCell as Cell;
use std::collections::BTreeSet;

use crate::{Entry, Finding, LintError, Rule, Tree};

const NAME: &str = "dev-feature-split";
const NORMAL: &str = "dependencies";
const DEV: &str = "dev-dependencies";

#[derive(Default)]
pub struct DevFeatureSplit {
    checked: Cell<Option<usize>>,
}

struct Dep<'a> {
    /// The `target.<cfg>` the entry's table sits under.
    target: Option<&'a str>,
    key: &'a str,
    package: &'a str,
    features: BTreeSet<&'a str>,
    default_features: bool,
}

fn entries<'a>(manifest: &'a toml::Table, kind: &str) -> Vec<Dep<'a>> {
    let mut tables = vec![(None, manifest)];
    let targets = manifest
        .get("target")
        .and_then(|t| t.as_table())
        .into_iter()
        .flatten();
    tables.extend(targets.filter_map(|(cfg, t)| Some((Some(cfg.as_str()), t.as_table()?))));
    let mut out = Vec::new();
    for (target, table) in tables {
        for (key, d) in table
            .get(kind)
            .and_then(|d| d.as_table())
            .into_iter()
            .flatten()
        {
            out.push(Dep {
                target,
                key,
                package: d.get("package").and_then(|p| p.as_str()).unwrap_or(key),
                features: d
                    .get("features")
                    .and_then(|f| f.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_str())
                    .collect(),
                default_features: d.get("default-features").and_then(|f| f.as_bool())
                    != Some(false),
            });
        }
    }
    out
}

/// The 1-based line that declares `dep` among the dev tables: its key, or its own table header.
fn dev_line(text: &str, dep: &Dep) -> Option<usize> {
    let mut path: Vec<&str> = vec![DEV];
    if let Some(cfg) = dep.target {
        path = vec!["target", cfg, DEV];
    }
    let mut inside = false;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') {
            let header = header_path(line);
            if header
                .split_last()
                .is_some_and(|(last, rest)| rest == path && last == dep.key)
            {
                return Some(i + 1);
            }
            inside = header == path;
        } else if inside {
            let key = line
                .split(['=', '.'])
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(['"', '\'']);
            if key == dep.key {
                return Some(i + 1);
            }
        }
    }
    None
}

/// A `[a.'b'.c]` header as its keys, read by the TOML parser so quoting means what cargo means.
fn header_path(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut table = line.parse::<toml::Table>().ok();
    while let Some((key, value)) = table.and_then(|t| t.into_iter().next()) {
        out.push(key);
        table = match value {
            toml::Value::Table(t) => Some(t),
            _ => None,
        };
    }
    out
}

fn judge(path: &str, text: &str) -> Vec<Finding> {
    let finding = |line, message| Finding {
        rule: NAME,
        path: path.into(),
        line,
        message,
    };
    let manifest: toml::Table = match text.parse() {
        Ok(m) => m,
        Err(e) => return vec![finding(None, format!("does not parse: {e}"))],
    };
    let normal = entries(&manifest, NORMAL);
    let mut out = Vec::new();
    for dev in entries(&manifest, DEV) {
        let same: Vec<&Dep> = normal.iter().filter(|n| n.package == dev.package).collect();
        if same.is_empty() {
            continue;
        }
        let mut adds: Vec<String> = dev
            .features
            .iter()
            .filter(|f| !same.iter().any(|n| n.features.contains(*f)))
            .map(|f| format!("feature \"{f}\""))
            .collect();
        if dev.default_features && !same.iter().any(|n| n.default_features) {
            adds.push("default features".into());
        }
        if !adds.is_empty() {
            let message = format!(
                "dev-dependency {} adds {} to the normal entry: put the feature on the normal entry",
                dev.package,
                adds.join(", ")
            );
            out.push(finding(dev_line(text, &dev), message));
        }
    }
    out
}

impl Rule for DevFeatureSplit {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &Entry) -> bool {
        e.path == "Cargo.toml" || e.path.ends_with("/Cargo.toml")
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        self.checked.set(None);
        let (mut out, mut manifests) = (Vec::new(), 0);
        for e in crate::scope(tree, self)? {
            let Some(c) = tree.content(e) else { continue };
            manifests += 1;
            out.extend(judge(&e.path, &String::from_utf8_lossy(c)));
        }
        if manifests == 0 {
            return Err(LintError::Refused(
                "no manifest could be read — nothing to lint".into(),
            ));
        }
        if out.is_empty() {
            self.checked.set(Some(manifests));
        }
        Ok(out)
    }

    fn checked(&self) -> Option<(usize, String)> {
        self.checked.get().map(|n| (n, "manifests".into()))
    }

    fn hint(&self) -> &'static str {
        "Put a dependency's feature on its normal entry, so the bins and the test build resolve the crate alike and compile it once."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(DevFeatureSplit::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL_TOKIO: &str = "[package]\nname = \"a\"\n\n[dependencies]\ntokio = { version = \"1\", features = [\"rt\", \"time\"] }\n\n";

    fn found(manifest: &str) -> Vec<String> {
        judge("a/Cargo.toml", manifest)
            .iter()
            .map(|f| f.to_string())
            .collect()
    }

    #[test_id(th69ni4)]
    #[test]
    fn the_real_tree_has_no_dev_dependency_that_widens_a_normal_one() {
        let manifest = testkit::manifest_dir();
        let root = manifest.parent().unwrap();
        let manifests = crate::testutil::files_under(root, "", |p| {
            p == "Cargo.toml" || p.ends_with("/Cargo.toml")
        });
        let tree = Tree::from_paths(root, manifests, std::iter::empty::<String>());
        assert!(
            tree.entry("spira-runtime/Cargo.toml").is_some(),
            "the walk must reach the crates for its silence to mean anything"
        );
        let found = DevFeatureSplit::default().check(&tree).unwrap();
        assert!(
            found.is_empty(),
            "{:?}",
            found.iter().map(|f| f.to_string()).collect::<Vec<_>>()
        );
    }

    #[test_id(tyr0v3n)]
    #[test]
    fn a_dev_entry_adding_a_feature_is_refused_at_its_line() {
        let got = found(&format!("{NORMAL_TOKIO}[dev-dependencies]\nother = \"1\"\ntokio = {{ version = \"1\", features = [\"test-util\"] }}\n"));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("dev-feature-split: a/Cargo.toml:9: "),
            "{got:?}"
        );
        assert!(
            got[0].contains("\"test-util\"")
                && got[0].ends_with("put the feature on the normal entry"),
            "{got:?}"
        );
    }

    #[test_id(tbmjpy0)]
    #[test]
    fn a_dev_entry_repeating_the_normal_entrys_features_passes() {
        let got = found(&format!("{NORMAL_TOKIO}[dev-dependencies]\ntokio = {{ version = \"1\", features = [\"time\"] }}\n"));
        assert_eq!(got, Vec::<String>::new());
    }

    #[test_id(tt03jts)]
    #[test]
    fn a_dev_only_crate_passes_whatever_it_enables() {
        let got = found(&format!("{NORMAL_TOKIO}[dev-dependencies]\nrustls = {{ version = \"1\", features = [\"ring\"] }}\n"));
        assert_eq!(got, Vec::<String>::new());
    }

    #[test_id(t23ze7t)]
    #[test]
    fn a_dev_entry_restoring_default_features_is_refused() {
        let off = NORMAL_TOKIO.replace(
            "version = \"1\",",
            "version = \"1\", default-features = false,",
        );
        let got = found(&format!("{off}[dev-dependencies]\ntokio = \"1\"\n"));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("default features"), "{got:?}");
        assert_eq!(found(&format!("{off}[dev-dependencies]\ntokio = {{ version = \"1\", default-features = false }}\n")), Vec::<String>::new());
    }

    #[test_id(tz0puci)]
    #[test]
    fn target_tables_are_judged_on_both_sides() {
        let m = "[target.'cfg(unix)'.dependencies]\nn = \"1\"\n\n[target.'cfg(target_os = \"linux\")'.dev-dependencies.n]\nversion = \"1\"\nfeatures = [\"x\"]\n";
        let got = found(m);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(
            got[0].starts_with("dev-feature-split: a/Cargo.toml:4: "),
            "{got:?}"
        );
    }

    #[test_id(tkzp1d1)]
    #[test]
    fn a_tree_with_no_manifest_refuses_rather_than_pass() {
        let tree = Tree::from_paths(
            std::path::Path::new("nowhere"),
            ["a/lib.rs"],
            std::iter::empty::<&str>(),
        );
        assert!(DevFeatureSplit::default().check(&tree).is_err());
    }
}
