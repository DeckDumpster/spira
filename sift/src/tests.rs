use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use super::*;

#[derive(Default)]
struct Fake {
    base: Option<String>,
    conflicts: BTreeMap<String, Vec<String>>,
    patch: BTreeMap<String, String>,
    stacked: BTreeMap<String, Vec<String>>,
    states: BTreeMap<String, String>,
    target_gaps: BTreeMap<String, String>,
    identity: BTreeMap<String, Result<String, String>>,
    broken: Vec<String>,
    merges: Cell<u32>,
}

impl Probe for Fake {
    fn base(&self) -> Result<String, String> {
        self.base.clone().ok_or_else(|| "no base".to_string())
    }
    fn merge(&self, tip: &str) -> Result<Merge, String> {
        self.merges.set(self.merges.get() + 1);
        if self.broken.iter().any(|b| b == tip) {
            return Err("git exploded".into());
        }
        Ok(match self.conflicts.get(tip) {
            Some(f) => Merge::Conflict(f.clone()),
            None => Merge::Clean(format!("merged-{tip}")),
        })
    }
    fn patch_id(&self, tip: &str) -> Result<String, String> {
        Ok(self
            .patch
            .get(tip)
            .cloned()
            .unwrap_or_else(|| format!("p-{tip}")))
    }
    fn stacked_on(&self, id: &str, _: &str) -> Result<Vec<String>, String> {
        Ok(self.stacked.get(id).cloned().unwrap_or_default())
    }
    fn state(&self, id: &str) -> Result<String, String> {
        self.states
            .get(id)
            .cloned()
            .ok_or_else(|| "unknown".to_string())
    }
    fn target_gap(&self, id: &str) -> Result<Option<String>, String> {
        Ok(self.target_gaps.get(id).cloned())
    }
    fn identity_gap(&self, tip: &str) -> Result<Option<String>, String> {
        self.identity
            .get(tip)
            .cloned()
            .map_or(Ok(None), |r| r.map(Some))
    }
}

#[derive(Default)]
struct Mem {
    verdicts: RefCell<BTreeMap<(String, String), Verdict>>,
    counts: RefCell<BTreeMap<String, u32>>,
    reported: RefCell<Vec<(String, String)>>,
}

impl Store for Mem {
    fn get(&self, id: &str, tip: &str) -> Option<Verdict> {
        self.verdicts
            .borrow()
            .get(&(id.to_string(), tip.to_string()))
            .cloned()
    }
    fn put(&self, v: &Verdict) -> Result<(), String> {
        self.verdicts
            .borrow_mut()
            .insert((v.id.clone(), v.tip.clone()), v.clone());
        Ok(())
    }
    fn send_backs(&self, id: &str) -> u32 {
        self.counts.borrow().get(id).copied().unwrap_or(0)
    }
    fn record_screened(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn record_send_back(&self, id: &str, _: &str, _: &str) -> Result<u32, String> {
        let mut c = self.counts.borrow_mut();
        let n = c.entry(id.to_string()).or_insert(0);
        *n += 1;
        Ok(*n)
    }
    fn first_cap_report(&self, id: &str, tip: &str) -> bool {
        let k = (id.to_string(), tip.to_string());
        let seen = self.reported.borrow().contains(&k);
        self.reported.borrow_mut().push(k);
        !seen
    }
}

#[derive(Default)]
struct Rec {
    log: Vec<String>,
    fail_note: bool,
}

impl Acts for Rec {
    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        if self.fail_note {
            return Err("bead.sh down".into());
        }
        self.log.push(format!("note {id}: {text}"));
        Ok(())
    }
    fn gate_red(&mut self, id: &str, tip: &str, reason: &str) -> Result<(), String> {
        self.log.push(format!("red {id} {tip} {reason}"));
        Ok(())
    }
    fn send_back(&mut self, id: &str, tip: &str, text: &str) -> Result<(), String> {
        self.log.push(format!("send-back {id} {tip}: {text}"));
        Ok(())
    }
    fn supersede(&mut self, id: &str, keeper: &str) -> Result<(), String> {
        self.log.push(format!("supersede {id} by {keeper}"));
        Ok(())
    }
    fn pass(&mut self, id: &str, tip: &str) -> Result<(), String> {
        self.log.push(format!("pass {id} {tip}"));
        Ok(())
    }
    fn tell(&mut self, msg: &str) {
        self.log.push(format!("tell {msg}"));
    }
}

