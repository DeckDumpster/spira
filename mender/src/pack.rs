//! The evidence pack: input to the mender, never a verdict.

use crate::signature::Hit;

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct MemberSpec {
    pub bead: String,
    pub tip: String,
    /// The members this one is stacked on.
    #[serde(default)]
    pub stack: Vec<String>,
    /// Present when a mend moved this member from its tip at the cut to `tip`.
    #[serde(default)]
    pub cut_tip: Option<String>,
    #[serde(default)]
    pub moved_by: Option<MovedBy>,
}

/// The mend that last moved a member: its pass and suite, and the mender bead filed for it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct MovedBy {
    pub pass: u32,
    pub suite: String,
    #[serde(default)]
    pub mender: Option<String>,
}

/// One conflicted file the rules left, as the cut quoted it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Hunk {
    pub path: String,
    pub reason: String,
    pub quoted: String,
}

/// A member's merge conflict at the cut: the member, what it conflicts with, and the hunks.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct MergeSpec {
    pub bead: String,
    /// The commit the member's branch merges as second parent.
    pub onto: String,
    pub onto_label: String,
    /// The items the other side's changes belong to.
    #[serde(default)]
    pub onto_beads: Vec<String>,
    #[serde(default)]
    pub hunks: Vec<Hunk>,
}

/// A red GitHub run: the tests it named, which no round here can rerun.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct GithubRed {
    pub tests: Vec<String>,
    /// The members the red names were sent back before this mender was called.
    pub sent_back: bool,
}

/// The failure as the calls states it. Every field is a fact about the pass; nothing in it
/// is the mender's to set.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Spec {
    pub batch: String,
    pub pass: u32,
    pub suite: String,
    pub repo: String,
    pub base: String,
    /// The suite output text itself, never a path.
    pub output: String,
    /// The tree the pass already built, where the mend's checks run.
    #[serde(default)]
    pub tree: Option<String>,
    pub members: Vec<MemberSpec>,
    /// Present when the suite is a member's `merge:<id>` conflict, not a failing suite.
    #[serde(default)]
    pub merge: Option<MergeSpec>,
    /// The directory a rerun request is left in for the round to run.
    #[serde(default)]
    pub probes: Option<String>,
    /// Present for a GitHub batch; `output` then holds the run's failed steps.
    #[serde(default)]
    pub github: Option<GithubRed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub bead: String,
    pub tip: String,
    pub files: Vec<String>,
    pub diff: String,
    pub moved: Option<Moved>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    pub cut_tip: String,
    pub by: MovedBy,
}

impl Moved {
    pub fn of(spec: &MemberSpec) -> Option<Self> {
        Some(Moved {
            cut_tip: spec.cut_tip.clone()?,
            by: spec.moved_by.clone()?,
        })
    }

    fn render(&self, tip: &str) -> String {
        let mender = self.by.mender.as_deref().unwrap_or("mender bead unknown");
        format!(
            "moved from {} to {} by the mend of pass {} {} ({mender})",
            self.cut_tip, tip, self.by.pass, self.by.suite
        )
    }
}

pub struct Pack<'a> {
    pub spec: &'a Spec,
    pub output: &'a str,
    pub hits: &'a [Hit],
    pub members: &'a [Member],
    /// The packages a mend may change: those the members touch and those the red names.
    pub crates: &'a [String],
    pub diff_cap: usize,
}

/// The one `work test` run of a whole crate, unit and integration, that checks a mend of it.
pub fn whole_crate_command(package: &str) -> String {
    format!("work test -p {package} --features integration")
}

pub fn tail(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(max_lines);
    lines[from..].join("\n")
}

fn cut(diff: &str, cap: usize, bead: &str) -> String {
    if diff.len() <= cap {
        return diff.to_string();
    }
    let mut end = cap;
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n... cut at {cap} bytes; the rest: mender diff <spec> {bead}",
        &diff[..end]
    )
}

/// The pack of a merge conflict: the hunks and both sides' diffs, then the beads (appended by the verb).
pub struct MergePack<'a> {
    pub spec: &'a Spec,
    pub merge: &'a MergeSpec,
    pub tip: &'a str,
    pub member_diff: &'a str,
    pub onto_diff: &'a str,
    pub diff_cap: usize,
}

