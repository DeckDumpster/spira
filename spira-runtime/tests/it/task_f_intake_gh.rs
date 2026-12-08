//! Acceptance T1–T6 for `intake.gh`, from its contract
//! (`wiki/projects/spira/designs/tasks/intake-gh.md`, Acceptance) on `TaskRig`. The row is ported
//! (in `tasks::f::TASKS`). T6 runs two virtual days (the contract asks seven).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gh_intake::ports::ExistingIssues;
use runtime::journal::Journal;
use runtime::taskrig::{assert_silent_tick, effects_runnable, TaskRig};
use runtime::StreamKey;
use spira_runtime::tasks::f::intake_gh::*;
use spira_runtime::tasks::{self, f};

const BOGUS: &str = "intake.gh.bogus";
const MODULE: &str = include_str!("../../src/tasks/f/intake_gh.rs");
const LAUNCHERS: &[&str] = &[
    "Command::new",
    "std::process",
    "process::Command",
    "libc::fork",
    "libc::exec",
    "posix_spawn",
    "nix::unistd",
];

fn launcher(code: &str) -> Option<&'static str> {
    LAUNCHERS.iter().copied().find(|l| code.contains(l))
}

fn handler() -> IntakeGh {
    IntakeGh {
        config: BTreeMap::new(),
    }
}

/// Panics with the handler's quarantine message, so an unported `decide` is red in its own words.
fn running(r: &TaskRig) {
    if let Some(p) = r.journal.poisoned(&StreamKey(STREAM.into())).unwrap() {
        panic!("{NAME} was quarantined: {}", p.message);
    }
}

fn issue(n: u64, author: &str) -> GhIssue {
    GhIssue {
        number: n,
        title: format!("issue {n}"),
        body: "b".into(),
        author: author.into(),
        is_pr: false,
        reopened: false,
    }
}

fn snap(issues: Vec<GhIssue>, accept: Vec<Accept>) -> Snapshot {
    Snapshot {
        halted: false,
        targets: vec![Target {
            slug: "o/r".into(),
            bead_repo: "spira".into(),
            root_ok: true,
            existing_issues: Some(ExistingIssues::FromNow),
        }],
        store: vec![KnownRef {
            id: "sp-1".into(),
            ext_ref: "github:o/r#1".into(),
            labels: vec!["spira".into()],
            state: String::new(),
            updated_at: 0,
        }],
        now: 0,
        pages: [("o/r".to_string(), Pages::Issues(issues))].into(),
        accept,
        contributor_hidden: vec![],
        reopens: vec![],
        closed: vec![],
        offline: false,
    }
}

fn rig(seed: u64, world: impl Fn(u64) -> Snapshot + Send + Sync + 'static) -> TaskRig {
    let calls = AtomicU64::new(0);
    let mut r = TaskRig::new(seed, handler().registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(serde_json::to_string(&world(calls.fetch_add(1, Ordering::SeqCst))).unwrap())
        });
    for e in EFFECTS.iter().filter(|e| **e != OBSERVE) {
        r = r.double(e, |i| Ok(i.into()));
    }
    let (_, stream, kind) = IntakeGh::boot();
    r.tick(stream, kind).unwrap();
    r
}

fn wake(r: &mut TaskRig, times: usize) {
    for _ in 0..times {
        r.deliver(STREAM, runtime::event::EventKind::new(TICK, ""))
            .unwrap();
    }
}

#[test_id(tp3effl)]
#[test]
fn t1_the_task_is_registered_boots_and_arms_no_timer_of_its_own() {
    let row = tasks::all()
        .find(|t| t.name == NAME)
        .unwrap_or_else(|| panic!("{NAME} is not in tasks::all()"));
    assert_eq!(row.stream(), STREAM);
    assert!(
        row.period.is_none(),
        "the task runs on a cause, never an interval"
    );
    assert_eq!(row.forge, [runtime::ForgeKind::Issue]);
    let mut r = TaskRig::new(1, handler().registration()).unwrap();
    let (_, stream, kind) = (row.boot)();
    r.tick(stream, kind).unwrap();
    assert_eq!(r.engine().next_timer_at(), None);
}

#[test_id(tgbgyde)]
#[test]
fn t2_an_idle_tick_journals_nothing_and_asks_only_for_its_probe() {
    let mut r = rig(1, |_| snap(vec![issue(1, "ryan")], vec![]));
    running(&r);
    assert_silent_tick(&mut r, STREAM);
    running(&r);
}

