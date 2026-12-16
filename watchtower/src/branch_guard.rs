//! `branch-guard.sh check` in process: per registered checkout, a non-merge dwarf commit at
//! the base branch's tip, and a base branch ahead of its remote. Every git read is held on
//! the shas it answers from, so an unmoved ref starts no git. The script's other verbs are
//! the git hooks and stay in shell.

use std::path::Path;

use spira_config::bounded::bounded;
use spira_config::git_refs::{git_dirs, held, read_ref_in, refs_digest, remotes, sha_of, Ref};
use spira_config::repos::{self, Column, Registry};

const DWARF_EMAIL_SUFFIX: &str = "@spira.local";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audit {
    /// No registered repository is a checkout here: the script's exit 3.
    NothingToAudit,
    Clean {
        notes: Vec<String>,
    },
    /// `lines` are the findings and the notes, in repository order.
    Found {
        lines: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Tip {
    email: String,
    parents: usize,
    short: String,
    subject: String,
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = bounded("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `read`, held on `key`; a key the ref files cannot give is asked every time.
fn held_on<T: Clone + Send + 'static>(
    root: &Path,
    question: &str,
    key: Option<String>,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    match key {
        Some(k) => held(root, question, &k, read),
        None => read(),
    }
}

/// The text of the checkout's own config files, which name its remotes. A file they `include`
/// is not part of it.
fn config_key(root: &Path) -> Option<String> {
    let (gitdir, common) = git_dirs(root)?;
    let shared = std::fs::read_to_string(common.join("config")).ok()?;
    Some(format!(
        "{shared}\0{}",
        std::fs::read_to_string(gitdir.join("config.worktree")).unwrap_or_default()
    ))
}

/// A base the ref files cannot verify asks git. The answer is held until a ref or the config
/// moves; "unresolved" only when git says the declared ref is missing, never on a git fault.
fn landref(reg: &Registry, name: &str, root: &str) -> Option<String> {
    let declared = reg.field(name, Column::Base).unwrap_or_default();
    let path = Path::new(root);
    let key = refs_digest(path)
        .zip(config_key(path))
        .map(|(refs, config)| format!("{refs}\0{config}\0{declared}"));
    let missing = (!declared.is_empty()).then(|| repos::missing_ref_reason(&declared));
    held_on(
        path,
        "branch-guard-landref",
        key,
        || match repos::landref_explained(reg, root) {
            Ok(found) => Ok(Some(found)),
            Err(why) if Some(&why) == missing.as_ref() => Ok(None),
            Err(why) => Err(why),
        },
    )
    .ok()
    .flatten()
}

/// The remote `landref` names, if its first component is one: `local/main` is a local branch.
/// [`repos::ref_remote`] runs an unheld git for a config the files cannot answer for
/// (an `include`), so that read is made here.
fn remote_of(root: &Path, landref: &str) -> Option<String> {
    let prefix = landref.split_once('/')?.0;
    let names = match remotes(root) {
        Some(names) => names,
        None => held_on(root, "branch-guard-remotes", config_key(root), || {
            Ok(git(root, &["remote"])?
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>())
        })
        .ok()?,
    };
    names
        .iter()
        .any(|n| n == prefix)
        .then(|| prefix.to_string())
}

/// `short` is a ref without its `refs/`: the ref files say no such ref, so git has nothing to read.
fn absent(root: &Path, short: &str) -> bool {
    read_ref_in(root, short) == Ref::Absent
}

fn tip(root: &Path, base: &str) -> Option<Tip> {
    if absent(root, &format!("heads/{base}")) {
        return None;
    }
    let full = format!("refs/heads/{base}");
    held_on(root, "branch-guard-tip", sha_of(root, &full), || {
        let text = git(
            root,
            &["log", "-1", "--format=%ae%x00%P%x00%h%x00%s", &full],
        )?;
        let mut f = text.splitn(4, '\0');
        let mut next = || f.next().unwrap_or_default().to_string();
        let (email, parents, short, subject) =
            (next(), next().split_whitespace().count(), next(), next());
        Ok(Tip {
            email,
            parents,
            short,
            subject,
        })
    })
    .ok()
}

fn ahead(root: &Path, remote: &str, base: &str) -> Result<u64, String> {
    if absent(root, &format!("heads/{base}")) || absent(root, &format!("remotes/{remote}/{base}")) {
        return Err("no such ref".to_string());
    }
    let (local, tracking) = (
        format!("refs/heads/{base}"),
        format!("refs/remotes/{remote}/{base}"),
    );
    let key = sha_of(root, &local)
        .zip(sha_of(root, &tracking))
        .map(|(l, t)| format!("{l} {t}"));
    held_on(root, "branch-guard-ahead", key, || {
        git(
            root,
            &["rev-list", "--count", &format!("{remote}/{base}..{local}")],
        )?
        .parse()
        .map_err(|e| format!("not a count: {e}"))
    })
}

pub fn check(reg: &Registry) -> Audit {
    let (mut lines, mut any, mut bad) = (Vec::new(), false, false);
    for name in reg.all() {
        let Some(root) = reg.root(&name) else {
            continue;
        };
        let path = Path::new(&root);
        if !path.join(".git").is_dir() {
            continue;
        }
        any = true;
        let Some(landref) = landref(reg, &name, &root) else {
            lines.push(format!(
                "branch-guard: {name} — could not resolve base branch"
            ));
            continue;
        };
        let base = repos::ref_branch(&landref);
        if let Some(t) =
            tip(path, &base).filter(|t| t.email.ends_with(DWARF_EMAIL_SUFFIX) && t.parents < 2)
        {
            let subject = if t.subject.is_empty() {
                "(no subject)"
            } else {
                &t.subject
            };
            lines.push(format!(
                "branch-guard: DWARF COMMIT ON {name}/{base} — {} by <{}>: {subject}",
                t.short, t.email
            ));
            bad = true;
        }
        let Some(remote) = remote_of(path, &landref) else {
            continue;
        };
        match ahead(path, &remote, &base) {
            Ok(0) => {}
            Ok(n) => {
                lines.push(format!("branch-guard: SHARED CHECKOUT AHEAD — {name} is {n} commit(s) ahead of {remote}/{base}"));
                bad = true;
            }
            Err(_) => lines.push(format!(
                "branch-guard: {name} — could not count commits ahead of {remote}/{base}"
            )),
        }
    }
    match (any, bad) {
        (false, _) => Audit::NothingToAudit,
        (true, false) => Audit::Clean { notes: lines },
        (true, true) => Audit::Found { lines },
    }
}

/// The sweep's "base branches" section.
pub fn block(audit: &Audit) -> String {
    match audit {
        Audit::NothingToAudit => "  (no registered repositories — nothing to audit)".to_string(),
        Audit::Clean { notes } => {
            let mut lines = notes.clone();
            lines.push("branch-guard: clean — no dwarf commits on base branches, no checkouts ahead of remote".to_string());
            format!("  {}", lines.join("\n"))
        }
        Audit::Found { lines } => lines
            .iter()
            .map(|l| format!("  {l}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

// Exception to law-a-unit-test-calls-no-binary: what git answers about a real checkout is the
// code under test, so these tests build their fixtures with git.
