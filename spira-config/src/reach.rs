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

/// The `members` and `exclude` patterns of the `[workspace]` table in `manifest`; `None` when
/// it has no `members` array.
pub fn workspace_patterns(manifest: &toml::Table) -> Option<(Vec<String>, Vec<String>)> {
    let list = |key: &str| -> Option<Vec<String>> {
        let items = manifest.get("workspace")?.get(key)?.as_array()?;
        Some(
            items
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim_end_matches('/').to_string())
                .collect(),
        )
    };
    Some((list("members")?, list("exclude").unwrap_or_default()))
}

/// The member directories `members` names, as cargo reads them: a literal entry is a member
/// as written; a pattern (`*`, `?`, `[…]`) is each matching directory that holds a `Cargo.toml`. `exclude`
/// removes any of them. `subdirs(dir)` names the directories directly in `dir` (`""` is the
/// root); `has_manifest(dir)` says whether `dir` holds a `Cargo.toml`.
pub fn resolve_members(
    members: &[String],
    exclude: &[String],
    subdirs: &dyn Fn(&str) -> Vec<String>,
    has_manifest: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for entry in members {
        let mut dirs = vec![String::new()];
        for part in entry.split('/').filter(|p| !p.is_empty() && *p != ".") {
            dirs = dirs
                .iter()
                .flat_map(|base| {
                    let join = |n: &str| match base.is_empty() {
                        true => n.to_string(),
                        false => format!("{base}/{n}"),
                    };
                    match part.contains(['*', '?', '[']) {
                        false => vec![join(part)],
                        true => {
                            let mut hits: Vec<String> = subdirs(base)
                                .iter()
                                .filter(|n| glob_match(part, n))
                                .map(|n| join(n))
                                .collect();
                            hits.sort();
                            hits
                        }
                    }
                })
                .collect();
        }
        let literal = !entry.contains(['*', '?', '[']);
        for dir in dirs {
            if exclude.contains(&dir) || found.contains(&dir) {
                continue;
            }
            if literal || has_manifest(&dir) {
                found.push(dir);
            }
        }
    }
    found
}

/// fnmatch: `*`, `?` and `[...]` classes (with `!` or `^` and ranges), as cargo's member
/// globs and systemd's unit patterns read them; an unclosed `[` is a literal.
pub fn glob_match(pat: &str, name: &str) -> bool {
    fn m(p: &[u8], n: &[u8]) -> bool {
        match p.split_first() {
            None => n.is_empty(),
            Some((b'*', rest)) => (0..=n.len()).any(|i| m(rest, &n[i..])),
            Some((b'?', rest)) => !n.is_empty() && m(rest, &n[1..]),
            Some((b'[', rest)) => {
                let Some(close) = rest.iter().skip(1).position(|c| *c == b']').map(|i| i + 1)
                else {
                    return n.first() == Some(&b'[') && m(rest, &n[1..]);
                };
                let Some((&c, n_rest)) = n.split_first() else {
                    return false;
                };
                let (neg, set) = match rest[..close].split_first() {
                    Some((b'!' | b'^', s)) if !s.is_empty() => (true, s),
                    _ => (false, &rest[..close]),
                };
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == b'-' {
                        hit |= set[i] <= c && c <= set[i + 2];
                        i += 3;
                    } else {
                        hit |= set[i] == c;
                        i += 1;
                    }
                }
                hit != neg && m(&rest[close + 1..], n_rest)
            }
            Some((c, rest)) => n.first() == Some(c) && m(rest, &n[1..]),
        }
    }
    m(pat.as_bytes(), name.as_bytes())
}

/// The member directories of the workspace manifest at `root`, resolved against the disk.
pub fn disk_members(root: &Path, manifest: &toml::Table) -> Option<Vec<String>> {
    let (members, exclude) = workspace_patterns(manifest)?;
    let subdirs = |dir: &str| -> Vec<String> {
        std::fs::read_dir(root.join(dir))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect()
    };
    let has_manifest = |dir: &str| root.join(dir).join("Cargo.toml").is_file();
    Some(resolve_members(&members, &exclude, &subdirs, &has_manifest))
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
    let Some(members) = root_members(root)? else {
        return Ok(None);
    };
    members
        .iter()
        .map(|m| parse_crate(root, m))
        .collect::<Result<_, _>>()
        .map(Some)
}