#[test_id(ta11gl7)]
#[test]
fn t3_every_legal_transition_is_taken_and_an_illegal_one_is_refused_naming_the_state() {
    for t in TRANSITIONS {
        assert_eq!(step(t.from, t.on), Ok(t.to), "{:?} on {}", t.from, t.on);
    }
    let refused =
        step(IssueState::WorkFiled, "untrusted").expect_err("work-filed never becomes untrusted");
    assert!(refused.contains("WorkFiled"), "{refused}");
}

#[test_id(t4yvpiw)]
#[test]
fn t3_the_carry_read_is_the_carry_recorded() {
    let (next, _, _) = decide(
        &Carry::default(),
        &snap(vec![issue(1, "ryan"), issue(2, "x")], vec![]),
    );
    assert_eq!(
        next.seen.get("o/r"),
        Some(&vec![1, 2]),
        "the first read records the open issues as seen"
    );
    let back: Carry = serde_json::from_str(&serde_json::to_string(&next).unwrap()).unwrap();
    assert_eq!(back, next);
}

#[test_id(txuetfz)]
#[test]
fn t4_every_effect_has_a_real_runner_and_a_sim_double() {
    let row = f::TASKS
        .iter()
        .find(|t| t.name == NAME)
        .expect("the row is ported");
    assert_eq!(
        row.effects, EFFECTS,
        "the row declares the module's effects"
    );
    let real: Vec<&str> = tasks::routes().keys().copied().collect();
    let doubles = sim::doubles::service().names();
    let sim: Vec<&str> = doubles.iter().map(String::as_str).collect();
    assert!(
        effects_runnable(&[BOGUS], &real, &sim).is_err(),
        "the planted {BOGUS} must be refused"
    );
    assert_eq!(effects_runnable(EFFECTS, &real, &sim), Ok(()));
}

#[test_id(ta9w2jo)]
#[test]
fn t4_the_module_launches_no_process() {
    for l in LAUNCHERS {
        assert_eq!(
            launcher(&format!("{l}(\"x\")")),
            Some(*l),
            "the scan must see {l}"
        );
    }
    assert_eq!(launcher(MODULE), None);
}

#[test_id(tucvf48)]
#[test]
fn t5_parity_the_first_read_files_nothing_and_a_trusted_issue_becomes_work() {
    let (seeded, acts, _) = decide(&Carry::default(), &snap(vec![issue(1, "ryan")], vec![]));
    assert!(
        acts.is_empty(),
        "the first read of a slug files nothing: {acts:?}"
    );
    let accepted = vec![Accept {
        slug: "o/r".into(),
        number: 2,
        actor: Some("ryan".into()),
        has_access: true,
        hidden: false,
    }];
    let (_, acts, _) = decide(
        &seeded,
        &snap(vec![issue(1, "ryan"), issue(2, "stranger")], accepted),
    );
    assert_eq!(
        acts.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
        [FILE_WORK, PUBLISH]
    );
    assert!(acts[0].input.contains("github:o/r#2"), "{}", acts[0].input);
}

fn baselined(second: fn(u64) -> Snapshot) -> TaskRig {
    rig(1, move |n| {
        if n == 0 {
            snap(vec![issue(1, "ryan")], vec![])
        } else {
            second(n)
        }
    })
}

fn a_new_issue(_: u64) -> Snapshot {
    snap(vec![issue(1, "ryan"), issue(2, "stranger")], vec![])
}

fn rate_limited_for_hours(_: u64) -> Snapshot {
    Snapshot {
        now: 5 * 3_600,
        pages: [("o/r".to_string(), Pages::RateLimited { reset: 0 })].into(),
        ..snap(vec![], vec![])
    }
}

fn boot_matches(make: impl Fn() -> TaskRig) {
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        make,
        || handler().registration(),
        STREAM,
        runtime::event::EventKind::new(TICK, ""),
    );
}

#[test_id(t1r6yqe)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&baselined(a_new_issue), NAME);
    for k in ["seen/o/r", "last_ok_hour"] {
        assert!(rows.iter().any(|r| r == k), "{k} missing from {rows:?}");
    }
}

#[test_id(torij50)]
#[test]
fn a_boot_files_a_new_issue_rather_than_baselining_it_away() {
    boot_matches(|| baselined(a_new_issue));
}

