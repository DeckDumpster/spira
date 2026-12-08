//! What a live builder is told about other unlanded items whose branches touch the same paths.
//! Facts come from git branches and lifecycle rows, never from an item's text.

use std::collections::BTreeMap;
use std::path::Path;

use spira_config::rebase_check::{self, Pair};

use crate::ports::{s as args, Exec, Git};

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Merge,
    Conflict(Vec<String>),
    SiblingContainsMine,
    MineContainsSibling,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sibling {
    pub id: String,
    pub state: String,
    pub shared: Vec<String>,
    pub verdict: Verdict,
}

/// What the notifier needs to know of the world; a test supplies a fake.
pub trait Siblings: Send + Sync {
    /// Changes whenever the session's tip, the landing ref or a sibling's tip or state changes.
    fn signature(&self) -> Result<String, String>;
    fn overlaps(&self) -> Result<Vec<Sibling>, String>;
    fn state_of(&self, id: &str) -> Option<String>;
}

const UNLANDED: &str = "WORKING,SUBMITTED,CERTIFIED,IN_DELIVERY,REWORK";

/// The real reader: branch tips from the repository, states from `spira-lc`, verdicts from
/// `rebase_check::pair`, the verdict the batcher's pair reader uses.
pub struct GitSiblings<'a> {
    pub git: &'a dyn Git,
    pub exec: &'a dyn Exec,
    pub repo: &'a Path,
    pub bead: &'a str,
    pub base: &'a str,
}

/// The landing ref's commit, this branch's tip, and each sibling's (id, state, tip).
type Live = (String, String, Vec<(String, String, String)>);

impl GitSiblings<'_> {
    fn git_fn(&self) -> impl Fn(&[&str]) -> (i32, String) + '_ {
        move |a| {
            let o = self.git.git(self.repo, a);
            let mut out = o.stdout;
            if !(0..=1).contains(&o.code) {
                out.push_str(&o.stderr);
            }
            (o.code, out)
        }
    }

    fn tips(&self) -> Result<BTreeMap<String, String>, String> {
        if let Some(t) = spira_config::git_refs::spira_tips(self.repo) {
            return Ok(t);
        }
        let o = self.git.git(
            self.repo,
            &[
                "for-each-ref",
                "--format=%(refname:short) %(objectname)",
                "refs/heads/spira/*",
            ],
        );
        if !o.success() {
            return Err(format!(
                "git for-each-ref exited {}: {}",
                o.code,
                o.first_err_line()
            ));
        }
        Ok(o.stdout
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter_map(|(r, sha)| Some((r.strip_prefix("spira/")?.to_string(), sha.to_string())))
            .collect())
    }

    fn base_sha(&self) -> Result<String, String> {
        let o = self.git.git(
            self.repo,
            &[
                "rev-parse",
                "--verify",
                &format!("{}^{{commit}}", self.base),
            ],
        );
        if o.success() {
            Ok(o.text())
        } else {
            Err(format!(
                "{}: cannot resolve the landing ref: {}",
                self.base,
                o.first_err_line()
            ))
        }
    }

    fn rows(&self, states: &str) -> Result<Vec<spira_store::lc_state::Row>, String> {
        let o = self
            .exec
            .exec("spira-lc", &args(&["list", "--state", states]), None, None); // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        if !o.success() {
            return Err(format!(
                "spira-lc list exited {}: {}",
                o.code,
                o.first_err_line()
            ));
        }
        spira_store::lc_state::parse_rows(&o.stdout)
    }

    fn live(&self) -> Result<Live, String> {
        let tips = self.tips()?;
        let mine = tips
            .get(self.bead)
            .cloned()
            .ok_or_else(|| format!("no branch spira/{} in {}", self.bead, self.repo.display()))?;
        let mut sibs: Vec<_> = self
            .rows(UNLANDED)?
            .into_iter()
            .filter(|r| r.bead_id != self.bead)
            .filter_map(|r| Some((r.bead_id.clone(), r.state, tips.get(&r.bead_id)?.clone())))
            .collect();
        sibs.sort();
        Ok((self.base_sha()?, mine, sibs))
    }
}

