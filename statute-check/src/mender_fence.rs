//! What a mender session may not do by hand: move another bead's `spira/*` ref, or write git
//! state inside another bead's worktree. A member's branch is moved by `work mender move`.

use crate::doors::{command_name, git_moves_ref};
use crate::hook::split_segments;

const SPIRA_REFS: &[&str] = &["refs/heads/spira/*", "spira/*"];
const INDEX_VERBS: &[&str] = &[
    "commit",
    "merge",
    "reset",
    "checkout",
    "switch",
    "restore",
    "add",
    "rm",
    "mv",
    "stash",
    "cherry-pick",
    "revert",
    "rebase",
    "am",
    "pull",
    "read-tree",
    "update-index",
    "clean",
];
const VALUE_OPTS: &[&str] = &["-c", "--namespace", "--exec-path"];
const DIR_OPTS: &[&str] = &["-C", "--git-dir", "--work-tree"];

fn join(cwd: &str, to: &str) -> String {
    let full = if to.starts_with('/') || cwd.is_empty() {
        to.to_string()
    } else {
        format!("{cwd}/{to}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for p in full.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

fn worktree_id(path: &str) -> Option<&str> {
    let parts: Vec<&str> = path.split('/').collect();
    parts
        .windows(2)
        .find(|w| w[0] == "worktree" && w[1].starts_with("sp-"))
        .map(|w| w[1])
}

/// The refs a `git` call writes: the destination, never the start point it reads from.
fn written_refs<'a>(sub: &str, rest: &'a [String]) -> Vec<&'a str> {
    let flags: Vec<&str> = rest
        .iter()
        .filter(|a| a.starts_with('-'))
        .map(String::as_str)
        .collect();
    let args: Vec<&str> = rest
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    let has = |long: &str, short: &str| {
        flags.iter().any(|f| {
            *f == long || (!f.starts_with("--") && f[1..].chars().any(|c| short.contains(c)))
        })
    };
    match sub {
        "branch" if has("--delete", "dD") => args,
        "branch" if has("--move", "mM") || has("--copy", "cC") => {
            args.into_iter().take(2).collect()
        }
        "push" | "fetch" => args
            .into_iter()
            .skip(1)
            .map(|a| a.rsplit(':').next().unwrap_or(a).trim_start_matches('+'))
            .collect(),
        _ => args.into_iter().take(1).collect(),
    }
}

fn ref_beads(sub: &str, rest: &[String]) -> Vec<String> {
    written_refs(sub, rest)
        .into_iter()
        .filter_map(|a| {
            a.strip_prefix("refs/heads/")
                .unwrap_or(a)
                .strip_prefix("spira/")
        })
        .map(String::from)
        .collect()
}

fn scan(command: &str, own: Option<&str>, cwd: &mut String, found: &mut Vec<String>) {
    for seg in split_segments(command) {
        let a = &seg.argv;
        let Some(first) = a.first() else { continue };
        match command_name(first) {
            "bash" | "sh" => {
                if let Some(inner) = a.iter().position(|t| t == "-c").and_then(|i| a.get(i + 1)) {
                    scan(inner, own, &mut cwd.clone(), found);
                }
            }
            "cd" => {
                if let Some(to) = a.get(1) {
                    *cwd = join(cwd, to);
                }
            }
            "git" => scan_git(a, own, cwd, found),
            _ => {}
        }
    }
}

/// The directories a `git` call acts in (its cwd and each `-C`, `--git-dir` and `--work-tree`), and
/// the index of its subcommand.
fn git_dirs(a: &[String], cwd: &str) -> (Vec<String>, usize) {
    let mut dirs = vec![cwd.to_string()];
    let mut i = 1;
    while i < a.len() && a[i].starts_with('-') {
        let opt = a[i].as_str();
        let next = a.get(i + 1).map_or("", String::as_str);
        let inline = opt
            .strip_prefix("--git-dir=")
            .or_else(|| opt.strip_prefix("--work-tree="));
        if DIR_OPTS.contains(&opt) {
            let base = if opt == "-C" {
                dirs.last().map_or(cwd, String::as_str)
            } else {
                cwd
            };
            dirs.push(join(base, next));
        } else if let Some(v) = inline {
            dirs.push(join(cwd, v));
        }
        i += if DIR_OPTS.contains(&opt) || VALUE_OPTS.contains(&opt) {
            2
        } else {
            1
        };
    }
    (dirs, i)
}

fn scan_git(a: &[String], own: Option<&str>, cwd: &str, found: &mut Vec<String>) {
    let (dirs, i) = git_dirs(a, cwd);
    let Some(sub) = a.get(i) else { return };
    let rest = &a[i + 1..];
    let argv: Vec<String> = ["git".to_string(), sub.clone()]
        .into_iter()
        .chain(rest.iter().cloned())
        .collect();
    let refs: Vec<String> = SPIRA_REFS.iter().map(|r| r.to_string()).collect();
    let others = |id: &&str| Some(*id) != own;
    if git_moves_ref(&argv, &refs, true) {
        let ids = ref_beads(sub, rest);
        found.extend(
            ids.iter()
                .map(String::as_str)
                .filter(others)
                .map(|id| format!("`git {sub}` on refs/heads/spira/{id}")),
        );
    }
    if INDEX_VERBS.contains(&sub.as_str()) {
        let ids = dirs.iter().filter_map(|d| worktree_id(d));
        found.extend(
            ids.filter(others)
                .map(|id| format!("`git {sub}` in the worktree of {id}")),
        );
    }
}

/// What in `command` a mender session may not do, one entry per offence; empty when it is clear.
pub fn offences(command: &str, own: Option<&str>, cwd: &str) -> Vec<String> {
    let mut found = Vec::new();
    scan(command, own, &mut cwd.to_string(), &mut found);
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: Option<&str> = Some("sp-mine");

    #[test_id(tiha5yv)]
    #[test]
    fn another_beads_ref_or_worktree_is_an_offence_by_every_hand_route() {
        for cmd in [
            "git update-ref refs/heads/spira/sp-other abc",
            "git branch -f spira/sp-other abc",
            "git -C /r/run/worktree/sp-other merge --ff-only abc",
            "cd /r/run/worktree/sp-other && git reset --hard abc",
            "bash -c 'git -C /r/run/worktree/sp-other commit -am x'",
            "git --work-tree=/r/run/worktree/sp-other add -A",
            "git branch -D spira/sp-other",
            "cd /r/run/worktree/sp-mine && git -C ../sp-other merge abc",
            "git -C /r/run/worktree/sp-mine/../sp-other reset --hard abc",
            "git -C /r/repo update-ref -d refs/heads/spira/sp-other",
        ] {
            assert!(!offences(cmd, OWN, "").is_empty(), "{cmd}");
        }
    }

    #[test_id(tvqcxwu)]
    #[test]
    fn a_menders_own_branch_and_worktree_and_every_read_are_clear() {
        for cmd in [
            "git update-ref refs/heads/spira/sp-mine abc",
            "git -C /r/run/worktree/sp-mine commit -m x",
            "cd /r/run/worktree/sp-mine && git add -A && git commit -m x",
            "git -C /r/run/worktree/sp-other log",
            "git -C /r/run/worktree/sp-other status",
            "git log spira/sp-other",
            "git branch --list spira/sp-other",
            "git diff spira/sp-other..main",
            "git branch -f spira/sp-mine spira/sp-other",
            "cd /r/run/worktree/sp-other; cd /r/run/worktree/sp-mine; git commit -m x",
        ] {
            assert!(
                offences(cmd, OWN, "").is_empty(),
                "{cmd}: {:?}",
                offences(cmd, OWN, "")
            );
        }
    }

    #[test_id(tuztet6)]
    #[test]
    fn a_relative_path_resolves_from_the_sessions_directory() {
        assert!(!offences(
            "git -C ../sp-other reset --hard abc",
            OWN,
            "r/run/worktree/sp-mine"
        )
        .is_empty());
        assert!(offences(
            "git -C ../sp-mine reset --hard abc",
            OWN,
            "r/run/worktree/sp-mine/src"
        )
        .is_empty());
    }

    #[test_id(tnhaih5)]
    #[test]
    fn with_no_bead_bound_every_bead_is_another() {
        assert!(!offences("git update-ref refs/heads/spira/sp-mine abc", None, "").is_empty());
    }
}
