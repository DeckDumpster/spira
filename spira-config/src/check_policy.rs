//! An operator-registered check policy: the gate checks a repository's candidates are judged by,
//! and the read-only fixtures they read, held in the operator's configuration and never in a
//! checkout. A repository with no policy is gated by its tree, as before.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::input_hash::sha256_hex;

pub const FIELD: &str = "check_policy";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckPolicy {
    #[serde(default)]
    pub check: Vec<Check>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixture: Vec<Fixture>,
}

/// One gate check: what a `[tier.<name>]` of a testenv declaration says about how it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub argv: Vec<String>,
    pub image: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    /// The fixtures this check reads, by name; each is mounted read-only into this check alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fixture {
    pub name: String,
    /// A file or a directory on the host.
    pub path: String,
    /// The SHA-256 digest of its content, as `check-policy digest` prints it.
    pub sha256: String,
}

/// The landing modes whose verdict is not what lands a change.
pub fn refused_mode(mode: &str) -> Option<&'static str> {
    match mode {
        "pr" => Some("the forge's CI decides what lands on a pr repository"),
        "queue.forge" => Some("the forge's CI decides what lands on a queue.forge repository"),
        "queue.local" => Some("a queue.local round admits items no gate has passed, so the gate alone would not bind what lands"),
        _ => None,
    }
}

pub fn refusal_for_mode(repo: &str, mode: &str) -> Option<String> {
    refused_mode(mode).map(|why| {
        format!(
            "repo.{repo}.{FIELD}: refused on a {mode} repository: {why}; remove it with `spira-config repo policy rm {repo}` first"
        )
    })
}