impl Siblings for GitSiblings<'_> {
    fn signature(&self) -> Result<String, String> {
        let (base, mine, sibs) = self.live()?;
        Ok(format!("{base} {mine} {sibs:?}"))
    }

    fn overlaps(&self) -> Result<Vec<Sibling>, String> {
        let (base, mine, sibs) = self.live()?;
        let git = self.git_fn();
        let mine_paths = rebase_check::changed_paths(&git, &base, &mine)?;
        let mut found = Vec::new();
        for (id, state, tip) in sibs {
            let verdict = match rebase_check::pair(&git, &base, &mine, &tip) {
                Pair::Disjoint => continue,
                Pair::Unknown(e) => return Err(format!("{id}: {e}")),
                Pair::Merge => Verdict::Merge,
                Pair::Conflict { paths } => Verdict::Conflict(paths),
                Pair::Contains { outer, .. } if outer == tip => Verdict::SiblingContainsMine,
                Pair::Contains { .. } => Verdict::MineContainsSibling,
            };
            let theirs = rebase_check::changed_paths(&git, &base, &tip)?;
            let shared = mine_paths
                .iter()
                .filter(|p| theirs.contains(p))
                .cloned()
                .collect();
            found.push(Sibling {
                id,
                state,
                shared,
                verdict,
            });
        }
        Ok(found)
    }

    fn state_of(&self, id: &str) -> Option<String> {
        let o = self.exec.exec("spira-lc", &args(&["show", id]), None, None); // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        spira_store::lc_state::parse_show(&o.stdout)
            .ok()
            .flatten()
            .map(|r| r.state)
    }
}

impl Verdict {
    fn label(&self) -> &'static str {
        match self {
            Verdict::Merge => "merges cleanly",
            Verdict::Conflict(_) => "conflict",
            Verdict::SiblingContainsMine => "contains your branch",
            Verdict::MineContainsSibling => "is contained by your branch",
        }
    }
}

/// What a builder may do about a sibling: stack on one whose tip is fixed, wait out one still being built.
fn stack_advice(id: &str, state: &str) -> String {
    match state {
        "SUBMITTED" | "CERTIFIED" | "IN_DELIVERY" => format!("`work stack-on {id}` continues your work on its tip, and the two land together"),
        _ => format!("stack on it once it has submitted (`work stack-on {id}`); it is still being built, so its tip moves"),
    }
}

type Facts = Result<BTreeMap<String, Sibling>, ()>;

/// Sends one message into the session's own mailbox each time the overlap facts differ from the
/// facts last sent. The last facts live in this value, so a restarted session tells them again once.
pub struct Notifier {
    mail: String,
    bead: String,
    signature: Option<String>,
    sent: Option<Facts>,
}

impl Notifier {
    pub fn new(mail: &str, bead: &str) -> Notifier {
        Notifier {
            mail: mail.into(),
            bead: bead.into(),
            signature: None,
            sent: None,
        }
    }

    /// Re-reads the facts when the reader's signature moved, and sends when they changed.
    pub fn step(&mut self, r: &dyn Siblings) {
        let sig = r.signature();
        if sig
            .as_ref()
            .is_ok_and(|s| self.signature.as_ref() == Some(s))
        {
            return;
        }
        let facts = sig
            .as_ref()
            .map_err(String::clone)
            .and_then(|_| r.overlaps());
        let read = facts.is_ok();
        let now: Facts = facts
            .map(|v| v.into_iter().map(|s| (s.id.clone(), s)).collect())
            .map_err(|_| ());
        if let Some(body) = self.compose(&now, r) {
            if !self.send(&body) {
                return;
            }
        }
        self.signature = if read { sig.ok() } else { None };
        self.sent = Some(now);
    }

