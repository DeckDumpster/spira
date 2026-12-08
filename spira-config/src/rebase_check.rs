//! The one merge verdict for a tip against a base. The submit and the dwarf's exit check both
//! ask it, so they cannot disagree on the same tip and base.

#[derive(Debug, PartialEq)]
pub enum Merge {
    Clean,
    Conflict { paths: Vec<String>, text: String },
    Unknown(String),
}

/// Whether `tip` merges onto `base_fq` without a content conflict. `git` runs one git command in
/// the repository and returns its exit code and output.
pub fn merge_onto(git: &dyn Fn(&[&str]) -> (i32, String), base_fq: &str, tip: &str) -> Merge {
    let attr = format!("attr.tree={base_fq}");
    match git(&["-c", &attr, "merge-tree", "--write-tree", base_fq, tip]) {
        (0, _) => Merge::Clean,
        (1, text) => Merge::Conflict {
            paths: conflict_paths(&text),
            text,
        },
        (_, out) => Merge::Unknown(out),
    }
}

/// What two waiting tips make of each other, judged against `base_fq`.
#[derive(Debug, PartialEq, Clone)]
pub enum Pair {
    Disjoint,
    Merge,
    Conflict { paths: Vec<String> },
    Contains { outer: String, inner: String },
    Unknown(String),
}

pub fn changed_paths(
    git: &dyn Fn(&[&str]) -> (i32, String),
    base_fq: &str,
    tip: &str,
) -> Result<Vec<String>, String> {
    let (code, out) = git(&["merge-base", base_fq, tip]);
    if code != 0 {
        return Err(format!("merge-base {base_fq} {tip}: {}", out.trim()));
    }
    let from = out.trim().to_string();
    let (code, out) = git(&["diff", "--name-only", "--no-renames", &from, tip]);
    if code != 0 {
        return Err(format!("diff {from} {tip}: {}", out.trim()));
    }
    Ok(out.lines().map(String::from).collect())
}

fn merged_tree(
    git: &dyn Fn(&[&str]) -> (i32, String),
    base_fq: &str,
    tip: &str,
) -> Result<(String, Vec<String>), String> {
    let attr = format!("attr.tree={base_fq}");
    let (code, out) = git(&["-c", &attr, "merge-tree", "--write-tree", base_fq, tip]);
    let tree = out.lines().next().unwrap_or("").trim().to_string();
    if code > 1 || tree.len() < 40 {
        return Err(format!("merge-tree {base_fq} {tip}: {}", out.trim()));
    }
    Ok((
        tree,
        if code == 1 {
            conflict_paths(&out)
        } else {
            Vec::new()
        },
    ))
}

/// The verdict for two waiting tips, in the cut's own order: `a` merged onto `base_fq`, then `b`
/// onto that. A path that already conflicts with `base_fq` on either tip alone is the landing
/// ref's conflict, not the pair's, and is never reported here. A git failure is `Unknown`.
pub fn pair(git: &dyn Fn(&[&str]) -> (i32, String), base_fq: &str, a: &str, b: &str) -> Pair {
    let (pa, pb) = match (
        changed_paths(git, base_fq, a),
        changed_paths(git, base_fq, b),
    ) {
        (Ok(pa), Ok(pb)) => (pa, pb),
        (Err(e), _) | (_, Err(e)) => return Pair::Unknown(e),
    };
    if !pa.iter().any(|p| pb.contains(p)) {
        return Pair::Disjoint;
    }
    for (outer, inner) in [(b, a), (a, b)] {
        match git(&["merge-base", "--is-ancestor", inner, outer]) {
            (0, _) => {
                return Pair::Contains {
                    outer: outer.to_string(),
                    inner: inner.to_string(),
                }
            }
            (1, _) => {}
            (_, out) => {
                return Pair::Unknown(format!(
                    "merge-base --is-ancestor {inner} {outer}: {}",
                    out.trim()
                ))
            }
        }
    }
    let ((tree_a, own_a), (_, own_b)) =
        match (merged_tree(git, base_fq, a), merged_tree(git, base_fq, b)) {
            (Ok(x), Ok(y)) => (x, y),
            (Err(e), _) | (_, Err(e)) => return Pair::Unknown(e),
        };
    let (code, out) = git(&[
        "-c",
        "user.name=pair",
        "-c",
        "user.email=pair@localhost",
        "commit-tree",
        &tree_a,
        "-p",
        base_fq,
        "-p",
        a,
        "-m",
        "pair",
    ]);
    if code != 0 {
        return Pair::Unknown(format!("commit-tree {tree_a}: {}", out.trim()));
    }
    let (_, paths) = match merged_tree(git, out.trim(), b) {
        Ok(x) => x,
        Err(e) => return Pair::Unknown(e),
    };
    let paths: Vec<String> = paths
        .into_iter()
        .filter(|p| !own_a.contains(p) && !own_b.contains(p))
        .collect();
    if paths.is_empty() {
        Pair::Merge
    } else {
        Pair::Conflict { paths }
    }
}