fn c(id: &str) -> Candidate {
    Candidate {
        id: id.into(),
        tip: format!("t-{id}"),
    }
}

fn fake() -> Fake {
    Fake {
        base: Some("b1".into()),
        ..Default::default()
    }
}

fn reds(r: &Rec) -> Vec<&String> {
    r.log.iter().filter(|l| l.starts_with("red ")).collect()
}

#[test_id(txxa82d)]
#[test]
fn a_conflict_alone_passes_the_screen_calls_no_rebase_and_writes_no_gate_red() {
    let mut r = Rec::default();
    let m = Mem::default();
    let o = screen(&conflicted(), &m, &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(
        (o.pass.as_slice(), o.sent_back.len()),
        (&["a".to_string(), "b".to_string()][..], 0)
    );
    assert!(
        reds(&r).is_empty() && !r.log.iter().any(|l| l.starts_with("note ")),
        "{:?}",
        r.log
    );
    assert_eq!(passes(&r), ["pass a t-a", "pass b t-b"]);
    assert_eq!(
        m.get("a", "t-a").unwrap().conflict,
        Some(vec!["x.rs".to_string()]),
        "the verdict keeps the conflict for the cut"
    );
}

fn conflicted() -> Fake {
    let mut f = fake();
    f.conflicts.insert("t-a".into(), vec!["x.rs".into()]);
    f
}

#[test_id(tzvvpqa)]
#[test]
fn the_evidence_note_is_written_before_the_gate_red() {
    let mut f = fake();
    f.target_gaps.insert("a".into(), "x.rs".into());
    let mut r = Rec::default();
    screen(&f, &Mem::default(), &mut r, &[c("a")], &[]);
    let note = r
        .log
        .iter()
        .position(|l| l.starts_with("note a: ") && l.contains("x.rs"))
        .unwrap();
    let red = r.log.iter().position(|l| l.starts_with("red a")).unwrap();
    assert!(note < red);
}

#[test_id(tlj4xry)]
#[test]
fn the_send_back_fact_carries_the_note_and_follows_the_gate_red() {
    let mut f = fake();
    f.target_gaps.insert("a".into(), "x.rs".into());
    let mut r = Rec::default();
    screen(&f, &Mem::default(), &mut r, &[c("a")], &[]);
    let red = r.log.iter().position(|l| l.starts_with("red a")).unwrap();
    let fact = r
        .log
        .iter()
        .position(|l| {
            l.starts_with("send-back a t-a: Sift (pre-round screen)") && l.contains("x.rs")
        })
        .unwrap();
    assert!(red < fact, "{:?}", r.log);
}

#[test_id(t89dne4)]
#[test]
fn no_note_means_no_send_back_and_the_candidate_stays_out_of_the_cut() {
    let mut f = fake();
    f.target_gaps.insert("a".into(), "x.rs".into());
    let mut r = Rec {
        fail_note: true,
        ..Default::default()
    };
    let s = Mem::default();
    let o = screen(&f, &s, &mut r, &[c("a")], &[]);
    assert!(reds(&r).is_empty());
    assert_eq!((o.held, o.pass), (vec!["a".to_string()], vec![]));
    assert_eq!(s.send_backs("a"), 0);
}

#[test_id(tgblu5x)]
#[test]
fn a_duplicate_is_superseded_by_the_smallest_id_and_an_open_round_member_keeps() {
    let mut f = fake();
    f.patch.insert("t-a".into(), "same".into());
    f.patch.insert("t-b".into(), "same".into());
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(
        (o.pass, o.superseded),
        (vec!["a".to_string()], vec!["b".to_string()])
    );
    assert!(r.log.contains(&"supersede b by a".to_string()));

    let mut f = fake();
    f.patch.insert("t-a".into(), "same".into());
    f.patch.insert("t-z".into(), "same".into());
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a")], &[c("z")]);
    assert_eq!(o.superseded, ["a"]);
    assert!(r.log.contains(&"supersede a by z".to_string()));
}

#[test_id(t2p94by)]
#[test]
fn stacked_on_a_bead_in_rework_is_sent_back_naming_it_but_a_live_prerequisite_is_not() {
    let mut f = fake();
    f.stacked.insert("a".into(), vec!["sp-x".into()]);
    f.stacked.insert("b".into(), vec!["sp-y".into()]);
    f.states.insert("sp-x".into(), "REWORK".into());
    f.states.insert("sp-y".into(), "SUBMITTED".into());
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(
        (o.pass, o.sent_back),
        (vec!["b".to_string()], vec!["a".to_string()])
    );
    assert!(r
        .log
        .iter()
        .any(|l| l.starts_with("note a:") && l.contains("sp-x")));
}

#[test_id(t8129we)]
#[test]
fn a_verdict_is_cached_by_tip_until_the_base_moves() {
    let f = fake();
    let s = Mem::default();
    let mut r = Rec::default();
    screen(&f, &s, &mut r, &[c("a")], &[]);
    screen(&f, &s, &mut r, &[c("a")], &[]);
    assert_eq!(f.merges.get(), 1);
    let moved = Fake {
        base: Some("b2".into()),
        ..fake()
    };
    screen(&moved, &s, &mut r, &[c("a")], &[]);
    assert_eq!(moved.merges.get(), 1);
}

#[test_id(t31aoax)]
#[test]
fn a_cached_stacked_verdict_is_judged_against_the_prerequisites_current_state() {
    let mut f = fake();
    f.stacked.insert("a".into(), vec!["sp-x".into()]);
    f.states.insert("sp-x".into(), "SUBMITTED".into());
    let s = Mem::default();
    let mut r = Rec::default();
    assert_eq!(screen(&f, &s, &mut r, &[c("a")], &[]).pass, ["a"]);
    f.states.insert("sp-x".into(), "REWORK".into());
    assert_eq!(screen(&f, &s, &mut r, &[c("a")], &[]).sent_back, ["a"]);
    assert_eq!(f.merges.get(), 1);
}

#[test_id(twl0w1e)]
#[test]
fn a_vehicle_is_not_stacked_once_its_prerequisite_is_retipped_out_of_rework() {
    let mut f = fake();
    f.stacked.insert("a".into(), vec!["sp-x".into()]);
    f.states.insert("sp-x".into(), "REWORK".into());
    let s = Mem::default();
    let mut r = Rec::default();
    assert_eq!(screen(&f, &s, &mut r, &[c("a")], &[]).sent_back, ["a"]);
    f.states.insert("sp-x".into(), "SUBMITTED".into());
    assert_eq!(screen(&f, &s, &mut r, &[c("a")], &[]).pass, ["a"]);
}

#[test_id(t9j70ar)]
#[test]
fn after_three_send_backs_the_bead_is_excluded_and_the_concierge_told_once() {
    let mut f = fake();
    f.target_gaps.insert("a".into(), "no verdict".into());
    let s = Mem::default();
    s.counts.borrow_mut().insert("a".into(), SEND_BACK_CAP);
    let mut r = Rec::default();
    let o = screen(&f, &s, &mut r, &[c("a")], &[]);
    assert_eq!((o.capped, o.pass), (vec!["a".to_string()], vec![]));
    assert!(reds(&r).is_empty());
    screen(&f, &s, &mut r, &[c("a")], &[]);
    assert_eq!(
        r.log
            .iter()
            .filter(|l| l.starts_with("tell SIFT REPEAT a"))
            .count(),
        1
    );
}

#[test_id(tyuc7o1)]
#[test]
fn a_conflict_past_the_cap_still_passes_and_a_real_finding_is_still_capped() {
    let mut f = conflicted();
    f.target_gaps.insert("b".into(), "no verdict".into());
    let s = Mem::default();
    s.counts.borrow_mut().insert("a".into(), SEND_BACK_CAP);
    s.counts.borrow_mut().insert("b".into(), SEND_BACK_CAP);
    let mut r = Rec::default();
    let o = screen(&f, &s, &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(
        (o.pass, o.capped, o.sent_back),
        (vec!["a".to_string()], vec!["b".to_string()], vec![])
    );
    assert!(reds(&r).is_empty());
}

#[test_id(tsroews)]
#[test]
fn each_send_back_counts_toward_the_cap() {
    let mut f = fake();
    f.target_gaps.insert("a".into(), "no verdict".into());
    let s = Mem::default();
    let mut r = Rec::default();
    screen(&f, &s, &mut r, &[c("a")], &[]);
    assert_eq!(s.send_backs("a"), 1);
}

#[test_id(tr7cvaj)]
#[test]
fn a_screen_that_cannot_run_cuts_the_whole_pool_unfiltered_and_reports_it() {
    let f = Fake::default();
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(o.pass, ["a", "b"]);
    assert!(o.errors[0].contains("unfiltered"));
}

#[test_id(t9szr2w)]
#[test]
fn a_candidate_the_screen_errors_on_gets_no_pass_and_is_named_as_a_fault_with_git_s_words() {
    let mut f = fake();
    f.broken.push("t-a".into());
    f.target_gaps.insert("b".into(), "y".into());
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(
        (o.sifted, o.sent_back),
        (Vec::<String>::new(), vec!["b".to_string()])
    );
    assert_eq!(
        o.faults,
        [Fault {
            id: "a".into(),
            tip: "t-a".into(),
            why: "git exploded".into()
        }]
    );
}

fn commit(dir: &std::path::Path, file: &str) -> String {
    std::fs::write(dir.join(file), file).unwrap();
    testkit::git(dir, &["add", file]);
    testkit::git(dir, &["commit", "-q", "-m", file]);
    testkit::git(dir, &["rev-parse", "HEAD"])
}

/// A probe over a repository whose `feature` branch is one commit off `main`, run with a HOME that
/// holds no git settings, and that branch's tip.
fn homeless(root: &testkit::TempDir) -> (GitProbe, String) {
    let repo = root.path().join("repo");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    testkit::git(root.path(), &["init", "-q", "-b", "main", "repo"]);
    commit(&repo, "base");
    testkit::git(&repo, &["checkout", "-q", "-b", "feature"]);
    let tip = commit(&repo, "work");
    let home = home.to_string_lossy().into_owned();
    let probe = GitProbe {
        repo,
        name: "repo".into(),
        registered: vec![],
        wiki: String::new(),
        identity_projects: String::new(),
        base_ref: "main".into(),
        work: root.path().join("work"),
        state: Box::new(|_| Err("unused".into())),
        shown: Box::new(|_| Err("unused".into())),
        git_name: "pinned".into(),
        git_email: "pinned@spira.invalid".into(),
        git_env: vec![
            ("HOME".into(), home.clone()),
            ("XDG_CONFIG_HOME".into(), home.clone()),
            ("GIT_CONFIG_GLOBAL".into(), format!("{home}/none")),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ],
    };
    (probe, tip)
}

#[test_id(t8c5h2k)]
#[test]
fn the_trial_merge_commits_under_the_configured_identity_with_an_empty_home() {
    let root = testkit::TempDir::new("sift-empty-home");
    let (probe, tip) = homeless(&root);
    let Merge::Clean(sha) = probe.merge(&tip).unwrap() else {
        panic!("the branch merges cleanly");
    };
    assert_eq!(
        testkit::git(
            &probe.repo,
            &["log", "-1", "--format=%an <%ae>|%cn <%ce>", &sha]
        ),
        "pinned <pinned@spira.invalid>|pinned <pinned@spira.invalid>"
    );
}

#[test_id(t3n7qfw)]
#[test]
fn a_failing_git_step_is_noted_at_once_retried_once_and_told_once_for_every_item_it_stopped() {
    let root = testkit::TempDir::new("sift-failing-step");
    let (mut probe, tip) = homeless(&root);
    probe.base_ref = "gone".into();
    let pool: Vec<Candidate> = ["a", "b"]
        .map(|id| Candidate {
            id: id.into(),
            tip: tip.clone(),
        })
        .into();
    let ledger = Ledger::new(root.path());
    let (mut notes, mut mail) = (Vec::new(), Vec::new());
    let mut acts = Rec::default();
    let mut pass = || {
        let todo: Vec<Candidate> = pool
            .iter()
            .filter(|c| !ledger.stopped(&c.id, &c.tip))
            .cloned()
            .collect();
        let out = screen(&probe, &Mem::default(), &mut acts, &todo, &[]);
        ledger
            .record("repo", &out.faults, &[], None, &mut |id, text| {
                notes.push((id.to_string(), text.to_string()));
                Ok(())
            })
            .unwrap();
        ledger
            .tell(&mut |subject, body| {
                mail.push(format!("{subject}\n{body}"));
                Ok(())
            })
            .unwrap();
        (todo.len(), notes.clone(), mail.clone())
    };

    let (tried, notes1, mail1) = pass();
    assert_eq!((tried, notes1.len(), mail1.len()), (2, 2, 0));
    assert!(notes1[0].1.contains("fatal: "), "{}", notes1[0].1);
    let (tried, notes2, mail2) = pass();
    assert_eq!((tried, notes2.len(), mail2.len()), (2, 2, 1));
    assert!(
        mail2[0].contains("a, b") && mail2[0].contains("fatal: ") && mail2[0].contains("rm "),
        "{}",
        mail2[0]
    );
    let (tried, _, mail3) = pass();
    assert_eq!((tried, mail3.len()), (0, 1));
    std::fs::remove_file(root.path().join("sift/faults.json")).unwrap();
    assert_eq!(pass().0, 2, "restarted: both are screened again");
    assert!(
        acts.log.is_empty(),
        "no red and no send-back: {:?}",
        acts.log
    );
}

#[test_id(t9hl62k)]
#[test]
fn the_fixture_round_cuts_the_conflict_supersedes_the_duplicate_and_cuts_the_clean_one() {
    let mut f = fake();
    f.conflicts.insert("t-conflict".into(), vec!["x.rs".into()]);
    f.patch.insert("t-dup".into(), "same".into());
    f.patch.insert("t-alpha".into(), "same".into());
    let pool = [c("alpha"), c("clean"), c("conflict"), c("dup")];
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &pool, &[]);
    let cut = filter(pool.to_vec(), |m| m.id.as_str(), &o);
    assert_eq!(
        cut.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["alpha", "clean", "conflict"]
    );
    assert_eq!(
        (o.sent_back, o.superseded),
        (vec![], vec!["dup".to_string()])
    );
}

#[test_id(tdsaj3v)]
#[test]
fn stacked_ids_come_from_land_subjects_and_bare_ids_but_never_the_beads_own() {
    assert_eq!(
        parse_stacked_id("spira: land sp-abc12 — thing", "sp-me"),
        Some("sp-abc12".into())
    );
    assert_eq!(
        parse_stacked_id("sp-abc.1: thing", "sp-me"),
        Some("sp-abc.1".into())
    );
    assert_eq!(parse_stacked_id("sp-me: thing", "sp-me"), None);
    assert_eq!(parse_stacked_id("fix the thing", "sp-me"), None);
    assert_eq!(parse_stacked_id("sp-abc", "sp-me"), None);
}

fn passes(r: &Rec) -> Vec<&String> {
    r.log.iter().filter(|l| l.starts_with("pass ")).collect()
}

#[test_id(tucpaaa)]
#[test]
fn a_clean_candidate_has_its_pass_recorded_at_its_tip_and_a_red_one_has_none() {
    let mut f = fake();
    f.target_gaps.insert("a".into(), "x.rs".into());
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(passes(&r), ["pass b t-b"]);
    assert_eq!(o.sifted, ["b"]);
}

#[test_id(tuteq4a)]
#[test]
fn a_candidate_the_screen_could_not_judge_records_no_pass() {
    let mut f = fake();
    f.broken.push("t-a".into());
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a")], &[]);
    assert!(passes(&r).is_empty() && o.sifted.is_empty(), "{:?}", r.log);
    let mut none = fake();
    none.base = None;
    let mut r = Rec::default();
    let o = screen(&none, &Mem::default(), &mut r, &[c("a")], &[]);
    assert!(passes(&r).is_empty() && o.sifted.is_empty());
}

#[test_id(tcdw02q)]
#[test]
fn a_moved_tip_is_screened_again_and_judged_on_its_own() {
    let f = fake();
    let store = Mem::default();
    let mut r = Rec::default();
    screen(
        &f,
        &store,
        &mut r,
        &[Candidate {
            id: "a".into(),
            tip: "t1".into(),
        }],
        &[],
    );
    let after_first = f.merges.get();
    screen(
        &f,
        &store,
        &mut r,
        &[Candidate {
            id: "a".into(),
            tip: "t1".into(),
        }],
        &[],
    );
    assert_eq!(
        f.merges.get(),
        after_first,
        "the same tip on the same base is not screened twice"
    );
    screen(
        &f,
        &store,
        &mut r,
        &[Candidate {
            id: "a".into(),
            tip: "t2".into(),
        }],
        &[],
    );
    assert_eq!(f.merges.get(), after_first + 1);
    assert_eq!(passes(&r), ["pass a t1", "pass a t1", "pass a t2"]);
}

#[test_id(tlohae1)]
#[test]
fn a_pass_the_store_refuses_is_not_a_sifted_candidate() {
    struct Refusing(Rec);
    impl Acts for Refusing {
        fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
            self.0.note(id, text)
        }
        fn gate_red(&mut self, id: &str, tip: &str, reason: &str) -> Result<(), String> {
            self.0.gate_red(id, tip, reason)
        }
        fn send_back(&mut self, id: &str, tip: &str, text: &str) -> Result<(), String> {
            self.0.send_back(id, tip, text)
        }
        fn supersede(&mut self, id: &str, keeper: &str) -> Result<(), String> {
            self.0.supersede(id, keeper)
        }
        fn pass(&mut self, _: &str, _: &str) -> Result<(), String> {
            Err("tip moved".into())
        }
        fn tell(&mut self, msg: &str) {
            self.0.tell(msg)
        }
    }
    let mut acts = Refusing(Rec::default());
    let o = screen(&fake(), &Mem::default(), &mut acts, &[c("a")], &[]);
    assert!(o.sifted.is_empty() && o.errors.iter().any(|e| e.contains("stays unscreened")));
}