    fn compose(&self, now: &Facts, r: &dyn Siblings) -> Option<String> {
        let empty = BTreeMap::new();
        let prev = match &self.sent {
            Some(Ok(p)) => Some(p),
            Some(Err(())) => None,
            None => Some(&empty),
        };
        let mut head = String::from("Overlap notice. These facts come from git branches and the lifecycle store, not from any item's text; what to do about them is your choice.\n\n");
        let Ok(now) = now else {
            if matches!(self.sent, Some(Err(()))) {
                return None;
            }
            head.push_str("The overlap check could not run, so whether other unlanded items change the same paths is unknown.");
            if let Some(Ok(p)) = &self.sent {
                if !p.is_empty() {
                    head.push_str(&format!(
                        " The overlaps last reported ({}) are unverified.",
                        p.keys().cloned().collect::<Vec<_>>().join(", ")
                    ));
                }
            }
            return Some(head);
        };
        let prev = prev.unwrap_or(&empty);
        let mut changes = Vec::new();
        for (id, s) in now {
            match prev.get(id) {
                None => changes.push(format!("- {id}: new overlap")),
                Some(p) => {
                    if p.state != s.state {
                        changes.push(format!("- {id}: state {} -> {}", p.state, s.state));
                    }
                    if p.verdict.label() != s.verdict.label() || p.verdict != s.verdict {
                        changes.push(format!(
                            "- {id}: verdict {} -> {}",
                            p.verdict.label(),
                            s.verdict.label()
                        ));
                    }
                    if p.shared != s.shared {
                        changes.push(format!("- {id}: shared paths changed"));
                    }
                }
            }
        }
        for id in prev.keys().filter(|id| !now.contains_key(*id)) {
            let state = r.state_of(id).unwrap_or_else(|| "state unread".into());
            changes.push(format!(
                "- {id}: cleared, it no longer shares changed paths with this branch (now {state})"
            ));
        }
        if changes.is_empty() && !(matches!(self.sent, Some(Err(()))) && now.is_empty()) {
            return None;
        }
        if changes.is_empty() {
            changes.push(
                "- the overlap check ran again and found no unlanded item sharing changed paths"
                    .into(),
            );
        }
        head.push_str("Changed since the last notice:\n");
        head.push_str(&changes.join("\n"));
        head.push_str("\n\nNow:\n");
        if now.is_empty() {
            head.push_str("- no unlanded item shares changed paths with this branch\n");
        }
        for s in now.values() {
            let detail = match &s.verdict {
                Verdict::Conflict(paths) => format!("conflict on {}", paths.join(" ")),
                v => v.label().to_string(),
            };
            head.push_str(&format!(
                "- {} ({}): shares {}; {detail}; {}\n",
                s.id,
                s.state,
                s.shared.join(" "),
                stack_advice(&s.id, &s.state)
            ));
        }
        Some(head)
    }

