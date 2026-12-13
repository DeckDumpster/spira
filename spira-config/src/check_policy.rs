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
    /// The isolation every gate and round check of the policy runs under; absent, they run as a tree's tiers do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Isolation>,
    /// `false`: a queue.local repository lands no change by lint, a text-only one included; absent, `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_lands_by_lint: Option<bool>,
    #[serde(default)]
    pub check: Vec<Check>,
    /// The checks a round of the repository runs on its head; a `queue.local` policy has them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub round_check: Vec<Check>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixture: Vec<Fixture>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Isolation {
    /// A rootless container with no network, no capabilities, a private checkout and the
    /// check's own fixtures, on an image already on the host under its pinned digest.
    #[serde(rename = "offline")]
    Offline,
}

/// What the offline profile adds to a container's creation, on either backend.
pub const OFFLINE_FLAGS: [&str; 6] = [
    "--network",
    "none",
    "--cap-drop",
    "ALL",
    "--security-opt",
    "no-new-privileges",
];
/// Keeps an offline run from pulling an absent image.
pub const NEVER_PULL: &str = "--pull=never";
/// Podman otherwise hands the host's proxy variables in; Docker has no such flag.
pub const PODMAN_NO_PROXY: &str = "--http-proxy=false";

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

/// Why `policy` may not stand on a repository of landing mode `mode`, or `None`.
pub fn refusal(repo: &str, mode: &str, policy: &CheckPolicy) -> Option<String> {
    let at = format!("repo.{repo}.{FIELD}");
    let why = match mode {
        "pr" => "the forge's CI decides what lands on a pr repository",
        "queue.forge" => "the forge's CI decides what lands on a queue.forge repository",
        "queue.local" if policy.check.is_empty() || policy.round_check.is_empty() => {
            return Some(format!(
                "{at}: a queue.local policy needs both gate checks (`[[check]]`) and round checks (`[[round_check]]`): the gate judges each candidate and the round certifies what lands"
            ))
        }
        "queue.local" => return None,
        _ if !policy.round_check.is_empty() => {
            return Some(format!(
                "{at}.round_check: refused on a {mode} repository: only a queue.local round runs round checks; remove them, or change the repository's mode first"
            ))
        }
        _ => return None,
    };
    Some(format!(
        "{at}: refused on a {mode} repository: {why}; remove it with `spira-config repo policy rm {repo}` first"
    ))
}

