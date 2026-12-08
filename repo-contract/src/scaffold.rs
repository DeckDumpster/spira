//! `repo-contract scaffold`: the contract files a repo lacks, derived from what it already pins.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const TOOLS: &str = "repo-contract/tools.toml";
const RUST_PIN: &str = "rust-toolchain.toml";
const PYTHON_PIN: &str = ".python-version";
const UV_LOCK: &str = "uv.lock";
use spira_config::repo_admin::DEPLOY_WORKFLOW;
const CHECKS_HEADER: &str = "# Rows `work checks` runs before a branch is submitted. Add a [[check]] with name, run, budget_ms.\n";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pins {
    pub rust: bool,
    pub python: Option<String>,
    pub uv_lock: bool,
    pub programs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unmapped(pub String);

impl std::fmt::Display for Unmapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "not mapped: {} — add it to {TOOLS}", self.0)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolTable {
    pub tools: BTreeMap<String, String>,
    pub provided_by_rust: Vec<String>,
    pub provided_by_python: Vec<String>,
    pub rust_overlay_rev: String,
}

impl ToolTable {
    pub fn parse(text: &str) -> Result<ToolTable, String> {
        let t: toml::Table = text.parse().map_err(|e| format!("{TOOLS}: {e}"))?;
        let strs = |t: Option<&toml::Value>| -> Vec<String> {
            t.and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let tools = t
            .get("tools")
            .and_then(|v| v.as_table())
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let provided = t.get("provided").and_then(|v| v.as_table());
        let rev = t
            .get("rust-overlay")
            .and_then(|v| v.get("rev"))
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        Ok(ToolTable {
            tools,
            provided_by_rust: strs(provided.and_then(|p| p.get("rust"))),
            provided_by_python: strs(provided.and_then(|p| p.get("python"))),
            rust_overlay_rev: rev,
        })
    }
}

/// The `<major><minor>` of a `.python-version`, as nixpkgs names it (`3.12.4` -> `312`).
fn python_attr(version: &str) -> Result<String, String> {
    let mut parts = version.trim().split('.');
    match (parts.next(), parts.next()) {
        (Some(a), Some(b))
            if !a.is_empty()
                && !b.is_empty()
                && a.chars().chain(b.chars()).all(|c| c.is_ascii_digit()) =>
        {
            Ok(format!("{a}{b}"))
        }
        _ => Err(format!(
            "{PYTHON_PIN} holds {:?}; scaffold reads a `<major>.<minor>` version",
            version.trim()
        )),
    }
}

pub fn pins(tree: &Path) -> Result<Pins, String> {
    let read = |rel: &str| -> Result<Option<String>, String> {
        match std::fs::read_to_string(tree.join(rel)) {
            Ok(s) => Ok(Some(s)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", tree.join(rel).display())),
        }
    };
    let python = read(PYTHON_PIN)?
        .map(|v| python_attr(&v).map(|_| v.trim().to_string()))
        .transpose()?;
    let mut programs = Vec::new();
    if let Some(text) = read(crate::clause::CHECKS)? {
        for row in habits::config::parse_checks(&text)
            .map_err(|e| format!("{}: {e}", crate::clause::CHECKS))?
            .iter()
            .filter(|r| r.build.is_none())
        {
            if let Some(p) = habits::config::argv(&row.run, &[])
                .into_iter()
                .next()
                .filter(|p| !p.contains('/'))
            {
                if !programs.contains(&p) {
                    programs.push(p);
                }
            }
        }
    }
    Ok(Pins {
        rust: tree.join(RUST_PIN).is_file(),
        python,
        uv_lock: tree.join(UV_LOCK).is_file(),
        programs,
    })
}

/// `nixpkgs_rev` is the revision the release's `flake.lock` pins.
pub fn render_flake(pins: &Pins, table: &ToolTable, nixpkgs_rev: &str) -> Result<String, Unmapped> {
    let mut packages: Vec<String> = Vec::new();
    let mut add = |p: String| {
        if !packages.contains(&p) {
            packages.push(p);
        }
    };
    if pins.python.is_some() {
        let version = pins.python.as_deref().unwrap_or_default();
        add(python_attr(version)
            .map(|v| format!("python{v}"))
            .map_err(|_| Unmapped(format!("{PYTHON_PIN} {version:?}")))?);
        if pins.uv_lock {
            add("uv".into());
        }
    }
    for prog in &pins.programs {
        let provided = (pins.rust && table.provided_by_rust.contains(prog))
            || (pins.python.is_some() && table.provided_by_python.contains(prog));
        if provided {
            continue;
        }
        match table.tools.get(prog) {
            Some(attr) => add(attr.clone()),
            None => return Err(Unmapped(prog.clone())),
        }
    }
    let mut inputs = format!("  inputs.nixpkgs.url = \"github:NixOS/nixpkgs/{nixpkgs_rev}\";\n");
    let (mut args, mut overlays, mut rust_pkg) =
        ("nixpkgs".to_string(), String::new(), String::new());
    if pins.rust {
        inputs += &format!("  inputs.rust-overlay.url = \"github:oxalica/rust-overlay/{}\";\n  inputs.rust-overlay.inputs.nixpkgs.follows = \"nixpkgs\";\n", table.rust_overlay_rev);
        args += ", rust-overlay";
        overlays = " overlays = [ rust-overlay.overlays.default ];".into();
        rust_pkg =
            "          (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)\n".into();
    }
    let attrs: String = packages
        .iter()
        .map(|p| format!("          pkgs.{p}\n"))
        .collect();
    let env = if pins.python.is_some() {
        "        UV_PYTHON_DOWNLOADS = \"never\";\n"
    } else {
        ""
    };
    Ok(format!(
        "{{\n  description = \"dev shell for the tools this repo's pins and check rows name\";\n{inputs}\n  outputs = {{ self, {args} }}:\n    let\n      system = \"x86_64-linux\";\n      pkgs = import nixpkgs {{ inherit system;{overlays} }};\n    in {{\n      devShells.${{system}}.default = pkgs.mkShell {{\n        packages = [\n{rust_pkg}{attrs}        ];\n{env}      }};\n    }};\n}}\n"
    ))
}

/// The nixpkgs revision a `flake.lock` pins.
pub fn nixpkgs_rev(flake_lock: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(flake_lock)
        .map_err(|e| format!("the release's flake.lock is not JSON: {e}"))?;
    v.pointer("/nodes/nixpkgs/locked/rev")
        .and_then(|r| r.as_str())
        .map(String::from)
        .ok_or_else(|| "the release's flake.lock pins no nixpkgs rev".into())
}

/// Refuses a directory that is the registered checkout or has the landing branch checked out.
pub fn guard_target(
    into: &Path,
    root: &Path,
    head_branch: Option<&str>,
    land_branch: &str,
) -> Result<(), String> {
    let resolve = |p: &Path| {
        p.canonicalize().map_err(|e| {
            format!(
                "refusing: cannot resolve {} ({e}); pass --into <a worktree> that exists",
                p.display()
            )
        })
    };
    if resolve(into)?.starts_with(resolve(root)?) {
        return Err(format!("refusing: {} is the registered checkout or inside it; run scaffold in a bead's worktree, or pass --into <a worktree>", into.display()));
    }
    if head_branch == Some(land_branch) {
        return Err(format!("refusing: {} has the landing branch {land_branch} checked out; run scaffold on a branch for a bead, or pass --into <a worktree>", into.display()));
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    /// (path relative to the tree, content): files that do not exist and will be created.
    pub files: Vec<(String, String)>,
    pub notes: Vec<String>,
}

/// What to write into `tree`: only files absent from it.
pub fn plan(tree: &Path, table: &ToolTable, nixpkgs_rev: &str, land: &str) -> Result<Plan, String> {
    let pins = pins(tree)?;
    let mut p = Plan {
        files: Vec::new(),
        notes: Vec::new(),
    };
    if tree.join("flake.nix").exists() {
        p.notes.push("flake.nix exists; left as it is".into());
    } else {
        p.files.push((
            "flake.nix".into(),
            render_flake(&pins, table, nixpkgs_rev).map_err(|u| u.to_string())?,
        ));
    }
    if tree.join(crate::clause::CHECKS).exists() {
        p.notes
            .push(format!("{} exists; left as it is", crate::clause::CHECKS));
    } else {
        p.files
            .push((crate::clause::CHECKS.into(), CHECKS_HEADER.into()));
    }
    if tree.join(crate::clause::DEPLOY).exists() {
        p.notes
            .push(format!("{} exists; left as it is", crate::clause::DEPLOY));
    } else if tree.join(DEPLOY_WORKFLOW).is_file() {
        let after = format!(
            "the {} run for the landed commit on {land} succeeds",
            DEPLOY_WORKFLOW.rsplit('/').next().unwrap_or_default()
        );
        p.files.push((
            crate::clause::DEPLOY.into(),
            format!("after_landing = {:?}\n", after),
        ));
    } else {
        p.notes.push(format!("{} not written: the tree has no {DEPLOY_WORKFLOW} to derive a deploy declaration from; write it by hand", crate::clause::DEPLOY));
    }
    Ok(p)
}

/// Writes each file with `create_new`, so a file that appeared since `plan` is never overwritten.
pub fn write(tree: &Path, plan: &Plan) -> Result<Vec<PathBuf>, String> {
    use std::io::Write;
    let mut done = Vec::new();
    for (rel, content) in &plan.files {
        let path = tree.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        done.push(path);
    }
    Ok(done)
}

/// A plain ref has nix read a git tree's tracked files only; `path:` copies it all, ignored sockets
/// included. Absolute, because nix reads a bare relative name as a registry id.
fn flake_ref(into: &Path, git_tree: bool) -> Result<String, String> {
    if !git_tree {
        return Ok(format!("path:{}", into.display()));
    }
    std::path::absolute(into)
        .map(|p| p.display().to_string())
        .map_err(|e| format!("{}: {e}", into.display()))
}

/// Locks `into`'s flake when it has no lock, and marks what was written intent-to-add: in a git tree
/// before the lock, which sees only tracked files (nix adds its own lock file). `git` runs in `into`.
pub fn lock(
    into: &Path,
    written: &mut Vec<PathBuf>,
    git: &dyn Fn(&[&str]) -> Option<String>,
    nix_lock: &dyn Fn(&str) -> Result<(), String>,
    say: &mut dyn FnMut(String),
) -> Result<(), String> {
    let git_tree = git(&["rev-parse", "--is-inside-work-tree"]).as_deref() == Some("true");
    if git_tree {
        add_intent(into, written, git, say);
    }
    if !into.join("flake.lock").exists() && into.join("flake.nix").exists() {
        nix_lock(&flake_ref(into, git_tree)?)?;
        written.push(into.join("flake.lock"));
    }
    if !git_tree {
        add_intent(into, written, git, say);
    }
    Ok(())
}

fn add_intent(
    into: &Path,
    written: &[PathBuf],
    git: &dyn Fn(&[&str]) -> Option<String>,
    say: &mut dyn FnMut(String),
) {
    let rels: Vec<String> = written
        .iter()
        .filter_map(|w| w.strip_prefix(into).ok().map(|r| r.display().to_string()))
        .collect();
    if !rels.is_empty()
        && git(&["add", "-N", "--"]
            .iter()
            .copied()
            .chain(rels.iter().map(String::as_str))
            .collect::<Vec<_>>())
        .is_none()
    {
        say(format!("git add -N failed; nix reads only tracked files, so run `git add -N {}` before `check`", rels.join(" ")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOLS_TOML: &str = include_str!("../tools.toml");
    const REV: &str = "7fd4004d0511991fff3a0524856a9be09e28c5f0";

    const PY_PYTHON: &str = include_str!("../tests/data/python-uv/.python-version");
    const PY_CHECKS: &str = include_str!("../tests/data/python-uv/.spira/checks.toml");
    const PY_UV_LOCK: &str = include_str!("../tests/data/python-uv/uv.lock");
    const RUST_A_TOOLCHAIN: &str = include_str!("../tests/data/rust-a/rust-toolchain.toml");
    const RUST_B_TOOLCHAIN: &str = include_str!("../tests/data/rust-b/rust-toolchain.toml");

    fn table() -> ToolTable {
        ToolTable::parse(TOOLS_TOML).unwrap()
    }

    fn tree_with(files: &[(&str, &str)]) -> testkit::TempDir {
        let d = testkit::TempDir::new("repo-contract-scaffold");
        for (rel, content) in files {
            std::fs::create_dir_all(d.join(rel).parent().unwrap()).unwrap();
            std::fs::write(d.join(rel), content).unwrap();
        }
        d
    }

    fn python_uv() -> testkit::TempDir {
        tree_with(&[
            (".python-version", PY_PYTHON),
            (".spira/checks.toml", PY_CHECKS),
            ("uv.lock", PY_UV_LOCK),
        ])
    }

    fn rust_a() -> testkit::TempDir {
        tree_with(&[
            ("rust-toolchain.toml", RUST_A_TOOLCHAIN),
            (".github/workflows/deploy.yml", ""),
        ])
    }

    fn rust_b() -> testkit::TempDir {
        tree_with(&[("rust-toolchain.toml", RUST_B_TOOLCHAIN)])
    }

    #[test_id(tp9m4xg)]
    #[test]
    fn an_unresolvable_into_is_refused_rather_than_passed() {
        let root = tree_with(&[]);
        let r = guard_target(&root.join("no-such-dir"), &root, None, "main");
        assert!(r.unwrap_err().contains("pass --into"));
    }

    #[test_id(tiysm7k)]
    #[test]
    fn a_bad_python_version_is_refused_by_render_flake() {
        let p = Pins {
            python: Some("system".into()),
            uv_lock: true,
            ..Pins::default()
        };
        assert!(render_flake(&p, &table(), REV).is_err());
    }

    #[test_id(t1uhjun)]
    #[test]
    fn python_uv_gets_python312_and_uv_and_its_row_program_from_the_table() {
        let p = pins(&python_uv()).unwrap();
        assert_eq!(
            p,
            Pins {
                rust: false,
                python: Some("3.12".into()),
                uv_lock: true,
                programs: vec!["uv".into()]
            }
        );
        let flake = render_flake(&p, &table(), REV).unwrap();
        assert!(
            flake.contains("pkgs.python312")
                && flake.contains("pkgs.uv")
                && flake.contains("UV_PYTHON_DOWNLOADS = \"never\"")
        );
        assert!(
            flake.contains(&format!("github:NixOS/nixpkgs/{REV}"))
                && !flake.contains("rust-overlay")
        );
    }

    #[test_id(t2a6lyt)]
    #[test]
    fn rust_repos_get_the_toolchain_file_through_a_pinned_overlay() {
        for tree in [rust_a(), rust_b()] {
            let p = pins(&tree).unwrap();
            assert!(p.rust && p.python.is_none());
            let flake = render_flake(&p, &table(), REV).unwrap();
            assert!(flake.contains("rust-bin.fromRustupToolchainFile ./rust-toolchain.toml"));
            assert!(
                flake.contains(&format!(
                    "github:oxalica/rust-overlay/{}",
                    table().rust_overlay_rev
                )) && !table().rust_overlay_rev.is_empty()
            );
        }
    }

    #[test_id(tz15zhw)]
    #[test]
    fn a_program_the_table_does_not_map_is_refused_by_name() {
        let p = Pins {
            programs: vec!["frobnicate".into()],
            ..Pins::default()
        };
        let e = render_flake(&p, &table(), REV).unwrap_err();
        assert_eq!(
            e.to_string(),
            "not mapped: frobnicate — add it to repo-contract/tools.toml"
        );
    }

    #[test_id(tfgpfzz)]
    #[test]
    fn the_nixpkgs_revision_is_read_from_a_lock_never_written_in_code() {
        let lock = r#"{"nodes":{"nixpkgs":{"locked":{"rev":"abc123"}}}}"#;
        assert_eq!(nixpkgs_rev(lock).unwrap(), "abc123");
        assert!(nixpkgs_rev("{}").is_err());
        let flake = render_flake(&Pins::default(), &table(), "abc123").unwrap();
        assert!(flake.contains("github:NixOS/nixpkgs/abc123"));
    }

    #[test_id(tphiapt)]
    #[test]
    fn an_existing_flake_is_never_overwritten() {
        let d = rust_a();
        std::fs::write(d.join("flake.nix"), "mine").unwrap();
        let p = plan(&d, &table(), REV, "local/main").unwrap();
        assert!(p.files.iter().all(|(r, _)| r != "flake.nix"));
        write(&d, &p).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("flake.nix")).unwrap(),
            "mine"
        );
        let stale = Plan {
            files: vec![("flake.nix".into(), "x".into())],
            notes: vec![],
        };
        assert!(write(&d, &stale).is_err());
        assert_eq!(
            std::fs::read_to_string(d.join("flake.nix")).unwrap(),
            "mine"
        );
    }

    #[test_id(tbfrxjt)]
    #[test]
    fn a_missing_checks_file_is_written_without_rows_and_deploy_follows_the_workflow() {
        let d = rust_a();
        let p = plan(&d, &table(), REV, "local/main").unwrap();
        let get = |n: &str| p.files.iter().find(|(r, _)| r == n).map(|(_, c)| c.clone());
        let checks: toml::Table = get(".spira/checks.toml").unwrap().parse().unwrap();
        assert!(checks.get("check").is_none());
        let deploy: toml::Table = get(".spira/deploy.toml").unwrap().parse().unwrap();
        assert_eq!(
            deploy["after_landing"].as_str(),
            Some("the deploy.yml run for the landed commit on local/main succeeds")
        );
        let d = rust_b();
        let p = plan(&d, &table(), REV, "local/main").unwrap();
        assert!(p.files.iter().all(|(r, _)| r != ".spira/deploy.toml"));
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains(".spira/deploy.toml not written")));
    }

    #[test_id(temmyil)]
    #[test]
    fn into_the_registered_checkout_or_the_landing_branch_is_refused_naming_the_exit() {
        let a = testkit::TempDir::new("repo-contract-root");
        let b = testkit::TempDir::new("repo-contract-wt");
        assert!(guard_target(&a, &a, None, "main")
            .unwrap_err()
            .contains("--into <a worktree>"));
        std::fs::create_dir(a.join("sub")).unwrap();
        assert!(guard_target(&a.join("sub"), &a, None, "main").is_err());
        assert!(guard_target(&b, &a, Some("main"), "main")
            .unwrap_err()
            .contains("branch for a bead"));
        assert!(guard_target(&b, &a, Some("spira/x"), "main").is_ok());
    }

    #[test_id(trbcsen)]
    #[test]
    fn a_bad_python_pin_is_refused() {
        assert!(python_attr("system").is_err());
        assert_eq!(python_attr("3.12.4\n").unwrap(), "312");
    }

    /// Runs the lock step over a written `flake.nix`, with git answering as a worktree or not:
    /// the git and nix calls in order, and what was said.
    fn lock_calls(into: &Path, git_tree: bool) -> (Vec<String>, Vec<String>) {
        let calls = std::cell::RefCell::new(Vec::new());
        let git = |args: &[&str]| {
            calls.borrow_mut().push(format!("git {}", args.join(" ")));
            git_tree.then(|| "true".to_string())
        };
        let nix_lock = |flake: &str| {
            calls.borrow_mut().push(format!("nix flake lock {flake}"));
            Ok(())
        };
        let mut written = vec![into.join("flake.nix")];
        let mut said = Vec::new();
        lock(into, &mut written, &git, &nix_lock, &mut |l| said.push(l)).unwrap();
        assert_eq!(written, [into.join("flake.nix"), into.join("flake.lock")]);
        (calls.into_inner(), said)
    }

    #[test_id(tlbyrrg)]
    #[test]
    fn a_git_worktree_is_added_to_before_it_is_locked_through_git_so_ignored_files_are_not_read() {
        let d = tree_with(&[("flake.nix", "")]);
        let (calls, said) = lock_calls(&d, true);
        assert_eq!(
            calls,
            [
                "git rev-parse --is-inside-work-tree".to_string(),
                "git add -N -- flake.nix".into(),
                format!("nix flake lock {}", d.display())
            ]
        );
        assert!(said.is_empty(), "{said:?}");
    }

    #[test_id(tcf3e4y)]
    #[test]
    fn a_directory_outside_git_is_locked_by_path_and_told_to_add_what_was_written() {
        let d = tree_with(&[("flake.nix", "")]);
        let (calls, said) = lock_calls(&d, false);
        assert_eq!(
            calls,
            [
                "git rev-parse --is-inside-work-tree".to_string(),
                format!("nix flake lock path:{}", d.display()),
                "git add -N -- flake.nix flake.lock".into()
            ]
        );
        assert_eq!(said, ["git add -N failed; nix reads only tracked files, so run `git add -N flake.nix flake.lock` before `check`"]);
    }

    #[test_id(tz2gebl)]
    #[test]
    fn a_relative_git_target_is_locked_by_an_absolute_ref_never_a_registry_name() {
        let into = Path::new("some-worktree");
        assert_eq!(
            flake_ref(into, true).unwrap(),
            std::env::current_dir()
                .unwrap()
                .join(into)
                .display()
                .to_string()
        );
    }
}
