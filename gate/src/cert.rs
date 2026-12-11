//! The tree certificate (queue/DESIGN.md §8 D12, DESIGN.md "Decisions"): the durable record
//! that something judged a repository's tree fit to land. The gate writes `PASS`/`gate`,
//! batcher-cut writes `GREEN`/`round`, and `queue land-local` refuses any head whose tree has
//! neither.
//!
//! `${SPIRA_VERDICTS:-$SPIRA_RUN/verdicts}/trees/<repo>/<tree>`, key=value lines. It is matched
//! by `(repo, tree)` alone: the recorded `harness=` is for the reader, never for the match, so a
//! newer gate binary never unsays an older PASS of the same content.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Who certified the tree, and the only verdict that source may record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The per-branch gate: `verdict=PASS`.
    Gate,
    /// A round's full corpus on this exact tree: `verdict=GREEN`.
    Round,
    /// The repository's lint set on the host, for a tree whose whole diff is declared text:
    /// `verdict=LINT`. Nothing compiled changed, so no VM has anything to certify.
    LintOnly,
}

impl Source {
    pub fn word(self) -> &'static str {
        match self {
            Source::Gate => "gate",
            Source::Round => "round",
            Source::LintOnly => "lint-only",
        }
    }
    /// The verdict word this source certifies with.
    pub fn verdict(self) -> &'static str {
        match self {
            Source::Gate => "PASS",
            Source::Round => "GREEN",
            Source::LintOnly => "LINT",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cert {
    pub source: Source,
    pub tree: String,
    pub repo: String,
    /// The commit judged (the gate revision, or the round head).
    pub rev: String,
    /// The branch (gate) or round branch/head label.
    pub branch: String,
    pub by: String,
    pub when: String,
    pub at: u64,
    /// sha256 of the gate's harness (gate.sh, exclude.sh, the skew binary, the gate binary); `-` for a round.
    pub harness: String,
    pub suites: String,
    /// The identity of the check policy the verdict was reached under; `-` when the tree owned its gate.
    pub policy: String,
    /// Each registered fixture a check read, with the digest it matched.
    pub fixtures: Vec<(String, String)>,
}

impl Cert {
    /// The certificate of a declared-text tip: its lint passed on it and no gate or round ran.
    pub fn lint_only(repo: &str, tree: String, tip: &str, bead: &str, by: String, at: u64) -> Cert {
        Cert {
            source: Source::LintOnly,
            tree,
            repo: repo.into(),
            rev: tip.into(),
            branch: format!("spira/{bead}"),
            by,
            when: at.to_string(),
            at,
            harness: "-".into(),
            suites: "lint".into(),
            policy: "-".into(),
            fixtures: vec![],
        }
    }
}

/// `${SPIRA_VERDICTS:-<run>/verdicts}` — the gate's own resolution of the verdict directory.
pub fn verdicts_dir(spira_verdicts: Option<&str>, run: &Path) -> PathBuf {
    match spira_verdicts.filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => run.join("verdicts"),
    }
}

/// A git object id: 40 or 64 lowercase hex characters. Anything else never becomes a path.
pub fn is_object_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A repository name safe as one path component.
pub fn is_repo_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

/// `<verdicts>/trees/<repo>/<tree>`; None when either would not be one safe path component.
pub fn path(verdicts: &Path, repo: &str, tree: &str) -> Option<PathBuf> {
    (is_repo_name(repo) && is_object_id(tree)).then(|| verdicts.join("trees").join(repo).join(tree))
}

fn one_line(s: &str) -> String {
    let l = s.lines().next().unwrap_or("").trim();
    if l.is_empty() {
        "-".into()
    } else {
        l.to_string()
    }
}

pub fn render(c: &Cert) -> String {
    let mut text = format!(
        "verdict={}\nsource={}\ntree={}\nrepo={}\nrev={}\nbranch={}\nby={}\nwhen={}\nat={}\nharness={}\nsuites={}\n",
        c.source.verdict(),
        c.source.word(),
        c.tree,
        c.repo,
        one_line(&c.rev),
        one_line(&c.branch),
        one_line(&c.by),
        one_line(&c.when),
        c.at,
        one_line(&c.harness),
        one_line(&c.suites),
    );
    if c.policy != "-" {
        text.push_str(&format!("policy={}\n", one_line(&c.policy)));
        for (name, digest) in &c.fixtures {
            text.push_str(&format!(
                "fixture={} {}\n",
                one_line(name),
                one_line(digest)
            ));
        }
    }
    text
}