fn word(n: &str) -> bool {
    !n.is_empty()
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn is_digest(d: &str) -> bool {
    d.len() == 64 && d.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

impl Check {
    fn validate(&self, at: &str, fixtures: &BTreeSet<&str>) -> Result<(), String> {
        if self.argv.is_empty() {
            return Err(format!("{at}.argv: check {} has an empty argv", self.name));
        }
        if self.image.trim().is_empty() {
            return Err(format!(
                "{at}.image: check {} has an empty image",
                self.name
            ));
        }
        if self.needs.iter().any(|n| !word(n)) {
            return Err(format!("{at}.needs: must be plain words"));
        }
        if !self.needs.is_empty() && !self.fixtures.is_empty() {
            return Err(format!(
                "{at}.fixtures: check {} needs a round VM, which is given no host fixture",
                self.name
            ));
        }
        let mut seen = BTreeSet::new();
        for n in &self.fixtures {
            if !fixtures.contains(n.as_str()) {
                return Err(format!(
                    "{at}.fixtures: check {} names fixture {n:?}, which the policy does not declare",
                    self.name
                ));
            }
            if !seen.insert(n) {
                return Err(format!("{at}.fixtures: {n:?} is named twice"));
            }
        }
        Ok(())
    }
}

impl CheckPolicy {
    /// Parses a policy value of repository `repo`: an unknown field, a duplicate or undeclared
    /// name, an empty check list or `argv` and a malformed digest are each a refusal naming the
    /// repository and the field.
    pub fn from_value(repo: &str, value: toml::Value) -> Result<CheckPolicy, String> {
        let at = format!("repo.{repo}.{FIELD}");
        let p: CheckPolicy = serde_path_to_error::deserialize(value).map_err(|e| {
            let path = e.path().to_string();
            let path = if path == "." {
                String::new()
            } else {
                format!(".{path}")
            };
            format!("{at}{path}: {}", e.inner())
        })?;
        p.validate(repo)?;
        Ok(p)
    }

    /// Parses a policy as `repo policy set` takes it on stdin.
    pub fn parse(repo: &str, text: &str) -> Result<CheckPolicy, String> {
        let value: toml::Value = text
            .parse()
            .map_err(|e: toml::de::Error| format!("repo.{repo}.{FIELD}: {e}"))?;
        Self::from_value(repo, value)
    }

    fn validate(&self, repo: &str) -> Result<(), String> {
        let at = format!("repo.{repo}.{FIELD}");
        if self.check.is_empty() {
            return Err(format!(
                "{at}.check: a policy needs at least one gate check"
            ));
        }
        let fixtures = self.validate_fixtures(&at)?;
        let mut names = BTreeSet::new();
        for (i, c) in self.check.iter().enumerate() {
            if !word(&c.name) {
                return Err(format!(
                    "{at}.check[{i}].name: {:?} is not a plain word",
                    c.name
                ));
            }
            if !names.insert(c.name.as_str()) {
                return Err(format!(
                    "{at}.check[{i}].name: {:?} is declared twice",
                    c.name
                ));
            }
            c.validate(&format!("{at}.check[{i}]"), &fixtures)?;
        }
        Ok(())
    }

    fn validate_fixtures(&self, at: &str) -> Result<BTreeSet<&str>, String> {
        let mut fixtures = BTreeSet::new();
        for (i, f) in self.fixture.iter().enumerate() {
            if !word(&f.name) {
                return Err(format!(
                    "{at}.fixture[{i}].name: {:?} is not a plain word",
                    f.name
                ));
            }
            if !fixtures.insert(f.name.as_str()) {
                return Err(format!(
                    "{at}.fixture[{i}].name: {:?} is declared twice",
                    f.name
                ));
            }
            if !Path::new(&f.path).is_absolute() {
                return Err(format!(
                    "{at}.fixture[{i}].path: {:?} must be an absolute host path",
                    f.path
                ));
            }
            if !is_digest(&f.sha256) {
                return Err(format!(
                    "{at}.fixture[{i}].sha256: {:?} is not 64 lowercase hex digits; `spira-config repo policy digest <path>` prints one",
                    f.sha256
                ));
            }
        }
        Ok(fixtures)
    }

    pub fn check_named(&self, name: &str) -> Option<&Check> {
        self.check.iter().find(|c| c.name == name)
    }

    pub fn check_names(&self) -> Vec<String> {
        self.check.iter().map(|c| c.name.clone()).collect()
    }

    pub fn fixture_named(&self, name: &str) -> Option<&Fixture> {
        self.fixture.iter().find(|f| f.name == name)
    }

    /// The fixtures some check names, in name order.
    pub fn named_fixtures(&self) -> Vec<&Fixture> {
        let named: BTreeSet<&str> = self
            .check
            .iter()
            .flat_map(|c| c.fixtures.iter().map(String::as_str))
            .collect();
        let mut out: Vec<&Fixture> = self
            .fixture
            .iter()
            .filter(|f| named.contains(f.name.as_str()))
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Which policy a verdict was reached under: a digest over every gate check and the
    /// registered digests of the fixtures they name. A fixture's host path is not part of it.
    pub fn identity(&self) -> String {
        let mut checks: Vec<&Check> = self.check.iter().collect();
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        let fixtures: Vec<(&str, &str)> = self
            .named_fixtures()
            .into_iter()
            .map(|f| (f.name.as_str(), f.sha256.as_str()))
            .collect();
        let canonical = serde_json::json!({ "checks": checks, "fixtures": fixtures });
        sha256_hex(canonical.to_string().as_bytes())
    }

    /// The policy as the TOML `repo policy set` reads.
    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string(self).map_err(|e| e.to_string())
    }

    /// Each named fixture's digest as it is now on the host, against what is registered:
    /// `(name, digest)` for the certificate, or the first fixture that is missing, unreadable or
    /// of another digest.
    pub fn verify_fixtures(&self) -> Result<Vec<(String, String)>, String> {
        self.named_fixtures()
            .into_iter()
            .map(|f| match digest_path(Path::new(&f.path)) {
                Ok(d) if d == f.sha256 => Ok((f.name.clone(), d)),
                Ok(d) => Err(format!(
                    "fixture {}: registered digest {} but {} holds {d}",
                    f.name, f.sha256, f.path
                )),
                Err(e) => Err(format!(
                    "fixture {}: registered digest {}, but {} cannot be read: {e}",
                    f.name, f.sha256, f.path
                )),
            })
            .collect()
    }
}

/// The digest to register for a file or a directory: a file's is its content's SHA-256; a
/// directory's covers every relative path and every file's content, in path order. A symlink
/// is refused, since it would let the fixture change without its content changing.
pub fn digest_path(path: &Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err(format!("{} is a symlink", path.display()));
    }
    if meta.is_file() {
        return std::fs::read(path)
            .map(|b| sha256_hex(&b))
            .map_err(|e| format!("{}: {e}", path.display()));
    }
    if !meta.is_dir() {
        return Err(format!(
            "{} is neither a file nor a directory",
            path.display()
        ));
    }
    let mut lines = String::new();
    walk(path, Path::new(""), &mut lines)?;
    Ok(sha256_hex(lines.as_bytes()))
}

fn walk(root: &Path, rel: &Path, out: &mut String) -> Result<(), String> {
    let dir = root.join(rel);
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let rel = rel.join(e.file_name());
        let full = root.join(&rel);
        let meta =
            std::fs::symlink_metadata(&full).map_err(|e| format!("{}: {e}", full.display()))?;
        let shown = rel.to_string_lossy();
        if meta.file_type().is_symlink() {
            return Err(format!("{} is a symlink", full.display()));
        } else if meta.is_dir() {
            out.push_str(&format!("D {shown}\n"));
            walk(root, &rel, out)?;
        } else if meta.is_file() {
            let bytes = std::fs::read(&full).map_err(|e| format!("{}: {e}", full.display()))?;
            out.push_str(&format!("F {shown}\0{}\n", sha256_hex(&bytes)));
        } else {
            return Err(format!(
                "{} is neither a file nor a directory",
                full.display()
            ));
        }
    }
    Ok(())
}