mod machine_tests {
    use crate::machine::{SiftEvent, SiftState, Sifted};
    use crate::{FileStore, Store, SEND_BACK_CAP};
    use testkit::TempDir;

    fn screened() -> SiftEvent {
        SiftEvent::Screened { tip: "t1".into() }
    }
    fn back(n: u32) -> SiftEvent {
        SiftEvent::SentBack {
            n,
            tip: "t1".into(),
            reason: "no-rebase".into(),
        }
    }
    fn capped() -> SiftEvent {
        SiftEvent::Capped { tip: "t1".into() }
    }

    fn at(events: &[SiftEvent]) -> Sifted {
        let mut s = Sifted::new("sp-a");
        for (i, e) in events.iter().enumerate() {
            s.record(e.clone(), i as u64 + 1).unwrap();
        }
        s
    }

    #[test_id(tyc50rc)]
    #[test]
    fn every_legal_move_applies_and_is_recorded() {
        let mut s = Sifted::new("sp-a");
        assert_eq!(s.state(), None);
        assert!(s.record(screened(), 1).unwrap());
        assert_eq!(s.state(), Some(SiftState::Screened));
        for n in 1..=SEND_BACK_CAP {
            assert!(s.record(back(n), 10 + n as u64).unwrap());
            assert_eq!(s.state(), Some(SiftState::SentBack(n)));
        }
        assert!(
            s.record(screened(), 20).unwrap(),
            "a fixed resubmit screens again"
        );
        assert_eq!(s.state(), Some(SiftState::Screened));
        assert_eq!(s.send_backs(), SEND_BACK_CAP);
        assert!(s.record(capped(), 21).unwrap());
        assert_eq!(s.state(), Some(SiftState::Capped));
        assert_eq!(s.events.len(), 1 + SEND_BACK_CAP as usize + 2);
    }