#[test_id(ttbhrvk)]
#[test]
fn a_boot_keeps_the_last_good_fetch_so_a_long_rate_limit_still_alarms() {
    boot_matches(|| baselined(rate_limited_for_hours));
}

fn trusted(number: u64) -> Accept {
    Accept {
        slug: "o/r".into(),
        number,
        actor: None,
        has_access: true,
        hidden: false,
    }
}

fn a_trusted_issue(_: u64) -> Snapshot {
    snap(vec![issue(1, "ryan"), issue(2, "ryan")], vec![trusted(2)])
}

fn holding(mut world: Snapshot, ext_ref: &str) -> Snapshot {
    world.store.push(KnownRef {
        id: "sp-2".into(),
        ext_ref: ext_ref.into(),
        labels: vec!["spira".into()],
        state: String::new(),
        updated_at: 0,
    });
    world
}

fn asking(numbers: &[u64]) -> Carry {
    serde_json::from_value(
        serde_json::json!({ "seen": { "o/r": [1] }, "filing": { "o/r": numbers } }),
    )
    .unwrap()
}

fn digested(numbers: &[u64]) -> Carry {
    serde_json::from_value(serde_json::json!({ "seen": { "o/r": [1] }, "filing": { "o/r": numbers }, "digested": { "o/r": numbers } })).unwrap()
}

fn names(acts: &[runtime::event::EffectSpec]) -> Vec<&str> {
    acts.iter().map(|a| a.name.as_str()).collect()
}

fn kept(carry: &Carry, field: &str) -> serde_json::Value {
    serde_json::to_value(carry).unwrap()[field]["o/r"].clone()
}

#[test_id(tdc23ek)]
#[test]
fn a_filing_that_failed_is_asked_for_again_and_its_issue_stays_unseen() {
    let mut r = baselined(a_trusted_issue).double(FILE_WORK, |_| {
        Err("could not create a bead for github:o/r#2".into())
    });
    wake(&mut r, 2);
    running(&r);
    let asked = r
        .requested()
        .iter()
        .filter(|q| q.name == FILE_WORK && q.input.contains("github:o/r#2"))
        .count();
    let seen = r
        .journal
        .state()
        .into_iter()
        .find(|((t, k), _)| t == NAME && k == "seen/o/r")
        .map(|(_, v)| v)
        .unwrap();
    assert_eq!(asked, 2, "seen/o/r holds {seen}");
    assert!(!seen.contains('2'), "{seen}");
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&r, NAME);
    assert!(rows.iter().any(|k| k == "filing/o/r"), "{rows:?}");
}

#[test_id(ti5uhnl)]
#[test]
fn a_filing_the_store_holds_settles_without_a_second_bead_or_a_note() {
    for (ext_ref, world) in [
        ("github:o/r#2", a_trusted_issue(0)),
        ("github-untrusted:o/r#2", a_new_issue(0)),
    ] {
        let (next, acts, _) = decide(&asking(&[2]), &holding(world, ext_ref));
        assert!(acts.is_empty(), "{ext_ref}: {:?}", names(&acts));
        assert_eq!(kept(&next, "seen"), serde_json::json!([1, 2]), "{ext_ref}");
        assert_eq!(kept(&next, "filing"), serde_json::Value::Null, "{ext_ref}");
    }
}

#[test_id(tccjvwj)]
#[test]
fn a_failed_untrusted_filing_is_asked_for_again_without_a_second_digest() {
    let (next, acts, _) = decide(&digested(&[2]), &a_new_issue(0));
    assert_eq!(names(&acts), [FILE_UNTRUSTED]);
    assert_eq!(kept(&next, "seen"), serde_json::json!([1]));
    assert_eq!(kept(&next, "filing"), serde_json::json!([2]));
}

#[test_id(t8qn950)]
#[test]
fn an_issue_closed_before_its_filing_showed_is_forgotten() {
    let world = snap(vec![issue(1, "ryan"), issue(3, "ryan")], vec![trusted(3)]);
    let (next, acts, _) = decide(&asking(&[2, 3]), &world);
    assert_eq!(names(&acts), [FILE_WORK]);
    assert_eq!(kept(&next, "filing"), serde_json::json!([3]));
    assert_eq!(kept(&next, "seen"), serde_json::json!([1]));
}