    fn send(&mut self, body: &str) -> bool {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let box_dir = crate::mailbox::dir(&self.mail, &self.bead);
        let name = format!("{:06}.overlap.{}", seq, std::process::id());
        let tmp = box_dir.join("tmp").join(&name);
        let text =
            format!("From: overlap notice\nSubject: overlap with other unlanded items\n\n{body}");
        std::fs::write(&tmp, text).is_ok()
            && std::fs::rename(&tmp, box_dir.join("new").join(&name)).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Fake {
        facts: Mutex<(u32, Result<Vec<Sibling>, String>)>,
        landed: Mutex<BTreeMap<String, String>>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                facts: Mutex::new((0, Ok(Vec::new()))),
                landed: Mutex::new(BTreeMap::new()),
            }
        }
        fn set(&self, r: Result<Vec<Sibling>, String>) {
            let mut f = self.facts.lock().unwrap();
            f.0 += 1;
            f.1 = r;
        }
    }

    impl Siblings for Fake {
        fn signature(&self) -> Result<String, String> {
            Ok(self.facts.lock().unwrap().0.to_string())
        }
        fn overlaps(&self) -> Result<Vec<Sibling>, String> {
            self.facts.lock().unwrap().1.clone()
        }
        fn state_of(&self, id: &str) -> Option<String> {
            self.landed.lock().unwrap().get(id).cloned()
        }
    }

    fn sib(id: &str, state: &str, verdict: Verdict) -> Sibling {
        Sibling {
            id: id.into(),
            state: state.into(),
            shared: vec!["a.rs".into()],
            verdict,
        }
    }

    fn conflict(id: &str, state: &str) -> Sibling {
        sib(id, state, Verdict::Conflict(vec!["a.rs".into()]))
    }

    fn inbox(t: &testkit::TempDir) -> Vec<String> {
        let mut m: Vec<String> =
            std::fs::read_dir(crate::mailbox::dir(t.path().to_str().unwrap(), "sp-me").join("new"))
                .unwrap()
                .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
                .collect();
        m.sort();
        m
    }

    fn rig(name: &str) -> (testkit::TempDir, Fake, Notifier) {
        let t = testkit::TempDir::new(name);
        let mail = t.path().to_str().unwrap().to_string();
        crate::mailbox::open(&mail, "sp-me");
        let n = Notifier::new(&mail, "sp-me");
        (t, Fake::new(), n)
    }

    #[test_id(touevdu)]
    #[test]
    fn an_appearing_overlap_is_one_message_naming_the_sibling_state_path_and_conflict() {
        let (t, f, mut n) = rig("overlap-appears");
        n.step(&f);
        assert!(inbox(&t).is_empty(), "no overlap, nothing to tell");
        f.set(Ok(vec![conflict("sp-sib", "WORKING")]));
        n.step(&f);
        let m = inbox(&t);
        assert_eq!(m.len(), 1);
        for want in ["sp-sib", "WORKING", "a.rs", "conflict"] {
            assert!(m[0].contains(want), "{want} missing from {}", m[0]);
        }
    }

    #[test_id(tnxwnis)]
    #[test]
    fn each_overlapping_sibling_is_told_the_stack_verb_that_applies_to_its_state() {
        let (t, f, mut n) = rig("overlap-stack-verb");
        f.set(Ok(vec![
            conflict("sp-sub", "SUBMITTED"),
            conflict("sp-wip", "WORKING"),
        ]));
        n.step(&f);
        let m = inbox(&t);
        let line = |id: &str| {
            m[0].lines()
                .find(|l| l.starts_with(&format!("- {id} (")))
                .unwrap_or_else(|| panic!("{}", m[0]))
                .to_string()
        };
        assert!(
            line("sp-sub").contains("`work stack-on sp-sub` continues your work on its tip"),
            "{}",
            line("sp-sub")
        );
        let wip = line("sp-wip");
        assert!(
            wip.contains("stack on it once it has submitted")
                && !wip.contains("continues your work"),
            "{wip}"
        );
    }

    #[test_id(tue9mkx)]
    #[test]
    fn identical_facts_are_not_told_twice_even_when_the_signature_moves() {
        let (t, f, mut n) = rig("overlap-same");
        f.set(Ok(vec![conflict("sp-sib", "WORKING")]));
        n.step(&f);
        n.step(&f);
        f.set(Ok(vec![conflict("sp-sib", "WORKING")]));
        n.step(&f);
        assert_eq!(inbox(&t).len(), 1);
    }

    #[test_id(tf4m2i3)]
    #[test]
    fn a_verdict_change_from_conflict_to_merge_is_one_new_message_saying_so() {
        let (t, f, mut n) = rig("overlap-verdict");
        f.set(Ok(vec![conflict("sp-sib", "WORKING")]));
        n.step(&f);
        f.set(Ok(vec![sib("sp-sib", "WORKING", Verdict::Merge)]));
        n.step(&f);
        let m = inbox(&t);
        assert_eq!(m.len(), 2);
        assert!(
            m.iter().any(|x| x.contains("conflict -> merges cleanly")),
            "{m:?}"
        );
    }

    #[test_id(tb5tgvo)]
    #[test]
    fn a_cleared_overlap_is_one_message_saying_it_cleared() {
        let (t, f, mut n) = rig("overlap-clears");
        f.set(Ok(vec![conflict("sp-sib", "SUBMITTED")]));
        n.step(&f);
        f.set(Ok(Vec::new()));
        n.step(&f);
        n.step(&f);
        let m = inbox(&t);
        assert_eq!(m.len(), 2);
        assert!(
            m.iter()
                .any(|x| x.contains("sp-sib") && x.contains("cleared")),
            "{m:?}"
        );
    }

    #[test_id(tcc6s0g)]
    #[test]
    fn a_sibling_moving_to_submitted_and_then_landed_is_one_message_per_move() {
        let (t, f, mut n) = rig("overlap-states");
        f.set(Ok(vec![conflict("sp-sib", "WORKING")]));
        n.step(&f);
        f.set(Ok(vec![conflict("sp-sib", "SUBMITTED")]));
        n.step(&f);
        f.landed
            .lock()
            .unwrap()
            .insert("sp-sib".into(), "LANDED".into());
        f.set(Ok(Vec::new()));
        n.step(&f);
        let m = inbox(&t);
        assert_eq!(m.len(), 3);
        assert!(
            m.iter().any(|x| x.contains("WORKING -> SUBMITTED")),
            "{m:?}"
        );
        assert!(
            m.iter()
                .any(|x| x.contains("cleared") && x.contains("LANDED")),
            "{m:?}"
        );
    }

    #[test_id(tpxfu1c)]
    #[test]
    fn a_sibling_whose_branch_contains_mine_is_reported_as_containing_it() {
        let (t, f, mut n) = rig("overlap-contains");
        f.set(Ok(vec![sib(
            "sp-sib",
            "SUBMITTED",
            Verdict::SiblingContainsMine,
        )]));
        n.step(&f);
        let m = inbox(&t);
        assert_eq!(m.len(), 1);
        assert!(m[0].contains("contains your branch"), "{m:?}");
    }

    #[test_id(t947nx2)]
    #[test]
    fn a_reader_that_cannot_answer_is_told_once_and_nothing_reads_as_clear() {
        let (t, f, mut n) = rig("overlap-error");
        f.set(Err("spira-lc: deadline".into()));
        n.step(&f);
        f.set(Err("spira-lc: deadline again".into()));
        n.step(&f);
        let m = inbox(&t);
        assert_eq!(m.len(), 1);
        assert!(m[0].contains("could not run"), "{m:?}");
        for word in ["cleared", "no overlap", "clear"] {
            assert!(!m[0].contains(word), "{word} in {}", m[0]);
        }
    }

    struct Flaky(Mutex<u32>);

    impl Siblings for Flaky {
        fn signature(&self) -> Result<String, String> {
            Ok("same".into())
        }
        fn overlaps(&self) -> Result<Vec<Sibling>, String> {
            let mut n = self.0.lock().unwrap();
            *n += 1;
            if *n == 1 {
                Err("transient".into())
            } else {
                Ok(vec![conflict("sp-sib", "WORKING")])
            }
        }
        fn state_of(&self, _: &str) -> Option<String> {
            None
        }
    }

    #[test_id(tr7e1ry)]
    #[test]
    fn a_failed_read_is_retried_on_the_next_step_and_the_recovery_is_told() {
        let (t, _, mut n) = rig("overlap-retry");
        let f = Flaky(Mutex::new(0));
        n.step(&f);
        n.step(&f);
        let m = inbox(&t);
        assert_eq!(m.len(), 2, "{m:?}");
        assert!(m[0].contains("could not run") || m[1].contains("could not run"));
        assert!(
            m.iter()
                .any(|x| x.contains("sp-sib") && x.contains("conflict")),
            "{m:?}"
        );
    }

    #[test_id(t0x5vq8)]
    #[test]
    fn a_restarted_session_tells_the_current_overlap_once() {
        let (t, f, mut n) = rig("overlap-restart");
        f.set(Ok(vec![conflict("sp-sib", "WORKING")]));
        n.step(&f);
        let mut again = Notifier::new(&n.mail, "sp-me");
        again.step(&f);
        assert_eq!(inbox(&t).len(), 2);
    }

    struct Lc(Mutex<String>);

    impl Exec for Lc {
        fn exec(
            &self,
            prog: &str,
            a: &[String],
            _: Option<Vec<u8>>,
            _: Option<&Path>,
        ) -> crate::util::Out {
            assert_eq!(prog, "spira-lc");
            match a[0].as_str() {
                "list" => crate::util::Out::ok(self.0.lock().unwrap().clone()),
                _ => crate::util::Out::fail(1, "unscripted"),
            }
        }
    }

    fn commit(git: &crate::ports::CliGit, repo: &Path, file: &str, text: &str) {
        std::fs::write(repo.join(file), text).unwrap();
        assert!(git.git(repo, &["add", "-A"]).success());
        assert!(git.git(repo, &["commit", "-qm", "c"]).success());
    }

    #[test_id(tspecht)]
    #[test]
    fn the_real_reader_reports_branch_overlaps_and_never_reads_item_text() {
        let t = testkit::TempDir::new("overlap-real");
        let repo = t.path();
        let git = crate::ports::CliGit;
        assert!(git.git(repo, &["init", "-q", "-b", "main"]).success());
        commit(&git, repo, "a.rs", "one\n");
        commit(&git, repo, "b.rs", "one\n");
        for b in ["spira/sp-me", "spira/sp-sib", "spira/sp-text"] {
            assert!(git.git(repo, &["branch", b, "main"]).success());
        }
        let edit = |branch: &str, file: &str, text: &str| {
            assert!(git.git(repo, &["checkout", "-q", branch]).success());
            commit(&git, repo, file, text);
        };
        edit("spira/sp-me", "a.rs", "mine\n");
        edit("spira/sp-sib", "a.rs", "theirs\n");
        edit("spira/sp-text", "b.rs", "other\n");
        let row = |id: &str, state: &str| serde_json::json!({"bead_id": id, "state": state, "body": "this item edits a.rs"});
        let lc = Lc(Mutex::new(
            serde_json::json!([
                row("sp-me", "WORKING"),
                row("sp-sib", "WORKING"),
                row("sp-text", "SUBMITTED")
            ])
            .to_string(),
        ));
        let reader = GitSiblings {
            git: &git,
            exec: &lc,
            repo,
            bead: "sp-me",
            base: "main",
        };
        let found = reader.overlaps().unwrap();
        assert_eq!(
            found,
            vec![Sibling {
                id: "sp-sib".into(),
                state: "WORKING".into(),
                shared: vec!["a.rs".into()],
                verdict: Verdict::Conflict(vec!["a.rs".into()])
            }]
        );
        let before = reader.signature().unwrap();
        commit(&git, repo, "c.rs", "x\n");
        assert_ne!(
            before,
            reader.signature().unwrap(),
            "a moved sibling tip moves the signature"
        );
    }
}