/// The member directories of the workspace manifest at `root`; `None` when there is none.
pub fn root_members(root: &Path) -> Result<Option<Vec<String>>, String> {
    let Ok(text) = std::fs::read_to_string(root.join("Cargo.toml")) else {
        return Ok(None);
    };
    let manifest: toml::Table = text
        .parse()
        .map_err(|e| format!("{}: {e}", root.join("Cargo.toml").display()))?;
    Ok(Some(disk_members(root, &manifest).unwrap_or_default()))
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

    fn glob_tree(manifest: &str) -> testkit::TempDir {
        let t = testkit::TempDir::new("spira-config-reach-glob");
        let p = t.path();
        std::fs::write(p.join("Cargo.toml"), manifest).unwrap();
        for (d, name) in [
            ("a", "crate-a"),
            ("cockpit/ops", "ops"),
            ("skip", "skipped"),
        ] {
            std::fs::create_dir_all(p.join(d).join("src")).unwrap();
            std::fs::write(
                p.join(d).join("Cargo.toml"),
                format!("[package]\nname = \"{name}\"\n"),
            )
            .unwrap();
            std::fs::write(p.join(d).join("src/lib.rs"), "").unwrap();
        }
        std::fs::create_dir_all(p.join("nodir/src")).unwrap();
        t
    }

    fn checked(t: &testkit::TempDir) -> String {
        check_crates(t.path(), "a/src/lib.rs\ncockpit/ops/src/lib.rs\n").unwrap()
    }

    #[test_id(t2w20t5)]
    #[test]
    fn glob_members_with_an_exclude_are_the_crate_directories_cargo_names() {
        let globbed =
            glob_tree("[workspace]\nmembers = [\"*\", \"cockpit/*\"]\nexclude = [\"skip\"]\n");
        assert_eq!(checked(&globbed), "crate-a\nops\n");
    }

    #[test_id(tnoz937)]
    #[test]
    fn a_character_class_member_pattern_skips_dot_and_digit_directories() {
        let t = glob_tree("[workspace]\nmembers = [\"[a-z]*\"]\n");
        for d in [".hidden", "9lives"] {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
            std::fs::write(
                t.path().join(d).join("Cargo.toml"),
                "[package]\nname = \"x\"\n",
            )
            .unwrap();
        }
        let got = disk_members(
            t.path(),
            &std::fs::read_to_string(t.path().join("Cargo.toml"))
                .unwrap()
                .parse()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(got, ["a", "skip"]);
    }

    #[test_id(tcrdv3v)]
    #[test]
    fn a_glob_matches_as_fnmatch_does() {
        for (p, n) in [
            ("spira-*", "spira-runtime.service"),
            ("*.timer", "a.timer"),
            ("x?.service", "x1.service"),
            ("[ab]*", "b.service"),
            ("[!a]*", "b.service"),
            ("[a-c]x", "bx"),
            ("*", ""),
            ("a[", "a["),
        ] {
            assert!(glob_match(p, n), "{p} ~ {n}");
        }
        for (p, n) in [
            ("spira-*", "other.service"),
            ("*.timer", "a.service"),
            ("x?.service", "x.service"),
            ("[!a]*", "a.service"),
            ("[a-c]x", "dx"),
            ("a", "ab"),
        ] {
            assert!(!glob_match(p, n), "{p} !~ {n}");
        }
    }

    /// Every directory under `root` holding a `Cargo.toml` that the root manifest does not make
    /// a member; dot directories and `target` are not walked.
    fn crates_outside_the_workspace(root: &Path) -> Vec<String> {
        let manifest: toml::Table = std::fs::read_to_string(root.join("Cargo.toml"))
            .unwrap()
            .parse()
            .unwrap();
        let members = disk_members(root, &manifest).unwrap();
        let mut outside = Vec::new();
        let mut todo = vec![String::new()];
        while let Some(dir) = todo.pop() {
            for e in std::fs::read_dir(root.join(&dir)).unwrap().flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if !e.path().is_dir() || name.starts_with('.') || name == "target" {
                    continue;
                }
                let rel = match dir.is_empty() {
                    true => name,
                    false => format!("{dir}/{name}"),
                };
                if e.path().join("Cargo.toml").is_file() && !members.contains(&rel) {
                    outside.push(rel.clone());
                }
                todo.push(rel);
            }
        }
        outside.sort();
        outside
    }

    #[test_id(tbr6apd)]
    #[test]
    fn every_crate_manifest_in_the_tree_is_a_workspace_member() {
        let root = testkit::manifest_dir().parent().unwrap().to_path_buf();
        let outside = crates_outside_the_workspace(&root);
        assert!(
            outside.is_empty(),
            "crates outside the workspace: {outside:?}"
        );
    }

    #[test_id(t5tb9jm)]
    #[test]
    fn a_crate_the_members_do_not_name_is_found_outside_the_workspace() {
        let t = glob_tree("[workspace]\nmembers = [\"a\", \"cockpit/*\"]\n");
        std::fs::create_dir_all(t.path().join(".hidden")).unwrap();
        std::fs::write(
            t.path().join(".hidden/Cargo.toml"),
            "[package]\nname = \"h\"\n",
        )
        .unwrap();
        assert_eq!(crates_outside_the_workspace(t.path()), ["skip"]);
    }

    #[test_id(tg1on7g)]
    #[test]
    fn a_literal_member_list_gives_the_same_crates_it_names() {
        let listed = glob_tree("[workspace]\nmembers = [\"a\", \"cockpit/ops\"]\n");
        assert_eq!(checked(&listed), "crate-a\nops\n");
    }
}