impl MergePack<'_> {
    pub fn render(&self) -> String {
        let (s, m) = (self.spec, self.merge);
        let mut out = format!(
            "# Merge conflict — {} pass {}: {} with {}\n\nResolve as a merge commit on {}'s branch (tip {}) with {} as second parent. Input, not a verdict: if the resolution turns on intent or a physical constraint, return it citing <file>:<line>.\n\n## Conflicted hunks\n",
            s.batch, s.pass, m.bead, m.onto_label, m.bead, self.tip, m.onto
        );
        for h in &m.hunks {
            out.push_str(&format!(
                "\n### {} ({})\n\n```\n{}\n```\n",
                h.path, h.reason, h.quoted
            ));
        }
        out.push_str(&format!(
            "\n## {}'s diff against the merge base\n\n```diff\n{}\n```\n",
            m.bead,
            cut(self.member_diff, self.diff_cap, &m.bead)
        ));
        out.push_str(&format!(
            "\n## The other side's diff ({})\n\n```diff\n{}\n```\n",
            m.onto_label,
            cut(self.onto_diff, self.diff_cap, &m.onto)
        ));
        out
    }
}

impl Pack<'_> {
    pub fn render(&self) -> String {
        let s = self.spec;
        let mut out = format!(
            "# Evidence pack — {} pass {} suite {}\n\n",
            s.batch, s.pass, s.suite
        );
        if let Some(t) = &s.tree {
            out.push_str(&format!("Pass tree (the round's merged tree): {t}\n\n"));
        }
        out.push_str("## Check of a mend\n\n");
        match &s.tree {
            Some(t) => out.push_str(&format!(
                "In your worktree, on the round's tree with the mend merged (name each member branch you mended):\n\n    git checkout -q --detach \"$(git -C {t} rev-parse HEAD)\" && git merge -q --no-edit spira/<bead>\n\n"
            )),
            None => out.push_str("In your worktree, with the mended tip checked out.\n\n"),
        }
        match crate::probe::check_command(&s.output) {
            Some(c) => out.push_str(&format!(
                "Then one run of the tests this red names:\n\n    {c}\n\n"
            )),
            None => out.push_str(
                "The output does not name every failing test's target: run `work test -p <crate> --features integration` for each crate the red names and each the mend touched.\n\n",
            ),
        }
        out.push_str(
            "`outcome mended` is refused for a crate your mend changes unless a green run of the whole crate, unit and integration, on a committed tree carrying every mended tip is on record; the run itself makes the record, and a filtered run makes none. For each crate the mend changes:\n\n",
        );
        for c in self.crates {
            out.push_str(&format!("    {}\n", whole_crate_command(c)));
        }
        if self.crates.is_empty() {
            out.push_str(&format!("    {}\n", whole_crate_command("<crate>")));
        }
        out.push('\n');
        out.push_str(
            "Input, not a verdict: disagree with any of it.\n\n## Suite output (tail)\n\n```\n",
        );
        // A GitHub red is already cut to size, and its traceback is early in it.
        match &s.github {
            Some(_) => out.push_str(self.output),
            None => out.push_str(&tail(self.output, 120)),
        }
        out.push_str("\n```\n\n## Environment signatures\n\n");
        if self.hits.is_empty() {
            out.push_str("none found in the output\n");
        }
        for h in self.hits {
            out.push_str(&format!(
                "- {} at output line {}: {}\n",
                h.name, h.line, h.text
            ));
        }
        out.push_str("\n## Members\n\n");
        for m in self.members {
            out.push_str(&format!(
                "- {} @ {}{}: {}\n",
                m.bead,
                m.tip,
                m.moved
                    .as_ref()
                    .map(|v| format!(" ({})", v.render(&m.tip)))
                    .unwrap_or_default(),
                m.files.join(", ")
            ));
        }
        out.push_str("\n## Member diffs\n");
        for m in self.members {
            out.push_str(&format!(
                "\n### {} @ {} ({} files{})\n\n```diff\n{}\n```\n",
                m.bead,
                m.tip,
                m.files.len(),
                m.moved
                    .as_ref()
                    .map(|v| format!("; {}", v.render(&m.tip)))
                    .unwrap_or_default(),
                cut(&m.diff, self.diff_cap, &m.bead)
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(bead: &str, files: &[&str]) -> Member {
        Member {
            bead: bead.into(),
            tip: "abc".into(),
            files: files.iter().map(|f| f.to_string()).collect(),
            diff: format!("diff of {bead}"),
            moved: None,
        }
    }

    fn spec() -> Spec {
        Spec {
            batch: "r-1".into(),
            pass: 2,
            suite: "test-x.sh".into(),
            repo: "r".into(),
            base: "main".into(),
            output: "o".into(),
            tree: None,
            members: vec![],
            merge: None,
            probes: None,
            github: None,
        }
    }

    #[test_id(ttsy749)]
    #[test]
    fn the_pack_names_signatures_members_and_every_diff() {
        let ms = [
            member("sp-a", &["spira/lib.sh"]),
            member("sp-b", &["docs/x.md"]),
        ];
        let hits = crate::signature::scan("a\nfork: retry: Resource temporarily unavailable\n");
        let s = spec();
        let text = Pack {
            spec: &s,
            output: "a\nb",
            hits: &hits,
            members: &ms,
            crates: &[],
            diff_cap: 1000,
        }
        .render();
        assert!(text.contains("EAGAIN at output line 2"), "{text}");
        assert!(text.contains("- sp-a @ abc: spira/lib.sh"), "{text}");
        assert!(text.contains("- sp-b @ abc: docs/x.md"), "{text}");
        assert!(
            text.contains("diff of sp-a") && text.contains("diff of sp-b"),
            "{text}"
        );
    }

    #[test_id(teabavc)]
    #[test]
    fn the_pass_tree_is_named_when_the_spec_has_one() {
        let mut s = spec();
        s.tree = Some("pass/tree".into());
        let text = Pack {
            spec: &s,
            output: "",
            hits: &[],
            members: &[],
            crates: &[],
            diff_cap: 10,
        }
        .render();
        assert!(
            text.contains("Pass tree (the round's merged tree): pass/tree"),
            "{text}"
        );
        assert!(
            text.contains("git -C pass/tree rev-parse HEAD)\" && git merge"),
            "{text}"
        );
    }

    #[test_id(tkm9zno)]
    #[test]
    fn a_pack_names_the_tip_a_mend_moved_a_member_from_and_the_mend() {
        let spec_member: MemberSpec = serde_json::from_str(
            r#"{"bead":"sp-b","tip":"t2","cut_tip":"t1","moved_by":{"pass":1,"suite":"unit-tests","mender":"sp-mend1"}}"#,
        )
        .unwrap();
        let mut moved = member("sp-b", &["b.rs"]);
        moved.tip = spec_member.tip.clone();
        moved.moved = Moved::of(&spec_member);
        let ms = [member("sp-a", &["a.rs"]), moved];
        let s = spec();
        let text = Pack {
            spec: &s,
            output: "",
            hits: &[],
            members: &ms,
            crates: &[],
            diff_cap: 1000,
        }
        .render();
        assert!(
            text.contains(
                "- sp-b @ t2 (moved from t1 to t2 by the mend of pass 1 unit-tests (sp-mend1)): b.rs"
            ),
            "{text}"
        );
        assert!(text.contains("- sp-a @ abc: a.rs\n"), "{text}");
        assert!(
            text.contains("### sp-b @ t2 (1 files; moved from t1 to t2"),
            "{text}"
        );
    }

    #[test_id(tahs91m)]
    #[test]
    fn the_output_is_tailed_to_its_last_lines() {
        assert_eq!(tail("1\n2\n3\n4", 2), "3\n4");
    }
    #[test_id(tj5ih72)]
    #[test]
    fn a_merge_pack_prints_the_hunks_and_both_sides_diffs() {
        let mut s = spec();
        s.suite = "merge:sp-a".into();
        let merge = MergeSpec {
            bead: "sp-a".into(),
            onto: "ccc".into(),
            onto_label: "sp-b".into(),
            onto_beads: vec!["sp-b".into()],
            hunks: vec![Hunk {
                path: "src/x.rs".into(),
                reason: "both edit one body".into(),
                quoted: "<<<<<<< a\nmine\n=======\ntheirs\n>>>>>>> b".into(),
            }],
        };
        let text = MergePack {
            spec: &s,
            merge: &merge,
            tip: "aaa",
            member_diff: "+member side",
            onto_diff: "+other side",
            diff_cap: 1000,
        }
        .render();
        for want in [
            "src/x.rs (both edit one body)",
            "<<<<<<< a",
            "+member side",
            "+other side",
            "with sp-b",
            "second parent",
        ] {
            assert!(text.contains(want), "{want} missing: {text}");
        }
    }
}