#[test_id(t4eba0a)]
#[test]
fn a_promotion_whose_work_filing_has_not_shown_is_asked_for_again_beside_its_untrusted_record() {
    let (next, acts, _) = decide(
        &asking(&[2]),
        &holding(a_trusted_issue(0), "github-untrusted:o/r#2"),
    );
    assert_eq!(names(&acts), [CLOSE_PROMOTED, FILE_WORK]);
    assert_eq!(kept(&next, "seen"), serde_json::json!([1]));
    assert_eq!(kept(&next, "filing"), serde_json::json!([2]));
}

/// #2 as the forge lists it, with `spira:accept` on it when `labelled`.
fn listed(labelled: bool) -> Vec<gh_intake::model::GhIssue> {
    let label = if labelled {
        r#"{"name":"spira:accept"}"#
    } else {
        ""
    };
    let page = format!(
        r#"[{{"number":2,"title":"issue 2","body":"b","user":{{"login":"stranger","type":"User"}},"labels":[{label}],"author_association":"NONE"}}]"#
    );
    gh_intake::model::parse_issues_page(page.as_bytes()).unwrap()
}

/// A forge where only `maintainer` has access, and `maintainer` applied the label.
struct Forge(Arc<Mutex<Vec<String>>>);

impl gh_intake::ports::Http for Forge {
    fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        self.0.lock().unwrap().push(url.to_string());
        Ok(match url {
            u if u.contains("/issues/2/events") => (200, br#"[{"event":"labeled","label":{"name":"spira:accept"},"actor":{"login":"maintainer"}}]"#.to_vec()), // not a path: a URL suffix
            u if u.ends_with("/orgs/o/members/maintainer") => (204, vec![]), // not a path: a URL suffix
            _ => (404, vec![]),
        })
    }
}

/// What a probe's reads of the store and the forge came to.
#[derive(Default)]
struct Reads {
    store: Arc<Mutex<Vec<String>>>,
    forge: Arc<Mutex<Vec<String>>>,
}

/// Per tick, how many store lookups and forge calls the probe made.
type Counts = Arc<Mutex<Vec<(usize, usize)>>>;

/// A rig past the baseline whose probe reads #2 through `known_for` and `trust_answers`, from the
/// carried sets it was handed: tick `n` (1 on) is labelled as `labelled(n)` says, and the store
/// holds #2's untrusted record from tick 2. `reads[n - 1]` is what tick `n` asked.
fn probing(labelled: fn(u64) -> bool) -> (TaskRig, Counts) {
    let reads = Counts::default();
    let log = reads.clone();
    let calls = AtomicU64::new(0);
    let r = rig(1, |_| snap(vec![issue(1, "ryan")], vec![])).double(OBSERVE, move |input| {
        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
        let input: serde_json::Value = serde_json::from_str(input).unwrap();
        let carried = |k: &str| {
            input[k]
                .get("o/r")
                .map(|v| serde_json::from_value::<Vec<u64>>(v.clone()).unwrap())
        };
        let (seen, untrusted) = (carried("seen"), carried("untrusted"));
        let asked = Reads::default();
        let record = gh_intake::store::KnownRef {
            id: "sp-u".into(),
            ext_ref: "github-untrusted:o/r#2".into(),
            labels: vec![],
        };
        let by_ref = |r: &str| {
            asked.store.lock().unwrap().push(r.to_string());
            Ok(if n > 1 && r == record.ext_ref {
                vec![record.clone()]
            } else {
                vec![]
            })
        };
        let listed = listed(labelled(n));
        let known = known_for("o/r", &listed, seen.as_ref(), untrusted.as_ref(), &by_ref).unwrap();
        let (accept, _) = trust_answers(
            &Forge(asked.forge.clone()),
            "https://api.example",
            "o/r",
            &listed,
            seen.as_ref(),
            untrusted.as_ref(),
        );
        log.lock().unwrap().push((
            asked.store.lock().unwrap().len(),
            asked.forge.lock().unwrap().len(),
        ));
        let mut world = snap(vec![issue(2, "stranger")], accept);
        world.store.extend(known.into_iter().map(|k| KnownRef {
            id: k.id,
            ext_ref: k.ext_ref,
            labels: k.labels,
            state: String::new(),
            updated_at: 0,
        }));
        Ok(serde_json::to_string(&world).unwrap())
    });
    (r, reads)
}

fn writes(r: &TaskRig) -> Vec<&str> {
    r.requested()
        .iter()
        .map(|q| q.name.as_str())
        .filter(|n| [FILE_WORK, FILE_UNTRUSTED, CLOSE_PROMOTED, DIGEST, NOTE_SEEN].contains(n))
        .collect()
}