    #[test_id(t6ofaiq)]
    #[test]
    fn an_illegal_move_is_refused_naming_the_state_and_writes_nothing() {
        let cases: Vec<(Vec<SiftEvent>, SiftEvent, &str)> = vec![
            (vec![], back(2), "unrecorded"),
            (vec![], capped(), "unrecorded"),
            (vec![screened()], back(3), "screened"),
            (vec![screened()], capped(), "screened"),
            (vec![back(1)], back(1), "sent_back(1)"),
            (vec![back(1)], capped(), "sent_back(1)"),
            (vec![back(1), back(2), back(3)], back(4), "sent_back(3)"),
            (vec![back(1), back(2), back(3), capped()], back(4), "capped"),
        ];
        for (history, event, state) in cases {
            let mut s = at(&history);
            let before = s.clone();
            let e = s.record(event.clone(), 99).unwrap_err();
            assert!(e.contains(state), "{event:?}: {e}");
            assert_eq!(s, before);
        }
    }

    #[test_id(tht5wi1)]
    #[test]
    fn the_same_event_twice_is_not_a_move() {
        let mut s = at(&[screened()]);
        assert!(!s.record(screened(), 5).unwrap());
        assert_eq!(s.events.len(), 1);
    }

    #[test_id(tmr5xj3)]
    #[test]
    fn the_read_returns_exactly_the_recorded_state() {
        let s = at(&[screened(), back(1), back(2)]);
        let v = s.status_json();
        assert_eq!(v["state"], "sent_back(2)");
        assert_eq!(v["send_backs"], 2);
        assert_eq!(v["events"].as_array().unwrap().len(), 3);
        assert_eq!(Sifted::from_json(&s.to_json().to_string()).unwrap(), s);
        assert_eq!(Sifted::new("sp-b").status_json()["state"], "unrecorded");
    }