fn word(n: &str) -> bool {
    !n.is_empty()
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn is_digest(d: &str) -> bool {
    d.len() == 64 && d.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn is_digest_pinned(image: &str) -> bool {
    image
        .split_once("@sha256:")
        .is_some_and(|(r, d)| !r.is_empty() && is_digest(d))
}

impl Check {
    /// The digest of this check's whole definition, as a round certificate records it.
    pub fn digest(&self) -> String {
        sha256_hex(serde_json::json!(self).to_string().as_bytes())
    }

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
        if self.isolation.is_some() {
            self.validate_isolation(&at)?;
        }
        let fixtures = self.validate_fixtures(&at)?;
        for (field, list) in [("check", &self.check), ("round_check", &self.round_check)] {
            let mut names = BTreeSet::new();
            for (i, c) in list.iter().enumerate() {
                if !word(&c.name) {
                    return Err(format!(
                        "{at}.{field}[{i}].name: {:?} is not a plain word",
                        c.name
                    ));
                }
                if !names.insert(c.name.as_str()) {
                    return Err(format!(
                        "{at}.{field}[{i}].name: {:?} is declared twice",
                        c.name
                    ));
                }
                c.validate(&format!("{at}.{field}[{i}]"), &fixtures)?;
            }
        }
        for (i, r) in self.round_check.iter().enumerate() {
            if let Some(g) = self.check_named(&r.name).filter(|g| *g != r) {
                return Err(format!(
                    "{at}.round_check[{i}].name: {:?} is also a gate check, with another definition ({}); one name is one check",
                    r.name,
                    if g.argv != r.argv { "argv" } else { "other fields" }
                ));
            }
        }
        Ok(())
    }

    /// What the offline profile cannot hold, refused before the policy can stand.
    fn validate_isolation(&self, at: &str) -> Result<(), String> {
        for (field, list) in [("check", &self.check), ("round_check", &self.round_check)] {
            for (i, c) in list.iter().enumerate() {
                if !is_digest_pinned(&c.image) {
                    return Err(format!(
                        "{at}.{field}[{i}].image: {:?} is not pinned by digest (`<ref>@sha256:<64 lowercase hex>`), which the offline isolation profile requires",
                        c.image
                    ));
                }
                if !c.needs.is_empty() {
                    return Err(format!(
                        "{at}.{field}[{i}].needs: check {} runs outside a container, which the offline isolation profile cannot isolate",
                        c.name
                    ));
                }
            }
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

    pub fn text_lands_by_lint(&self) -> bool {
        self.text_lands_by_lint.unwrap_or(true)
    }

    pub fn check_named(&self, name: &str) -> Option<&Check> {
        self.check.iter().find(|c| c.name == name)
    }

    pub fn check_names(&self) -> Vec<String> {
        self.check.iter().map(|c| c.name.clone()).collect()
    }

    /// Whether the round checks, not the tree or an attestation, certify this repository's rounds.
    pub fn governs_rounds(&self) -> bool {
        !self.round_check.is_empty()
    }

    pub fn round_check_named(&self, name: &str) -> Option<&Check> {
        self.round_check.iter().find(|c| c.name == name)
    }

    /// What a round certificate records of the checks that ran: `name@<digest>` for each.
    pub fn round_check_record(&self) -> Vec<String> {
        let mut r: Vec<String> = self
            .round_check
            .iter()
            .map(|c| format!("{}@{}", c.name, c.digest()))
            .collect();
        r.sort();
        r
    }

    pub fn round_check_names(&self) -> Vec<String> {
        self.round_check.iter().map(|c| c.name.clone()).collect()
    }

    pub fn fixture_named(&self, name: &str) -> Option<&Fixture> {
        self.fixture.iter().find(|f| f.name == name)
    }

    /// The fixtures some gate check names, in name order.
    pub fn named_fixtures(&self) -> Vec<&Fixture> {
        self.fixtures_of(&self.check)
    }

    /// The fixtures some round check names, in name order.
    pub fn round_named_fixtures(&self) -> Vec<&Fixture> {
        self.fixtures_of(&self.round_check)
    }

    fn fixtures_of(&self, checks: &[Check]) -> Vec<&Fixture> {
        let named: BTreeSet<&str> = checks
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

    /// Which policy a verdict was reached under: a digest over the isolation profile, every gate
    /// check and the registered digests of the fixtures they name. A fixture's host path is not part of it.
    pub fn identity(&self) -> String {
        self.digest_of(&self.check, self.named_fixtures())
    }

    /// Which round checks a round pass was earned under: a digest over every round check and the
    /// registered digests of the fixtures they name, so a change to the gate checks alone leaves it.
    pub fn round_identity(&self) -> String {
        self.digest_of(&self.round_check, self.round_named_fixtures())
    }

    fn digest_of(&self, list: &[Check], named: Vec<&Fixture>) -> String {
        let mut checks: Vec<&Check> = list.iter().collect();
        checks.sort_by(|a, b| a.name.cmp(&b.name));
        let fixtures: Vec<(&str, &str)> = named
            .into_iter()
            .map(|f| (f.name.as_str(), f.sha256.as_str()))
            .collect();
        let mut canonical = serde_json::json!({ "checks": checks, "fixtures": fixtures });
        // Absent adds nothing, so evidence recorded without a profile stays valid.
        if let Some(isolation) = self.isolation {
            canonical["isolation"] = serde_json::json!(isolation);
        }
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
        Self::verify(self.named_fixtures())
    }

    /// [`verify_fixtures`](Self::verify_fixtures) for the fixtures the round checks name.
    pub fn verify_round_fixtures(&self) -> Result<Vec<(String, String)>, String> {
        Self::verify(self.round_named_fixtures())
    }

    fn verify(named: Vec<&Fixture>) -> Result<Vec<(String, String)>, String> {
        named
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

/// The variable that tells a check where its fixture is mounted.
pub fn fixture_env(name: &str) -> String {
    let word: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("SPIRA_FIXTURE_{word}")
}

/// What one round pass runs: the round checks and the fixtures they name, as the queue hands
/// them to `round-vm run --policy-run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundRun {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<Isolation>,
    pub checks: Vec<Check>,
    pub fixtures: Vec<Fixture>,
}

/// In a pass's results: why a check was not run for a fixture that is absent or changed.
pub const FIXTURES_REFUSED: &str = "fixtures.refused";

/// In a pass's results: why the offline isolation profile ran no check where the pass ran.
pub const ISOLATION_REFUSED: &str = "isolation.refused";

impl RoundRun {
    /// Each check's own result, `<status> <secs> <rc>` with status `ok`, `red` or `fault`, in
    /// the results directory of the pass.
    pub fn result_file(check: &str) -> String {
        format!("check.{check}.result")
    }

    /// Each check's own output beside its result.
    pub fn output_file(check: &str) -> String {
        format!("check.{check}.out")
    }
}

impl CheckPolicy {
    /// The pass the round checks make: each round check, and the fixtures they name.
    pub fn round_run(&self) -> RoundRun {
        RoundRun {
            isolation: self.isolation,
            checks: self.round_check.clone(),
            fixtures: self.round_named_fixtures().into_iter().cloned().collect(),
        }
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
    of(&crate::merge_layers(&spec.to_string_lossy())?, repo)
}

/// Every image a `check` or `round_check` of an `offline` policy names, over all registered
/// repositories. One unreadable policy is an `Err`: a partial answer would read as "unused".
pub fn offline_images_in(spec: &Path) -> Result<BTreeSet<String>, String> {
    let merged = crate::merge_layers(&spec.to_string_lossy())?;
    let mut images = BTreeSet::new();
    let repos = merged.get("repo").and_then(|r| r.as_table());
    for name in repos.into_iter().flat_map(|r| r.keys()) {
        if let Some(p) = of(&merged, name)?.filter(|p| p.isolation == Some(Isolation::Offline)) {
            images.extend(p.check.into_iter().chain(p.round_check).map(|c| c.image));
        }
    }
    Ok(images)
}

fn of(
    merged: &toml::map::Map<String, toml::Value>,
    repo: &str,
) -> Result<Option<CheckPolicy>, String> {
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
    fn a_pr_or_forge_repository_refuses_a_policy_and_names_the_way_out() {
        let p = CheckPolicy::parse("r", GOOD).unwrap();
        for m in ["pr", "queue.forge"] {
            assert!(refusal("r", m, &p).unwrap().contains("repo policy rm r"));
        }
        assert!(refusal("r", "push", &p).is_none() && refusal("r", "hold", &p).is_none());
    }

    const WITH_ROUND: &str = "[[round_check]]\nname = \"full\"\nargv = [\"make\", \"all\"]\nimage = \"img\"\nfixtures = [\"data\"]\n";

    const DIGEST_PINNED: &str =
        "img@sha256:1111111111111111111111111111111111111111111111111111111111111111";

    fn offline() -> String {
        format!(
            "isolation = \"offline\"\n{}",
            GOOD.replace("image = \"img\"", &format!("image = \"{DIGEST_PINNED}\""))
        )
    }

    #[test_id(tp211oy)]
    #[test]
    fn an_offline_profile_parses_and_round_trips() {
        let p = CheckPolicy::parse("r", &offline()).unwrap();
        let text = p.to_toml().unwrap();
        assert!(text.contains("isolation = \"offline\""), "{text}");
        assert_eq!(CheckPolicy::parse("r", &text).unwrap(), p);
    }

    #[test_id(twgujk0)]
    #[test]
    fn a_profiled_policy_refuses_what_it_cannot_isolate_at_the_field() {
        let pinned = offline();
        let at_tag = pinned.replace(DIGEST_PINNED, "img:latest");
        let short = pinned.replace(DIGEST_PINNED, "img@sha256:1111");
        let upper = pinned.replace(DIGEST_PINNED, &format!("img@sha256:{}", "A".repeat(64)));
        let nameless = pinned.replace(DIGEST_PINNED, &format!("@sha256:{}", "1".repeat(64)));
        let needs = pinned.replace("fixtures = [\"data\"]", "needs = [\"podman\"]");
        let round = format!(
            "{pinned}[[round_check]]\nname = \"full\"\nargv = [\"x\"]\nimage = \"img:latest\"\n"
        );
        let round_needs = format!("{pinned}[[round_check]]\nname = \"full\"\nargv = [\"x\"]\nimage = \"{DIGEST_PINNED}\"\nneeds = [\"podman\"]\n");
        let unknown = pinned.replace("\"offline\"", "\"airgap\"");
        for (text, field, why) in [
            (at_tag, "check[0].image", "digest"),
            (short, "check[0].image", "digest"),
            (upper, "check[0].image", "digest"),
            (nameless, "check[0].image", "digest"),
            (needs, "check[0].needs", "outside a container"),
            (round, "round_check[0].image", "digest"),
            (round_needs, "round_check[0].needs", "outside a container"),
            (unknown, "isolation", "offline"),
        ] {
            let e = CheckPolicy::parse("r", &text).unwrap_err();
            assert!(
                e.contains(&format!("repo.r.check_policy.{field}")) && e.contains(why),
                "{field}: {e}"
            );
        }
    }

    #[test_id(thsjelc)]
    #[test]
    fn the_profile_is_part_of_the_identity_and_its_absence_changes_nothing() {
        let plain = CheckPolicy::parse("r", GOOD).unwrap();
        assert_eq!(
            plain.identity(),
            "285feb04342b5feb199d3267f18faae0e2423a0488aac786a1da51666a9d9b3f"
        );
        let both = CheckPolicy::parse("r", &format!("{GOOD}{WITH_ROUND}")).unwrap();
        assert_eq!(
            both.round_identity(),
            "053430879fe7fda3606b8210f2d7db166e875949022f3ef39ff89a273ca9c12c"
        );
        let profiled = CheckPolicy::parse("r", &offline()).unwrap();
        let pinned =
            CheckPolicy::parse("r", &offline().replace("isolation = \"offline\"\n", "")).unwrap();
        assert_ne!(pinned.identity(), profiled.identity());
        let round = format!(
            "{}[[round_check]]\nname = \"full\"\nargv = [\"x\"]\nimage = \"{DIGEST_PINNED}\"\n",
            offline()
        );
        let profiled_round = CheckPolicy::parse("r", &round).unwrap();
        let unprofiled_round =
            CheckPolicy::parse("r", &round.replace("isolation = \"offline\"\n", "")).unwrap();
        assert_ne!(
            unprofiled_round.round_identity(),
            profiled_round.round_identity()
        );
    }

    #[test_id(tdp4d6k)]
    #[test]
    fn a_text_lands_by_lint_opt_out_round_trips_and_absent_means_it_lands() {
        let text = format!("text_lands_by_lint = false\n{GOOD}{WITH_ROUND}");
        let off = CheckPolicy::parse("r", &text).unwrap();
        assert!(!off.text_lands_by_lint());
        let shown = off.to_toml().unwrap();
        assert!(shown.contains("text_lands_by_lint = false"), "{shown}");
        assert_eq!(CheckPolicy::parse("r", &shown).unwrap(), off);
        let plain = CheckPolicy::parse("r", &format!("{GOOD}{WITH_ROUND}")).unwrap();
        assert!(plain.text_lands_by_lint());
        assert!(!plain.to_toml().unwrap().contains("text_lands_by_lint"));
        assert_eq!(off.identity(), plain.identity());
        assert_eq!(off.round_identity(), plain.round_identity());
    }

    #[test_id(t3db5c3)]
    #[test]
    fn a_profiled_queue_local_policy_with_round_checks_stands_and_hands_the_profile_to_the_round() {
        let p = CheckPolicy::parse(
            "r",
            &format!(
                "{}[[round_check]]\nname = \"full\"\nargv = [\"x\"]\nimage = \"{DIGEST_PINNED}\"\n",
                offline()
            ),
        )
        .unwrap();
        assert!(refusal("r", "queue.local", &p).is_none());
        let sent = serde_json::to_string(&p.round_run()).unwrap();
        let got: RoundRun = serde_json::from_str(&sent).unwrap();
        assert_eq!(got.isolation, Some(Isolation::Offline));
    }

    #[test_id(tx5qoiu)]
    #[test]
    fn a_queue_local_policy_needs_both_lists_and_only_it_takes_round_checks() {
        let gate_only = CheckPolicy::parse("r", GOOD).unwrap();
        let both = CheckPolicy::parse("r", &format!("{GOOD}{WITH_ROUND}")).unwrap();
        let e = refusal("r", "queue.local", &gate_only).unwrap();
        assert!(e.contains("round_check"), "{e}");
        let round_only = CheckPolicy {
            check: vec![],
            ..both.clone()
        };
        assert!(refusal("r", "queue.local", &round_only).is_some());
        assert!(refusal("r", "queue.local", &both).is_none());
        let e = refusal("r", "push", &both).unwrap();
        assert!(e.contains("round_check") && e.contains("push"), "{e}");
        assert!(refusal("r", "pr", &both)
            .unwrap()
            .contains("repo policy rm r"));
    }

    #[test_id(tc71qc4)]
    #[test]
    fn the_round_identity_moves_with_round_checks_and_their_fixtures_not_the_gate_checks() {
        let base = CheckPolicy::parse("r", &format!("{GOOD}{WITH_ROUND}")).unwrap();
        let mut gate = base.clone();
        gate.check[0].argv.push("x".into());
        let mut round = base.clone();
        round.round_check[0].argv.push("x".into());
        let mut digest = base.clone();
        digest.fixture[0].sha256 = "1".repeat(64);
        assert_eq!(base.round_identity(), gate.round_identity());
        assert_ne!(base.round_identity(), round.round_identity());
        assert_ne!(base.round_identity(), digest.round_identity());
        assert_ne!(base.identity(), gate.identity());
        assert_eq!(base.identity(), round.identity());
    }

    #[test_id(tk9c2c1)]
    #[test]
    fn a_name_in_both_lists_is_one_check() {
        let same = GOOD.replace("[[fixture]]", "[[round_check]]\nname = \"lint\"\nargv = [\"sh\", \"-c\", \"true\"]\nimage = \"img\"\nfixtures = [\"data\"]\n[[fixture]]");
        CheckPolicy::parse("r", &same).unwrap();
        let other = same.replace(
            "round_check]]\nname = \"lint\"\nargv = [\"sh\", \"-c\", \"true\"]",
            "round_check]]\nname = \"lint\"\nargv = [\"sh\"]",
        );
        let e = CheckPolicy::parse("r", &other).unwrap_err();
        assert!(e.contains("round_check[0].name"), "{e}");
    }
}