#[test_id(tee2zn0)]
#[test]
fn an_accept_label_added_after_the_untrusted_record_showed_promotes_the_issue() {
    let (mut r, _) = probing(|n| n >= 3);
    wake(&mut r, 2);
    running(&r);
    assert_eq!(writes(&r), [FILE_UNTRUSTED, DIGEST]);

    wake(&mut r, 1);

    running(&r);
    let mut promoted = writes(&r).split_off(2);
    promoted.sort_unstable();
    assert_eq!(promoted, [CLOSE_PROMOTED, FILE_WORK]);
}

#[test_id(tla45uj)]
#[test]
fn an_untrusted_issue_left_unlabelled_costs_no_lookup_and_no_trust_answer_once_its_record_shows() {
    let (mut r, reads) = probing(|_| false);
    wake(&mut r, 4);
    running(&r);
    let reads = reads.lock().unwrap();
    assert!(
        reads[0].0 > 0 && reads[0].1 > 0,
        "the counters must see a first sighting: {reads:?}"
    );
    assert_eq!(reads[2..], [(0, 0), (0, 0)], "{reads:?}");
    assert_eq!(writes(&r), [FILE_UNTRUSTED, DIGEST]);
}

fn refused(number: u64) -> Accept {
    Accept {
        slug: "o/r".into(),
        number,
        actor: Some("quiet".into()),
        has_access: false,
        hidden: true,
    }
}

#[test_id(tmwvx0a)]
#[test]
fn a_hidden_accept_actor_is_told_once_from_first_sight_through_an_unanswered_tick() {
    let world = |accept| snap(vec![issue(1, "ryan"), issue(2, "stranger")], accept);
    let (seeded, _, _) = decide(&Carry::default(), &snap(vec![issue(1, "ryan")], vec![]));
    let (mut carry, first, _) = decide(&seeded, &world(vec![refused(2)]));
    assert_eq!(
        names(&first),
        [UNVERIFIABLE, FILE_UNTRUSTED, DIGEST, PUBLISH]
    );
    for accept in [vec![refused(2)], vec![refused(2)], vec![], vec![refused(2)]] {
        let (next, acts, _) = decide(&carry, &holding(world(accept), "github-untrusted:o/r#2"));
        assert!(acts.is_empty(), "{:?}", names(&acts));
        carry = next;
    }
}

#[test_id(t7lgk1e)]
#[test]
fn a_record_carried_from_before_the_untrusted_set_is_still_promoted_by_a_later_label() {
    let old: Carry =
        serde_json::from_value(serde_json::json!({ "seen": { "o/r": [1, 2] } })).unwrap();
    let issues = || vec![issue(1, "ryan"), issue(2, "stranger")];
    let asked = Mutex::new(vec![]);
    let by_ref = |r: &str| {
        asked.lock().unwrap().push(r.to_string());
        let held = r == "github-untrusted:o/r#2";
        Ok(if held {
            vec![gh_intake::store::KnownRef {
                id: "sp-u".into(),
                ext_ref: r.into(),
                labels: vec![],
            }]
        } else {
            vec![]
        })
    };
    known_for("o/r", &listed(false), Some(&vec![2]), None, &by_ref).unwrap();
    assert_eq!(
        *asked.lock().unwrap(),
        ["github-untrusted:o/r#2", "github:o/r#2"],
        "a record found is checked for a promotion"
    );
    let promoted = holding(
        holding(snap(issues(), vec![]), "github-untrusted:o/r#2"),
        "github:o/r#2",
    );
    assert_eq!(
        kept(&decide(&old, &promoted).0, "untrusted"),
        serde_json::json!([]),
        "a promoted record stays out"
    );
    let (settled, acts, _) = decide(
        &old,
        &holding(snap(issues(), vec![]), "github-untrusted:o/r#2"),
    );
    assert!(acts.is_empty(), "{:?}", names(&acts));
    assert_eq!(kept(&settled, "untrusted"), serde_json::json!([2]));

    let accept = Accept {
        slug: "o/r".into(),
        number: 2,
        actor: Some("maintainer".into()),
        has_access: true,
        hidden: false,
    };
    let (_, acts, _) = decide(
        &settled,
        &holding(snap(issues(), vec![accept]), "github-untrusted:o/r#2"),
    );

    assert_eq!(names(&acts), [CLOSE_PROMOTED, FILE_WORK]);
}