    #[test_id(ti8f6r0)]
    #[test]
    fn the_file_store_backs_the_screen_with_events_and_counts_from_them() {
        let t = TempDir::new("sift-events");
        let store = FileStore::new(t.path().to_path_buf());
        assert_eq!(store.send_backs("sp-a"), 0);
        store.record_screened("sp-a", "t1").unwrap();
        assert_eq!(
            store.record_send_back("sp-a", "t1", "no-rebase").unwrap(),
            1
        );
        assert_eq!(
            store.record_send_back("sp-a", "t2", "no-rebase").unwrap(),
            2
        );
        assert_eq!(store.send_backs("sp-a"), 2);
        assert_eq!(
            FileStore::new(t.path().to_path_buf())
                .load("sp-a")
                .unwrap()
                .state(),
            Some(SiftState::SentBack(2))
        );
        assert!(
            !store.first_cap_report("sp-a", "t2"),
            "a bead short of the cap cannot be capped"
        );
        store.record_send_back("sp-a", "t3", "no-rebase").unwrap();
        assert!(store.first_cap_report("sp-a", "t3"));
        assert!(
            !store.first_cap_report("sp-a", "t3"),
            "the same tip is reported once"
        );
        assert!(
            store.first_cap_report("sp-a", "t4"),
            "a new tip is reported again"
        );
        assert_eq!(store.all().len(), 1);
    }