/// The paths named by the `CONFLICT` lines of a merge-tree output.
pub fn conflict_paths(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| l.starts_with("CONFLICT"))
        .filter_map(|l| {
            if let Some((_, p)) = l.split_once("Merge conflict in ") {
                return Some(p.trim());
            }
            let rest = l.split_once("): ")?.1;
            rest.split_once(" deleted in ")
                .or_else(|| rest.split_once(" renamed "))
                .map(|(p, _)| p.trim())
        })
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn run(code: i32, out: &str) -> (Merge, Vec<String>) {
        let argv = RefCell::new(Vec::new());
        let m = merge_onto(
            &|a: &[&str]| {
                *argv.borrow_mut() = a.iter().map(|s| s.to_string()).collect();
                (code, out.to_string())
            },
            "base1",
            "tip1",
        );
        (m, argv.into_inner())
    }

    #[test_id(tw0ia8c)]
    #[test]
    fn exit_one_is_a_conflict_naming_its_paths() {
        let out = "t\n\nAuto-merging x\nCONFLICT (content): Merge conflict in state-store-sqlite/src/lib.rs\n";
        let (m, _) = run(1, out);
        assert_eq!(
            m,
            Merge::Conflict {
                paths: vec!["state-store-sqlite/src/lib.rs".into()],
                text: out.into()
            }
        );
    }

    #[test_id(ta960zb)]
    #[test]
    fn exit_zero_is_clean() {
        assert_eq!(run(0, "tree\n").0, Merge::Clean);
    }

    #[test_id(tk2sknx)]
    #[test]
    fn any_other_exit_is_unknown() {
        assert_eq!(
            run(128, "fatal: bad\n").0,
            Merge::Unknown("fatal: bad\n".into())
        );
    }

    #[test_id(t1goa3d)]
    #[test]
    fn the_argv_is_exactly_the_merge_tree_write_tree_form() {
        let (_, argv) = run(0, "");
        assert_eq!(
            argv,
            [
                "-c",
                "attr.tree=base1",
                "merge-tree",
                "--write-tree",
                "base1",
                "tip1"
            ]
        );
    }

    #[test_id(tju01nz)]
    #[test]
    fn conflict_paths_are_read_from_conflict_lines_only() {
        let text = "Auto-merging x\nCONFLICT (content): Merge conflict in deploy/ci.sh\nCONFLICT (add/add): Merge conflict in a/__init__.py\nCONFLICT (modify/delete): gone.rs deleted in HEAD and modified in b.\nnot a CONFLICT line\n";
        assert_eq!(
            conflict_paths(text),
            ["deploy/ci.sh", "a/__init__.py", "gone.rs"]
        );
        assert!(conflict_paths("clean\n").is_empty());
    }

    #[test_id(tg7c2nr)]
    #[test]
    fn two_hundred_conflicting_paths_are_all_read() {
        let text: String = (0..200)
            .map(|i| format!("CONFLICT (content): Merge conflict in f{i}.rs\n"))
            .collect();
        assert_eq!(conflict_paths(&text).len(), 200);
    }
}