#[test_id(t4pd3lv)]
#[test]
fn a_record_closed_through_the_backfill_is_promoted_by_a_label_after_its_reopen() {
    let old: Carry =
        serde_json::from_value(serde_json::json!({ "seen": { "o/r": [1, 2] } })).unwrap();
    let (closed, _, _) = decide(&old, &snap(vec![issue(1, "ryan")], vec![]));
    let reopened = |accept| {
        let issues = vec![
            issue(1, "ryan"),
            GhIssue {
                reopened: true,
                ..issue(2, "stranger")
            },
        ];
        holding(snap(issues, accept), "github-untrusted:o/r#2")
    };
    let (met, acts, _) = decide(&closed, &reopened(vec![]));
    assert!(!names(&acts).contains(&FILE_WORK), "{:?}", names(&acts));
    let accept = Accept {
        slug: "o/r".into(),
        number: 2,
        actor: Some("maintainer".into()),
        has_access: true,
        hidden: false,
    };

    let (_, acts, _) = decide(&met, &reopened(vec![accept]));

    assert!(
        names(&acts).contains(&FILE_WORK) && names(&acts).contains(&CLOSE_PROMOTED),
        "{:?}",
        names(&acts)
    );
}

fn trusted_once_then_not(call: u64) -> Snapshot {
    if call == 1 {
        a_trusted_issue(call)
    } else {
        snap(vec![issue(1, "ryan"), issue(2, "ryan")], vec![])
    }
}

#[test_id(tb310kn)]
#[test]
fn a_failed_work_filing_retried_as_untrusted_is_digested_once() {
    let mut r = baselined(trusted_once_then_not).double(FILE_WORK, |_| {
        Err("could not create a bead for github:o/r#2".into())
    });
    wake(&mut r, 3);
    running(&r);
    assert!(r
        .requested()
        .iter()
        .any(|q| q.name == FILE_UNTRUSTED && q.input.contains("github-untrusted:o/r#2")));
    let digests: Vec<Digest> = r
        .requested()
        .iter()
        .filter(|q| q.name == DIGEST)
        .map(|q| {
            serde_json::from_value(
                serde_json::from_str::<serde_json::Value>(&q.input).unwrap()["act"].clone(),
            )
            .unwrap()
        })
        .collect();
    let [mail] = &digests[..] else {
        panic!("one digest: {digests:?}")
    };
    assert_eq!(
        (
            mail.slug.as_str(),
            mail.items.iter().map(|i| i.0).collect::<Vec<_>>()
        ),
        ("o/r", vec![2])
    );
}

#[test_id(tlhzpu7)]
#[test]
fn a_pending_filing_with_no_digest_on_record_is_digested() {
    let (next, acts, _) = decide(&asking(&[2]), &a_new_issue(0));
    assert_eq!(names(&acts), [FILE_UNTRUSTED, DIGEST]);
    assert_eq!(kept(&next, "digested"), serde_json::json!([2]));
}

#[test_id(t8fmec6)]
#[test]
fn a_digest_is_remembered_through_a_work_retry_and_forgotten_once_the_filing_settles_or_closes() {
    let (promoting, acts, _) = decide(&digested(&[2]), &a_trusted_issue(0));
    assert_eq!(names(&acts), [FILE_WORK]);
    assert_eq!(kept(&promoting, "digested"), serde_json::json!([2]));
    let (_, acts, _) = decide(&promoting, &a_new_issue(0));
    assert_eq!(names(&acts), [FILE_UNTRUSTED]);
    for world in [
        holding(a_new_issue(0), "github-untrusted:o/r#2"),
        snap(vec![issue(1, "ryan")], vec![]),
    ] {
        let (next, _, _) = decide(&digested(&[2]), &world);
        assert_eq!(kept(&next, "digested"), serde_json::Value::Null);
    }
}

#[test_id(tu7wbry)]
#[test]
fn the_digest_record_is_kept_as_rows() {
    let mut r = baselined(a_new_issue);
    wake(&mut r, 1);
    running(&r);
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&r, NAME);
    assert!(rows.iter().any(|k| k == "digested/o/r"), "{rows:?}");
}