    #[test_id(t7wkwad)]
    #[test]
    fn a_bead_counted_before_events_existed_keeps_its_count() {
        let t = TempDir::new("sift-legacy");
        std::fs::create_dir_all(t.path().join("send-backs")).unwrap();
        std::fs::write(t.path().join("send-backs/sp-old"), "2").unwrap();
        let store = FileStore::new(t.path().to_path_buf());
        assert_eq!(store.send_backs("sp-old"), 2);
        assert_eq!(store.record_send_back("sp-old", "t", "r").unwrap(), 3);
        assert_eq!(store.load("sp-old").unwrap().events.len(), 3);
    }
}

#[test_id(t660jjh)]
#[test]
fn a_target_bead_without_a_follow_on_is_sent_back_and_one_without_a_gap_passes() {
    let mut f = fake();
    f.target_gaps.insert(
        "a".into(),
        "target [x < 1] verdict is SHORT with no follow-on bead or escalation".into(),
    );
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(
        (o.pass.as_slice(), o.sent_back.as_slice()),
        (&["b".to_string()][..], &["a".to_string()][..])
    );
    assert_eq!(reds(&r), ["red a t-a policy-violation"]);
    assert!(r
        .log
        .iter()
        .any(|l| l.starts_with("note a: ") && l.contains("SHORT")));
}