/// The policy registered for `repo` in the document `spec` names, read without the rest of the
/// schema: a policy that cannot be read is an `Err` and never an absent one.
pub fn read_in(spec: &Path, repo: &str) -> Result<Option<CheckPolicy>, String> {
    let merged = crate::merge_layers(&spec.to_string_lossy())?;
    let Some(value) = merged
        .get("repo")
        .and_then(|r| r.get(repo))
        .and_then(|r| r.get(FIELD))
    else {
        return Ok(None);
    };
    CheckPolicy::from_value(repo, value.clone()).map(Some)
}

/// [`read_in`] over the configuration in force; no document is no policy.
pub fn read(repo: &str) -> Result<Option<CheckPolicy>, String> {
    match crate::discover(None) {
        None => Ok(None),
        Some(spec) => read_in(&spec, repo),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "[[check]]\nname = \"lint\"\nargv = [\"sh\", \"-c\", \"true\"]\nimage = \"img\"\nfixtures = [\"data\"]\n[[fixture]]\nname = \"data\"\npath = \"/data\"\nsha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n";

    #[test_id(tnc7ccj)]
    #[test]
    fn a_policy_names_the_repository_and_the_field_of_each_refusal() {
        for (text, field) in [
            (GOOD.replace("image = \"img\"\n", "image = \"img\"\nbogus = 1\n"), "bogus"),
            (format!("{GOOD}[[check]]\nname = \"lint\"\nargv = [\"x\"]\nimage = \"i\"\n"), "check[1].name"),
            (GOOD.replace("fixtures = [\"data\"]", "fixtures = [\"other\"]"), "check[0].fixtures"),
            ("[[fixture]]\nname = \"d\"\npath = \"/d\"\nsha256 = \"0000000000000000000000000000000000000000000000000000000000000000\"\n".to_string(), "check"),
            (GOOD.replace("[\"sh\", \"-c\", \"true\"]", "[]"), "check[0].argv"),
            (GOOD.replace("image = \"img\"", "image = \"img\"\nneeds = [\"podman\"]"), "check[0].fixtures"),
            (GOOD.replace("sha256 = \"0000", "sha256 = \"ZZ"), "fixture[0].sha256"),
            (format!("{GOOD}[[fixture]]\nname = \"data\"\npath = \"/d\"\nsha256 = \"{}\"\n", "0".repeat(64)), "fixture[1].name"),
        ] {
            let e = CheckPolicy::parse("r", &text).unwrap_err();
            assert!(e.contains("repo.r.check_policy") && e.contains(field), "{field}: {e}");
        }
        CheckPolicy::parse("r", GOOD).unwrap();
    }

    #[test_id(t6i356r)]
    #[test]
    fn the_identity_moves_with_a_check_or_a_named_fixture_digest_and_not_with_a_path() {
        let base = CheckPolicy::parse("r", GOOD).unwrap();
        let mut argv = base.clone();
        argv.check[0].argv.push("x".into());
        let mut digest = base.clone();
        digest.fixture[0].sha256 = "1".repeat(64);
        let mut moved = base.clone();
        moved.fixture[0].path = "elsewhere".into();
        assert_ne!(base.identity(), argv.identity());
        assert_ne!(base.identity(), digest.identity());
        assert_eq!(base.identity(), moved.identity());
    }

    #[test_id(tw1hboa)]
    #[test]
    fn a_directory_digest_covers_names_and_contents() {
        let t = testkit::TempDir::new("policy-digest");
        std::fs::write(t.path().join("a"), "one").unwrap();
        let first = digest_path(t.path()).unwrap();
        std::fs::write(t.path().join("a"), "two").unwrap();
        let second = digest_path(t.path()).unwrap();
        std::fs::rename(t.path().join("a"), t.path().join("b")).unwrap();
        let third = digest_path(t.path()).unwrap();
        assert!(first != second && second != third);
        assert_eq!(
            digest_path(&t.path().join("b")).unwrap(),
            sha256_hex(b"two")
        );
    }

    #[test_id(tg252gn)]
    #[test]
    fn a_pr_or_queue_repository_refuses_a_policy_and_names_the_way_out() {
        for m in ["pr", "queue.forge", "queue.local"] {
            assert!(refusal_for_mode("r", m)
                .unwrap()
                .contains("repo policy rm r"));
        }
        assert!(refusal_for_mode("r", "push").is_none() && refusal_for_mode("r", "hold").is_none());
    }
}