/// A store on `path` that answers every ref lookup with `rows` and every create with exit
/// `refusal` and `why` on stderr; each request's argv goes to the returned log.
fn refusing_store(
    path: &std::path::Path,
    rows: &'static str,
    refusal: i32,
    why: &'static str,
) -> Arc<Mutex<Vec<Vec<String>>>> {
    let listener = UnixListener::bind(path).unwrap();
    let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let log = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let head: serde_json::Value = serde_json::from_str(&line).unwrap();
            let argv: Vec<String> = serde_json::from_value(if head.is_array() {
                head.clone()
            } else {
                head["argv"].clone()
            })
            .unwrap();
            let mut body = vec![0; head["len"].as_u64().unwrap_or(0) as usize];
            reader.read_exact(&mut body).unwrap();
            let (code, out, err) = if argv.get(1).map(String::as_str) == Some("create") {
                (refusal, "", why)
            } else {
                (0, rows, "")
            };
            log.lock().unwrap().push(argv);
            write!(
                reader.get_mut(),
                "{}\n{out}{err}",
                serde_json::json!({ "exit_code": code, "len": out.len(), "err_len": err.len() })
            )
            .unwrap();
        }
    });
    asked
}

#[test_id(tv3knwu)]
#[test]
fn a_door_refused_work_filing_succeeds_saying_refused_under_the_skuld_partition() {
    let why = "bead: refusing: a bead for builder must name what to build";
    let dir = testkit::TempDir::new("intake-gh-refused");
    let mut e = spira_runtime::Effects::default();
    e.world.lc_socket = dir.path().join("lc.sock");
    let asked = refusing_store(&e.world.lc_socket, "[]", bead::guard::REFUSED, why);
    let cfg = [
        ("SPIRA_SCOPE_LABEL", "spira"),
        ("SPIRA_SKULD_LABEL", "scribe"),
        ("SPIRA_PLAN_LABEL", "plan"),
        ("SPIRA_GH_INTAKE_PRIORITY", "1"),
    ];
    let filing = Filing {
        title: "t".into(),
        ext_ref: "github:o/r#2".into(),
        bead_repo: "widgets".into(),
        body: "b".into(),
        reopen_of: vec![],
    };
    let input = serde_json::json!({ "cfg": BTreeMap::from(cfg), "act": filing }).to_string();

    let got = run_file_work(
        &e,
        "github:o/r#2",
        &runtime::event::EffectSpec::keyed(FILE_WORK, "github:o/r#2", input, 1_000),
    );

    let answer: serde_json::Value =
        serde_json::from_str(&got.expect("a door refusal is an outcome")).unwrap();
    assert_eq!(answer, serde_json::json!({ "refused": why }));
    let asked = asked.lock().unwrap();
    let create = asked
        .iter()
        .find(|a| a.get(1).map(String::as_str) == Some("create"))
        .unwrap_or_else(|| panic!("{asked:?}"));
    let labels = create
        .iter()
        .position(|a| a == "--labels")
        .map(|i| create[i + 1].as_str());
    assert_eq!(labels, Some("spira,scribe,repo:widgets"), "{create:?}");
    assert!(
        KEYS.contains(&"SPIRA_SKULD_LABEL") && !KEYS.contains(&"SPIRA_PLAN_LABEL"),
        "the label is pinned config: {KEYS:?}"
    );
}

#[test_id(tgv43a2)]
#[test]
fn a_reopen_filing_goes_to_the_store_past_the_settled_beads_it_names() {
    let dir = testkit::TempDir::new("intake-gh-reopen");
    let mut e = spira_runtime::Effects::default();
    e.world.lc_socket = dir.path().join("lc.sock");
    let asked = refusing_store(
        &e.world.lc_socket,
        r#"[{"id":"sp-a","external_ref":"github:o/r#2"}]"#,
        3,
        "no",
    );
    let filing = Filing {
        title: "t".into(),
        ext_ref: "github:o/r#2".into(),
        bead_repo: "widgets".into(),
        body: "b".into(),
        reopen_of: vec!["sp-a".into()],
    };
    let input = serde_json::json!({ "cfg": {}, "act": filing }).to_string();

    let got = run_file_work(
        &e,
        "github:o/r#2@sp-a",
        &runtime::event::EffectSpec::keyed(FILE_WORK, "github:o/r#2@sp-a", input, 1_000),
    );

    assert_eq!(
        got,
        Err("could not create a bead for github:o/r#2: no".to_string())
    );
    assert!(asked
        .lock()
        .unwrap()
        .iter()
        .any(|a| a.get(1).map(String::as_str) == Some("create")));
}