/// Parse a certificate. None unless `verdict=` and `source=` are a matched pair (PASS/gate,
/// GREEN/round or LINT/lint-only) and `tree=`/`repo=` are present.
pub fn parse(text: &str) -> Option<Cert> {
    let get = |k: &str| {
        text.lines()
            .filter_map(|l| {
                l.split_once('=')
                    .filter(|(kk, _)| *kk == k)
                    .map(|(_, v)| v.to_string())
            })
            .next_back()
    };
    let source = match (get("verdict")?.as_str(), get("source")?.as_str()) {
        ("PASS", "gate") => Source::Gate,
        ("GREEN", "round") => Source::Round,
        ("LINT", "lint-only") => Source::LintOnly,
        _ => return None,
    };
    let tree = get("tree").filter(|t| !t.is_empty())?;
    let repo = get("repo").filter(|r| !r.is_empty())?;
    let or = |k: &str| get(k).unwrap_or_else(|| "-".into());
    Some(Cert {
        source,
        tree,
        repo,
        rev: or("rev"),
        branch: or("branch"),
        by: or("by"),
        when: or("when"),
        at: get("at").and_then(|a| a.parse().ok()).unwrap_or(0),
        harness: or("harness"),
        suites: or("suites"),
        policy: or("policy"),
        fixtures: text
            .lines()
            .filter_map(|l| l.strip_prefix("fixture="))
            .filter_map(|f| f.split_once(' '))
            .map(|(n, d)| (n.to_string(), d.to_string()))
            .collect(),
    })
}

/// Why a round certificate is not a pass of the round checks of `policy` in force, naming what
/// changed; `None` when it is one.
pub fn round_evidence_gap(
    policy: &spira_config::check_policy::CheckPolicy,
    cert: &Cert,
) -> Option<String> {
    let now = policy.round_identity();
    let ran: Vec<&str> = cert.suites.split(',').collect();
    let moved = policy
        .round_check_record()
        .into_iter()
        .find(|r| !ran.contains(&r.as_str()));
    if cert.policy == now && moved.is_none() {
        return None;
    }
    let what = if cert.policy == "-" {
        "it records no pass of registered round checks (it was earned by the tree's own CI entry or by an attestation)".to_string()
    } else if let Some(f) = policy.round_named_fixtures().into_iter().find(|f| {
        cert.fixtures
            .iter()
            .any(|(n, d)| *n == f.name && *d != f.sha256)
    }) {
        format!(
            "fixture {} was passed at another digest than the {} registered now",
            f.name, f.sha256
        )
    } else if let Some(r) = moved {
        format!(
            "round check {} is not the one the pass ran",
            r.split('@').next().unwrap_or(&r)
        )
    } else {
        format!(
            "the registered round checks or their fixtures changed (the pass was earned under {}, {now} is in force)",
            cert.policy
        )
    };
    Some(format!(
        "{what}; run `queue round certify <batch>` to run the current round checks on the round"
    ))
}

/// Whether `text` certifies exactly `(repo, tree)`. The harness hash is never compared.
pub fn certifies(text: &str, repo: &str, tree: &str) -> Option<Cert> {
    parse(text).filter(|c| c.tree == tree && c.repo == repo)
}

/// Write the certificate atomically (temp + rename), creating its directory.
pub fn write(verdicts: &Path, c: &Cert) -> io::Result<PathBuf> {
    let p = path(verdicts, &c.repo, &c.tree).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a certifiable (repo, tree): ({}, {})", c.repo, c.tree),
        )
    })?;
    let dir = p.parent().unwrap_or(verdicts);
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{}.{}", c.tree, std::process::id()));
    fs::write(&tmp, render(c))?;
    fs::rename(&tmp, &p).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test_id(tkgrmgb)]
    #[test]
    fn hostile_names_never_become_paths() {
        let v = Path::new("v");
        assert!(path(v, "../x", T).is_none());
        assert!(path(v, "spira", "../../etc").is_none());
        assert!(path(v, "spira", "HEAD").is_none());
        assert_eq!(
            path(v, "spira", T),
            Some(PathBuf::from(format!("v/trees/spira/{T}")))
        );
    }

    #[test_id(t854o73)]
    #[test]
    fn a_lint_only_certificate_round_trips_and_is_not_a_round_green() {
        let c = Cert {
            source: Source::LintOnly,
            tree: T.into(),
            repo: "spira".into(),
            rev: "r".into(),
            branch: "spira/x".into(),
            by: "queue".into(),
            when: "w".into(),
            at: 3,
            harness: "-".into(),
            suites: "lint".into(),
            policy: "-".into(),
            fixtures: vec![],
        };
        let text = render(&c);
        assert!(text.contains("verdict=LINT\nsource=lint-only\n"));
        assert_eq!(certifies(&text, "spira", T), Some(c));
        assert!(parse(&text.replace("verdict=LINT", "verdict=GREEN")).is_none());
    }

    #[test_id(t591z66)]
    #[test]
    fn the_verdicts_dir_follows_the_gate() {
        assert_eq!(
            verdicts_dir(None, Path::new("r")),
            PathBuf::from("r/verdicts")
        );
        assert_eq!(
            verdicts_dir(Some(""), Path::new("r")),
            PathBuf::from("r/verdicts")
        );
        assert_eq!(verdicts_dir(Some("v"), Path::new("r")), PathBuf::from("v"));
    }
}