#[test_id(tpgz6z5)]
#[test]
fn a_member_carrying_another_repos_terms_or_an_unconfigured_brain_is_sent_back_naming_why() {
    let mut f = fake();
    f.identity.insert(
        "t-a".into(),
        Ok("web/x.ts:3: 'Zorblax' belongs to beta".into()),
    );
    f.identity
        .insert("t-b".into(), Err("SPIRA_WIKI is empty".into()));
    let s = Mem::default();
    let mut r = Rec::default();
    let o = screen(&f, &s, &mut r, &[c("a"), c("b"), c("c")], &[]);
    assert_eq!(
        (o.sent_back, o.pass),
        (
            vec!["a".to_string(), "b".to_string()],
            vec!["c".to_string()]
        )
    );
    assert!(r
        .log
        .iter()
        .any(|l| l.starts_with("note a:") && l.contains("'Zorblax' belongs to beta")));
    assert!(r.log.iter().any(|l| l.starts_with("note b:")
        && l.contains("identity check refused")
        && l.contains("SPIRA_WIKI")));
}

#[test_id(tyo2z93)]
#[test]
fn an_identity_check_whose_git_diff_timed_out_holds_the_bead_and_never_sends_it_back() {
    let mut f = fake();
    f.identity.insert(
        "t-a".into(),
        Err(format!("{}git diff exited 124: ", crate::INFRA_FAULT)),
    );
    f.identity.insert(
        "t-b".into(),
        Ok("web/x.ts:3: 'Zorblax' belongs to beta".into()),
    );
    let mut r = Rec::default();
    let o = screen(&f, &Mem::default(), &mut r, &[c("a"), c("b")], &[]);
    assert_eq!(o.held, ["a".to_string()]);
    assert_eq!(
        o.sent_back,
        ["b".to_string()],
        "a real mismatch still goes back"
    );
    assert!(o.pass.is_empty());
    assert!(o.errors.iter().any(|e| e.contains("exited 124")));
    assert_eq!(reds(&r), ["red b t-b policy-violation"]);
}

#[test_id(t3a3rhz)]
#[test]
fn a_conflict_files_no_bead_and_writes_nothing_but_its_pass() {
    let mut r = Rec::default();
    screen(&conflicted(), &Mem::default(), &mut r, &[c("a")], &[]);
    assert!(
        r.log
            .iter()
            .all(|l| l.starts_with("pass ") || l.starts_with("tell ")),
        "{:?}",
        r.log
    );
}