#[test_id(tj7bgsd)]
#[test]
fn a_published_issue_state_is_retained_as_resident_intake_ghs() {
    use runtime::ports::{SeededRng, VirtualClock};
    use spira_pub::{Options, Publisher};
    use spira_runtime::resident_topics::ResidentTopics;
    use testkit::broker::{Broker, Subscriber};
    let broker = Broker::up();
    let fx = spira_runtime::Effects::default();
    let mut options = Options::new(
        broker.socket(),
        Arc::new(VirtualClock::new(0)),
        Box::new(SeededRng::new(1)),
    );
    options.connect_deadline = LONG_CONNECT;
    assert!(fx
        .issue_topics
        .set(Some(ResidentTopics::new(
            Publisher::with("intake.gh", options).unwrap()
        )))
        .is_ok());
    let closed = serde_json::json!({ "state": "CLOSED", "reason": "completed", "commit": "32167012", "pr": 681, "at": 900 });
    let input = serde_json::json!({ "issue/r/7": closed }).to_string();

    run_publish(
        &fx,
        "k",
        &runtime::event::EffectSpec::keyed(PUBLISH, "k", input, 1_000),
    )
    .unwrap();
    fx.issue_topics
        .get()
        .unwrap()
        .as_ref()
        .unwrap()
        .flush(std::time::Duration::from_secs(30))
        .unwrap();
    let held = broker.retained("issue/r/7");
    assert_eq!(held.len(), 1, "nothing retained on issue/r/7");

    let mut later = Subscriber::to_v5(broker.socket(), &["issue/r/7"]);
    let got = later.recv();

    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&held[0].1).unwrap(),
        closed
    );
    let mut stamp = got.user_properties;
    stamp.sort_unstable();
    assert_eq!(
        stamp,
        [
            ("spira-publisher".to_string(), "intake.gh".to_string()),
            ("spira-resident".to_string(), "true".to_string())
        ]
    );
}

const LONG_CONNECT: std::time::Duration = std::time::Duration::from_secs(30);

fn observing(
    socket: &std::path::Path,
    log: spira_pub::Log,
) -> (testkit::TempDir, spira_runtime::Effects) {
    use runtime::ports::{SeededRng, VirtualClock};
    use spira_pub::{Options, Publisher};
    use spira_runtime::resident_topics::ResidentTopics;
    let dir = testkit::TempDir::new("intake-gh-observe");
    std::fs::write(dir.path().join("world.halted"), "").unwrap();
    let mut fx = spira_runtime::Effects::default();
    fx.world.run_dir = dir.path().to_path_buf();
    let mut options = Options::new(
        socket,
        Arc::new(VirtualClock::new(0)),
        Box::new(SeededRng::new(1)),
    );
    options.log = log;
    options.connect_deadline = LONG_CONNECT;
    assert!(fx
        .issue_topics
        .set(Some(ResidentTopics::new(
            Publisher::with("intake.gh", options).unwrap()
        )))
        .is_ok());
    (dir, fx)
}

fn observe(fx: &spira_runtime::Effects) {
    run_observe(
        fx,
        "k",
        &runtime::event::EffectSpec::keyed(OBSERVE, "k", r#"{"cfg":{}}"#, 1_000),
    )
    .unwrap();
}

#[test_id(telc9zv)]
#[test]
fn an_observe_alone_brings_publisher_intake_gh_up() {
    let broker = testkit::broker::Broker::up();
    let (_dir, fx) = observing(broker.socket(), Arc::new(|line| eprintln!("{line}")));

    observe(&fx);
    fx.issue_topics
        .get()
        .unwrap()
        .as_ref()
        .unwrap()
        .flush(std::time::Duration::from_secs(30))
        .unwrap();

    let held = broker.retained("publisher/intake.gh");
    let said: serde_json::Value = serde_json::from_str(
        &held
            .first()
            .expect("nothing retained on publisher/intake.gh")
            .1,
    )
    .unwrap();
    assert_eq!(said["state"].as_str(), Some("up"), "{said}");
}

#[test_id(tyujgpg)]
#[test]
fn with_the_broker_stopped_only_the_first_observe_tries_to_connect() {
    let mut broker = testkit::broker::Broker::up();
    broker.stop();
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let heard = said.clone();
    let (_dir, fx) = observing(
        broker.socket(),
        Arc::new(move |line| heard.lock().unwrap().push(line.to_string())),
    );

    observe(&fx);
    observe(&fx);

    let said = said.lock().unwrap();
    assert_eq!(
        said.iter()
            .filter(|l| l.contains("publish failed (connect)"))
            .count(),
        1,
        "{said:?}"
    );
}
