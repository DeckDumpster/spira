//! The workspace's crate graph, read from its manifests, and the packages a change can break
//! the compile of.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// One workspace member's manifest; `deps` and `dev_deps` are member directories.
#[derive(Debug, Default)]
pub struct Krate {
    pub dir: String,
    pub name: String,
    pub bins: BTreeSet<String>,
    pub deps: Vec<String>,
    pub dev_deps: Vec<String>,
}

fn quoted(s: &str) -> Vec<String> {
    s.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

fn members(root: &str) -> Vec<String> {
    let Some(i) = root.find("members") else {
        return vec![];
    };
    let rest = &root[i..];
    let Some(open) = rest.find('[') else {
        return vec![];
    };
    let Some(close) = rest[open..].find(']') else {
        return vec![];
    };
    let body: String = rest[open..open + close]
        .lines()
        .map(|l| l.split('#').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    quoted(&body)
}

fn normalize(base: &str, rel: &str) -> String {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn parse_crate(root: &Path, dir: &str) -> Result<Krate, String> {
    let path = root.join(dir).join("Cargo.toml");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read workspace member {}: {e}", path.display()))?;
    let mut k = Krate {
        dir: dir.to_string(),
        ..Krate::default()
    };
    let mut section = String::new();
    for raw in text.lines() {
        let l = raw.trim();
        if l.starts_with('[') {
            section = l.to_string();
            continue;
        }
        let key = l.split('=').next().unwrap_or("").trim();
        if section == "[package]" && key == "name" {
            k.name = quoted(l).into_iter().next().unwrap_or_default();
        } else if section == "[[bin]]" && key == "name" {
            k.bins.extend(quoted(l).into_iter().next());
        } else if section == "[dependencies]"
            || section == "[build-dependencies]"
            || section == "[dev-dependencies]"
        {
            if let Some(p) = l.find("path") {
                if let Some(rel) = quoted(&l[p..]).into_iter().next() {
                    let into = if section == "[dev-dependencies]" {
                        &mut k.dev_deps
                    } else {
                        &mut k.deps
                    };
                    into.push(normalize(dir, &rel));
                }
            }
        }
    }
    if k.name.is_empty() {
        return Err(format!("{} has no [package] name", path.display()));
    }
    if root.join(dir).join("src/main.rs").is_file() {
        k.bins.insert(k.name.clone());
    }
    if let Ok(rd) = std::fs::read_dir(root.join(dir).join("src/bin")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(stem) = n.strip_suffix(".rs") {
                k.bins.insert(stem.to_string());
            }
        }
    }
    Ok(k)
}

/// Every member of the workspace at `root`; `None` when there is no workspace manifest. A
/// member that cannot be read is a refusal, never a smaller graph.
pub fn load_workspace(root: &Path) -> Result<Option<Vec<Krate>>, String> {
    let Ok(text) = std::fs::read_to_string(root.join("Cargo.toml")) else {
        return Ok(None);
    };
    members(&text)
        .iter()
        .map(|m| parse_crate(root, m))
        .collect::<Result<_, _>>()
        .map(Some)
}

/// `dir` and the directory of every crate that depends on it, transitively.
pub fn dependents_of<'a>(crates: &'a [Krate], dir: &'a str, with_dev: bool) -> BTreeSet<&'a str> {
    let mut seen: BTreeSet<&str> = BTreeSet::from([dir]);
    let mut todo = vec![dir];
    while let Some(d) = todo.pop() {
        for u in crates.iter().filter(|u| {
            u.deps
                .iter()
                .chain(u.dev_deps.iter().filter(|_| with_dev))
                .any(|x| x == d)
        }) {
            if seen.insert(u.dir.as_str()) {
                todo.push(u.dir.as_str());
            }
        }
    }
    seen
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reach {
    /// Crate directory → the packages a change to it can break the compile of: its own and
    /// every workspace package that depends on it, transitively (dev-dependencies included —
    /// a check builds tests too).
    dependents: BTreeMap<String, Vec<String>>,
}

impl Reach {
    /// [`load_workspace`]'s graph.
    pub fn load(root: &Path) -> Result<Option<Reach>, String> {
        let Some(crates) = load_workspace(root)? else {
            return Ok(None);
        };
        let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for k in &crates {
            let seen = dependents_of(&crates, &k.dir, true);
            let names: BTreeSet<String> = crates
                .iter()
                .filter(|c| seen.contains(c.dir.as_str()))
                .map(|c| c.name.clone())
                .collect();
            dependents.insert(k.dir.clone(), names.into_iter().collect());
        }
        Ok(Some(Reach { dependents }))
    }

    /// The packages `cargo check -p` must cover for a change to `paths` (over-broad-scopes #7,
    /// sp-ipwlic): each changed crate and every workspace package depending on it. `None` when
    /// a path can change how the whole workspace builds — a manifest, the lockfile, the
    /// toolchain pin, the Makefile, `.cargo/`, or a `src/` outside every crate — so the caller
    /// checks the workspace.
    pub fn check_closure<'a>(
        &self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Option<Vec<String>> {
        let mut out: BTreeSet<String> = BTreeSet::new();
        for p in paths {
            let base = p.rsplit('/').next().unwrap_or(p);
            if matches!(
                base,
                "Cargo.toml"
                    | "Cargo.lock"
                    | "rust-toolchain"
                    | "rust-toolchain.toml"
                    | "Makefile"
                    | "build.rs"
            ) || p.starts_with(".cargo/")
            {
                return None;
            }
            let owner = self
                .dependents
                .iter()
                .filter(|(d, _)| {
                    p.strip_prefix(d.as_str())
                        .is_some_and(|r| r.starts_with('/'))
                })
                .max_by_key(|(d, _)| d.len());
            match owner {
                Some((_, names)) => out.extend(names.iter().cloned()),
                None if p.contains("/src/") || p.starts_with("src/") => return None,
                None => {}
            }
        }
        Some(out.into_iter().collect())
    }
}

/// The `check-crates` answer for the workspace at `repo`: `changed` is one path per line (bare
/// or `STATUS<TAB>PATH`); the result is the packages `cargo check -p` must cover, one per
/// line, or the single line `--workspace` (spira/build-fence.sh reads it).
pub fn check_crates(repo: &Path, changed: &str) -> Result<String, String> {
    let reach = Reach::load(repo)?
        .ok_or_else(|| format!("{} has no workspace manifest", repo.display()))?;
    let paths = changed
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.rsplit('\t').next().unwrap_or(l));
    Ok(match reach.check_closure(paths) {
        None => "--workspace\n".to_string(),
        Some(names) => names.iter().map(|n| format!("{n}\n")).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> testkit::TempDir {
        let t = testkit::TempDir::new("spira-config-reach");
        let p = t.path();
        std::fs::write(
            p.join("Cargo.toml"),
            "[workspace]\nmembers = [\n  \"a\", # lib\n  \"b\",\n  \"c\",\n]\n",
        )
        .unwrap();
        for (d, toml, main) in [
            ("a", "[package]\nname = \"crate-a\"\n", false),
            (
                "b",
                "[package]\nname = \"b\"\n[dependencies]\nx = { path = \"../a\" }\n",
                true,
            ),
            (
                "c",
                "[package]\nname = \"c\"\n[dev-dependencies]\nx = { path = \"../a\" }\n",
                true,
            ),
        ] {
            std::fs::create_dir_all(p.join(d).join("src")).unwrap();
            std::fs::write(p.join(d).join("Cargo.toml"), toml).unwrap();
            if main {
                std::fs::write(p.join(d).join("src/main.rs"), "").unwrap();
            }
        }
        t
    }

    /// Over-broad-scopes #7 (sp-ipwlic): a change to a library checks it and everything that
    /// depends on it — tests included — not the workspace; a manifest, lockfile or toolchain
    /// change still means the whole workspace.
    #[test_id(t7j8kzj)]
    #[test]
    fn a_change_checks_its_crate_and_its_dependents_and_a_build_input_checks_everything() {
        let t = ws();
        let r = Reach::load(t.path()).unwrap().unwrap();
        assert_eq!(
            r.check_closure(["a/src/lib.rs"]),
            Some(vec!["b".into(), "c".into(), "crate-a".into()])
        );
        assert_eq!(
            r.check_closure(["b/src/main.rs", "docs/x.md"]),
            Some(vec!["b".into()])
        );
        assert_eq!(r.check_closure(["docs/x.md"]), Some(vec![]));
        for whole in [
            "Cargo.lock",
            "b/Cargo.toml",
            "rust-toolchain.toml",
            "b/build.rs",
            "stray/src/x.rs",
        ] {
            assert_eq!(r.check_closure(["b/src/main.rs", whole]), None, "{whole}");
        }
    }

    #[test_id(t724vqi)]
    #[test]
    fn no_workspace_is_none_and_an_unreadable_member_is_a_refusal() {
        let t = testkit::TempDir::new("spira-config-reach-none");
        assert_eq!(Reach::load(t.path()), Ok(None));
        std::fs::write(
            t.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"gone\"]\n",
        )
        .unwrap();
        assert!(Reach::load(t.path()).is_err());
    }
}
