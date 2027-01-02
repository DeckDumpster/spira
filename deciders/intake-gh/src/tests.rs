use super::*;
use conditions::Watching;
use decider::{Asked, Effect, Facts, Outcome, Request};

const SLUG: &str = "org/repo";
const NOW: u64 = 10_000_000;
const NOW_MS: u64 = NOW * 1_000;
const SCOPE: &str = "scope-from-config";

fn config() -> Config {
    let values = Values::of(KEYS.iter().map(|k| {
        let v = match *k {
            "SPIRA_SCOPE_LABEL" => SCOPE,
            "SPIRA_GH_INTAKE_PRIORITY" => "3",
            _ => "pinned",
        };
        (*k, v)
    }));
    Decide::configure(&values).unwrap()
}

fn target(existing: Option<ExistingIssues>) -> Target {
    Target {
        slug: SLUG.into(),
        bead_repo: "brepo".into(),
        root_ok: true,
        existing_issues: existing,
    }
}

fn issue(number: u64) -> GhIssue {
    GhIssue {
        number,
        title: format!("title {number}"),
        body: "body".into(),
        author: "stranger".into(),
        is_pr: false,
        reopened: false,
    }
}

fn snap(existing: Option<ExistingIssues>, issues: Vec<GhIssue>) -> Snapshot {
    Snapshot {
        halted: false,
        targets: vec![target(existing)],
        store: vec![],
        now: NOW,
        pages: BTreeMap::from([(SLUG.to_string(), Pages::Issues(issues))]),
        accept: vec![],
        contributor_hidden: vec![],
        reopens: vec![],
        closed: vec![],
        unsettled: vec![],
        offline: false,
        read: Default::default(),
        owes: false,
        looked: vec![],
    }
}

fn rate_limited(reset: u64) -> Snapshot {
    let mut s = snap(Some(ExistingIssues::File), vec![]);
    s.pages.insert(SLUG.into(), Pages::RateLimited { reset });
    s
}

fn seen(numbers: &[u64]) -> Carry {
    Carry {
        seen: BTreeMap::from([(SLUG.to_string(), numbers.to_vec())]),
        untrusted: BTreeMap::from([(SLUG.to_string(), vec![])]),
        ..Carry::default()
    }
}

fn accept(number: u64, has_access: bool) -> Accept {
    Accept {
        slug: SLUG.into(),
        number,
        actor: Some("maint".into()),
        has_access,
        hidden: false,
    }
}

fn known(id: &str, ext_ref: &str, state: &str) -> KnownRef {
    KnownRef {
        id: id.into(),
        ext_ref: ext_ref.into(),
        labels: vec![],
        state: state.into(),
        updated_at: 0,
    }
}

fn turn_with(
    event: Event,
    carry: &Carry,
    now_ms: u64,
    facts: Result<&Facts, &str>,
    delivered: &[&str],
) -> Decision<Carry> {
    let delivered: Vec<String> = delivered.iter().map(|d| d.to_string()).collect();
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
        delivered: &delivered,
        carried: carry,
        config: &config(),
    })
}

fn answer(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

/// The turn that follows the observe's answer `s`.
fn observed(carry: &Carry, s: &Snapshot) -> Decision<Carry> {
    let body = serde_json::to_string(s).unwrap();
    let event = answer(OBSERVE, "", Outcome::Succeeded(body));
    turn_with(event, carry, NOW_MS, Ok(&Facts::default()), &[])
}

fn rows_fact(rows: serde_json::Value) -> Facts {
    Facts {
        reads: [(LIFECYCLE.to_string(), rows.to_string())].into(),
        ..Facts::default()
    }
}

fn woke(carry: &Carry, delivered: &[&str]) -> Decision<Carry> {
    turn_with(Event::Woke, carry, NOW_MS, Ok(&Facts::default()), delivered)
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

fn only(d: &Decision<Carry>, name: &str) -> Request {
    let found: Vec<_> = requests(d).into_iter().filter(|r| r.name == name).collect();
    assert_eq!(found.len(), 1, "{name} in {:?}", names(d));
    found[0].clone()
}

fn act<T: serde::de::DeserializeOwned>(r: &Request) -> T {
    serde_json::from_str::<Pinned<T>>(&r.input).unwrap().act
}

fn published(d: &Decision<Carry>) -> Option<&conditions::Change> {
    d.effects.iter().find_map(|e| match e {
        Effect::Publish(c) => Some(c),
        _ => None,
    })
}

fn topics(d: &Decision<Carry>) -> Option<BTreeMap<String, serde_json::Value>> {
    let r = requests(d).into_iter().find(|r| r.name == PUBLISH)?;
    serde_json::from_str(&r.input).ok()
}

fn held_lines(d: &Decision<Carry>) -> Vec<(String, String)> {
    d.carry
        .watch
        .held
        .iter()
        .map(|h| (h.id.clone(), h.line.clone()))
        .collect()
}

#[test_id(txgavwg)]
#[test]
fn a_wake_asks_the_observe_for_the_carry_the_config_and_the_rows_read() {
    let rows = serde_json::json!([{"bead_id": "b-1", "state": "LANDED", "updated_at": "200"}]);
    let carry = Carry {
        open: BTreeMap::from([(SLUG.to_string(), vec![1])]),
        ..seen(&[1])
    };
    let d = turn_with(Event::Woke, &carry, NOW_MS, Ok(&rows_fact(rows)), &["forge:issue:org/repo"]);
    let Effect::Probe(p) = &d.effects[0] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, OBSERVE_DEADLINE_MS));
    let asked: ObserveIn = serde_json::from_str(&p.input).unwrap();
    assert_eq!(asked.cfg["SPIRA_SCOPE_LABEL"], SCOPE);
    assert_eq!((asked.seen, asked.open), (carry.seen.clone(), carry.open.clone()));
    assert!(asked.offline && !asked.catch_up);
    assert_eq!(asked.delivered, BTreeSet::from(["org/repo".to_string()]));
    assert_eq!(asked.rows, [("b-1".to_string(), "LANDED".to_string(), 200)]);
    let asking = Carry { reading: Some(NOW_MS), ..carry };
    assert_eq!((d.carry, d.next_wake_ms), (asking, None));
}

#[test_id(t4cfxp8)]
#[test]
fn no_listing_of_the_stores_items_is_declared_and_the_wakes_that_are_no_store_change_are() {
    let asks = Decide::default().asks;
    let [Ask::Read { fact, argv }] = &asks[..] else {
        panic!("{asks:?}")
    };
    assert_eq!(fact, LIFECYCLE);
    assert_eq!(argv[0], decider::Arg::text("list"));
    assert_eq!(Decide::TOPICS, ["world/state"]);
    assert_eq!(
        Decide::WATCHES,
        [Watch::File(Root::Run, STARTED_FILE), Watch::RepoMap, Watch::ConfigLayers]
    );
}

#[test_id(tfluuqf)]
#[test]
fn a_wake_reads_whole_only_on_a_due_reached_and_a_delivery_reads_the_repository_it_names() {
    let ask = |d: Decision<Carry>| -> ObserveIn {
        let Effect::Probe(p) = &d.effects[0] else {
            panic!()
        };
        serde_json::from_str::<ObserveIn>(&p.input).unwrap()
    };
    let asked = |d: Decision<Carry>| ask(d).offline;
    for delivered in [&[][..], &["store:*"], &["store:planning/sp-1"], &["store:lifecycle/sp-1"]] {
        let said = ask(woke(&Carry::default(), delivered));
        assert!(said.offline && said.delivered.is_empty(), "{delivered:?}");
    }
    let said = ask(woke(
        &Carry::default(),
        &["store:planning/sp-1", "forge:issue:org/a", "forge:issue:org/b"],
    ));
    assert!(said.offline);
    assert_eq!(said.delivered, BTreeSet::from(["org/a".to_string(), "org/b".to_string()]));
    let armed = observed(&Carry::default(), &rate_limited(NOW + 90)).carry;
    let due = armed.look_at.expect("the reset is armed");
    let at = |now| {
        turn_with(Event::Woke, &armed, now, Ok(&Facts::default()), &["store:*"])
    };
    assert!(asked(at(due - 1)));
    assert!(!asked(at(due)));
}

#[test_id(thm54x1)]
#[test]
fn a_read_the_observe_owes_is_asked_once_by_its_own_due_and_not_again_while_that_ask_is_out() {
    let mut owes = snap(Some(ExistingIssues::File), vec![]);
    (owes.offline, owes.owes) = (true, true);
    let armed = observed(&seen(&[]), &owes);
    let due = armed.next_wake_ms.expect("the observe's owed read is armed");
    assert_eq!((armed.carry.owed_at, due), (Some(NOW_MS + 1), NOW_MS + 1));

    let at = |carry: &Carry, now| {
        turn_with(Event::Woke, carry, now, Ok(&Facts::default()), &["store:*"])
    };
    let asked = |d: &Decision<Carry>| -> ObserveIn {
        let Effect::Probe(p) = &d.effects[0] else { panic!("{:?}", d.effects) };
        serde_json::from_str(&p.input).unwrap()
    };
    let early = at(&armed.carry, due - 1);
    assert!(!asked(&early).catch_up);
    assert_eq!(early.next_wake_ms, Some(due), "an earlier wake keeps the due armed");

    let catch_up = at(&armed.carry, due);
    assert!(asked(&catch_up).catch_up && asked(&catch_up).offline);
    let between = at(&catch_up.carry, due + 1);
    assert!(!asked(&between).catch_up);
    let Effect::Probe(offline) = &between.effects[0] else { panic!("{:?}", between.effects) };
    let said = Outcome::Succeeded(serde_json::to_string(&owes).unwrap());
    let event = answer(OBSERVE, &offline.input, said);
    let still_owed = turn_with(event, &between.carry, due + 1, Ok(&Facts::default()), &[]);
    let deadline = due + OBSERVE_DEADLINE_MS;
    assert_eq!((still_owed.carry.owed_at, still_owed.next_wake_ms), (Some(deadline), Some(deadline)));
}

fn woke_at(carry: &Carry, now_ms: u64) -> Decision<Carry> {
    turn_with(Event::Woke, carry, now_ms, Ok(&Facts::default()), &["store:*"])
}

fn asked_by(d: &Decision<Carry>) -> (ObserveIn, String) {
    let Effect::Probe(p) = &d.effects[0] else { panic!("{:?}", d.effects) };
    (serde_json::from_str(&p.input).unwrap(), p.input.clone())
}

#[test_id(ttyxtbb)]
#[test]
fn a_reached_retry_is_taken_once_until_its_read_is_answered_or_overdue() {
    let armed = observed(&seen(&[]), &rate_limited(NOW + 90)).carry;
    let due = armed.look_at.expect("the reset is armed");
    let first = woke_at(&armed, due);
    assert!(!asked_by(&first).0.offline);
    assert!(asked_by(&woke_at(&first.carry, due + 1)).0.offline);
    let overdue = woke_at(&first.carry, due + OBSERVE_DEADLINE_MS);
    assert!(!asked_by(&overdue).0.offline, "an ask never answered holds nothing back");
}

#[test_id(tf7tztp)]
#[test]
fn a_retry_that_fell_due_while_a_catch_up_was_out_is_still_armed_when_it_answers() {
    let mut owes = snap(Some(ExistingIssues::File), vec![]);
    (owes.offline, owes.owes) = (true, true);
    let mut carry = observed(&seen(&[]), &owes).carry;
    let retry = Failing { count: 1, since: 1, why: "boom".into(), due: Some(NOW_MS + 5), ..Failing::default() };
    carry.failing.insert("org/other".into(), retry.clone());
    carry.look_at = retry.due;
    let catch_up = woke_at(&carry, NOW_MS + 1);
    let (ask, input) = asked_by(&catch_up);
    assert!(ask.catch_up);
    let mut read = snap(Some(ExistingIssues::File), vec![]);
    read.targets.push(Target { slug: "org/other".into(), ..target(None) });
    read.offline = true;
    read.read = [SLUG.to_string()].into();
    let said = Outcome::Succeeded(serde_json::to_string(&read).unwrap());
    let answered = turn_with(answer(OBSERVE, &input, said), &catch_up.carry, NOW_MS + 10, Ok(&Facts::default()), &[]);
    assert_eq!(answered.next_wake_ms, Some(NOW_MS + 11));
    assert!(!asked_by(&woke_at(&answered.carry, NOW_MS + 11)).0.offline);
}

#[test_id(ta7q70m)]
#[test]
fn a_retry_read_lost_with_a_stopping_process_is_armed_again() {
    let armed = observed(&seen(&[]), &rate_limited(NOW + 90)).carry;
    let due = armed.look_at.expect("the reset is armed");
    let first = woke_at(&armed, due);
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let event = answer(OBSERVE, &asked_by(&first).1, lost);
    let d = turn_with(event, &first.carry, due + 7, Ok(&Facts::default()), &[]);
    assert_eq!((d.carry.reading, d.next_wake_ms), (None, Some(due + 8)));
}

#[test_id(tr22tqc)]
#[test]
fn a_halted_snapshot_decides_nothing_and_leaves_the_carry() {
    let mut s = snap(Some(ExistingIssues::File), vec![issue(1)]);
    s.accept = vec![accept(1, true)];
    let carry = seen(&[7]);
    assert_eq!(names(&observed(&carry, &s)), [FILE_WORK], "the same read, not halted, files");
    s.halted = true;
    let d = observed(&carry, &s);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, carry);
}

#[test_id(tosq997)]
#[test]
fn a_halted_pass_ends_no_condition_and_keeps_what_was_held() {
    let held = conditions::Standing {
        id: "x".into(),
        subject: "y".into(),
        line: "z".into(),
    };
    let mut carry = seen(&[]);
    carry.watch.held = vec![held.clone()];
    let mut s = snap(Some(ExistingIssues::File), vec![]);
    assert!(observed(&carry, &s).carry.watch.held.is_empty(), "a pass that is not halted ends it");
    s.halted = true;
    let d = observed(&carry, &s);
    assert_eq!(d.carry.watch.held, [held]);
}

#[test_id(tjj6m70)]
#[test]
fn a_target_whose_repo_does_not_resolve_is_refused_files_nothing_and_is_held_on_that_bead_repo() {
    let mut s = snap(Some(ExistingIssues::File), vec![issue(1)]);
    s.targets[0].root_ok = false;
    let d = observed(&Carry::default(), &s);
    assert!(d.effects.iter().all(|e| matches!(e, Effect::Publish(_))), "{:?}", d.effects);
    let lines = held_lines(&d);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, "root/brepo");
    assert!(lines[0].1.starts_with("gh-intake: ") && lines[0].1.contains("brepo"), "{lines:?}");
    let change = published(&d).expect("the condition is published");
    assert_eq!(change.set.keys().collect::<Vec<_>>(), ["brepo"]);
    let mut empty = s.clone();
    empty.targets[0].bead_repo = String::new();
    let d = observed(&Carry::default(), &empty);
    assert_eq!(held_lines(&d)[0].0, format!("root/{SLUG}"));
    assert!(held_lines(&d)[0].1.contains("SPIRA_GH_INTAKE_BEAD_REPO"));
    let mut beside = snap(Some(ExistingIssues::File), vec![issue(1)]);
    beside.accept = vec![accept(1, true)];
    beside.targets.insert(
        0,
        Target {
            slug: "org/unresolved".into(),
            root_ok: false,
            ..target(None)
        },
    );
    beside.pages.insert("org/unresolved".into(), Pages::Issues(vec![issue(2)]));
    let d = observed(&Carry::default(), &beside);
    assert_eq!(names(&d), [FILE_WORK]);
    assert_eq!(held_lines(&d)[0].0, "root/brepo");
    assert!(!d.carry.seen.contains_key("org/unresolved"));
}

#[test_id(tqfyjac)]
#[test]
fn a_first_read_with_no_choice_baselines_nothing_and_holds_the_slug_with_the_command_that_sets_it() {
    let s = snap(None, vec![issue(1), issue(2)]);
    let d = observed(&Carry::default(), &s);
    assert!(requests(&d).is_empty());
    assert!(!d.carry.seen.contains_key(SLUG));
    let lines = held_lines(&d);
    assert_eq!(lines[0].0, "backlog/org/repo");
    assert!(lines[0].1.contains("2 open issue(s)"), "{lines:?}");
    assert!(lines[0].1.contains("spira-config repo set brepo existing-issues"), "{lines:?}");
    let read = observed(&seen(&[]), &snap(None, vec![issue(1)]));
    assert!(held_lines(&read).is_empty());
}

#[test_id(tl3mufm)]
#[test]
fn a_first_read_that_is_from_now_baselines_every_open_issue_without_filing() {
    let s = snap(Some(ExistingIssues::FromNow), vec![issue(2), issue(1)]);
    let d = observed(&Carry::default(), &s);
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(d.carry.seen[SLUG], [1, 2]);
    assert_eq!(d.carry.untrusted[SLUG], Vec::<u64>::new());
}

#[test_id(t91nk0a)]
#[test]
fn a_first_read_that_files_existing_issues_treats_them_as_unseen_and_files_a_trusted_one_as_work() {
    let mut s = snap(Some(ExistingIssues::File), vec![issue(1)]);
    s.accept = vec![accept(1, true)];
    let d = observed(&Carry::default(), &s);
    let work = only(&d, FILE_WORK);
    assert_eq!(work.key, "github:org/repo#1");
    assert_eq!(d.carry.filing[SLUG], [1]);
    assert!(!d.carry.seen[SLUG].contains(&1));
    assert_eq!(names(&d), [FILE_WORK]);
}

#[test_id(t1nwrk4)]
#[test]
fn an_issue_from_a_trusted_author_is_filed_as_work_with_the_config_the_runner_needs() {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(3)]);
    s.accept = vec![accept(3, true)];
    let d = observed(&seen(&[]), &s);
    assert_eq!(names(&d), [FILE_WORK]);
    let work = only(&d, FILE_WORK);
    assert_eq!(work.deadline_ms, 390_000);
    let pinned: Pinned<Filing> = serde_json::from_str(&work.input).unwrap();
    assert_eq!(pinned.cfg["SPIRA_SCOPE_LABEL"], SCOPE);
    assert_eq!(pinned.cfg["SPIRA_GH_INTAKE_PRIORITY"], "3");
    let f = pinned.act;
    assert_eq!(
        (f.ext_ref.as_str(), f.bead_repo.as_str(), f.author.as_str(), f.text.as_str()),
        ("github:org/repo#3", "brepo", "stranger", "body")
    );
    assert!(f.reopen_of.is_empty() && f.reopen.is_none());
    assert_eq!(d.carry.filing[SLUG], [3]);
}

#[test_id(tmizgu2)]
#[test]
fn an_issue_from_an_author_who_cannot_file_work_is_recorded_untrusted_digested_and_told_once() {
    let s = snap(Some(ExistingIssues::FromNow), vec![issue(1), issue(2)]);
    let d = observed(&seen(&[1]), &s);
    assert_eq!(names(&d), [FILE_UNTRUSTED, DIGEST]);
    let digest = only(&d, DIGEST);
    assert_eq!(digest.key, "org/repo/2");
    let said: Digest = act(&digest);
    assert_eq!(said.items, [(2, "stranger".into(), "title 2".into(), "body".into())]);
    let record: Filing = act(&only(&d, FILE_UNTRUSTED));
    assert_eq!((record.ext_ref.as_str(), record.author.as_str()), ("github-untrusted:org/repo#2", "stranger"));
    assert_eq!((d.carry.filing[SLUG].clone(), d.carry.digested[SLUG].clone()), (vec![2], vec![2]));
    let again = observed(&d.carry, &s);
    assert_eq!(names(&again), [FILE_UNTRUSTED]);
}

#[test_id(t8qhs25)]
#[test]
fn a_pull_request_is_never_filed() {
    let mut pr = issue(4);
    let by_a_stranger = snap(Some(ExistingIssues::FromNow), vec![pr.clone()]);
    assert_eq!(names(&observed(&seen(&[]), &by_a_stranger)), [FILE_UNTRUSTED, DIGEST]);
    pr.is_pr = true;
    let d = observed(&seen(&[]), &snap(Some(ExistingIssues::FromNow), vec![pr]));
    assert!(requests(&d).is_empty());
    assert!(d.carry.filing.is_empty());
}

#[test_id(tsrzi62)]
#[test]
fn an_issue_the_store_already_tracks_is_noted_once_and_not_filed_again() {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(5)]);
    s.store = vec![known("b-1", "github:org/repo#5", "WORKING")];
    let d = observed(&seen(&[]), &s);
    assert_eq!(names(&d), [decider::STORE_CALL]);
    let note = only(&d, decider::STORE_CALL);
    assert_eq!(note.key, "b-1/github:org/repo#5");
    assert_eq!(decider::store_argv(&note.input).unwrap(), ["content", "note", "b-1", "--stdin", "--writer", "intake-gh"]);
    let text = decider::store_body(&note.input).unwrap();
    assert!(text.contains("Seen again at intake: github:org/repo#5"), "{text}");
    assert_eq!(d.carry.seen[SLUG], [5]);
    assert!(requests(&observed(&d.carry, &s)).is_empty());
}

#[test_id(t4n91pn)]
#[test]
fn a_promoted_untrusted_record_is_closed_and_its_issue_filed_as_work() {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(6)]);
    s.store = vec![known("u-1", "github-untrusted:org/repo#6", "READY")];
    s.accept = vec![accept(6, true)];
    let mut carry = seen(&[6]);
    carry.untrusted.insert(SLUG.into(), vec![6]);
    let d = observed(&carry, &s);
    assert_eq!(names(&d), [decider::STORE_CALL, FILE_WORK]);
    let close = only(&d, decider::STORE_CALL);
    assert_eq!(close.key, "u-1");
    assert_eq!(
        decider::store_argv(&close.input).unwrap(),
        ["close", "u-1", "--reason-file", "-", "--actor", "gh-intake"]
    );
    assert_eq!(
        decider::store_body(&close.input).unwrap(),
        "Promoted: spira:accept applied by trusted login (maint)"
    );
    assert_eq!(d.carry.filing[SLUG], [6]);
    assert!(!d.carry.seen[SLUG].contains(&6));
    assert!(d.carry.untrusted[SLUG].is_empty());
}

#[test_id(tyxq9jw)]
#[test]
fn an_accept_by_a_login_without_access_leaves_an_untrusted_record_alone() {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(6)]);
    s.store = vec![known("u-1", "github-untrusted:org/repo#6", "READY")];
    let mut carry = seen(&[6]);
    carry.untrusted.insert(SLUG.into(), vec![6]);
    s.accept = vec![accept(6, true)];
    assert_eq!(names(&observed(&carry, &s)), [decider::STORE_CALL, FILE_WORK], "with access it is promoted");
    s.accept = vec![accept(6, false)];
    let d = observed(&carry, &s);
    assert!(requests(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(d.carry.untrusted[SLUG], [6]);
}

#[test_id(tvou4o3)]
#[test]
fn a_hidden_accept_actor_is_told_to_the_operator_once() {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(7)]);
    let mut a = accept(7, false);
    a.hidden = true;
    s.accept = vec![a];
    let d = observed(&seen(&[]), &s);
    let note = only(&d, UNVERIFIABLE);
    assert_eq!(note.key, "org/repo/maint");
    assert_eq!(d.carry.warned[SLUG], [(7, "maint".to_string())]);
    assert!(!names(&observed(&d.carry, &s)).contains(&UNVERIFIABLE));
}

#[test_id(t2fo3e9)]
#[test]
fn an_offline_pass_files_no_untrusted_record_and_keeps_the_ask_standing_and_the_due_it_held() {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(8)]);
    s.offline = true;
    let mut carry = seen(&[]);
    carry.filing.insert(SLUG.into(), vec![8]);
    carry.look_at = Some(NOW_MS + 5_000);
    let d = observed(&carry, &s);
    assert!(requests(&d).is_empty());
    assert_eq!(d.carry.filing[SLUG], [8]);
    assert_eq!(d.carry.last_ok_hour, None);
    assert_eq!((d.carry.look_at, d.next_wake_ms), (Some(NOW_MS + 5_000), Some(NOW_MS + 5_000)));
}

#[test_id(t9fodvx)]
#[test]
fn a_good_read_records_the_hour_of_the_last_success() {
    let d = observed(&Carry::default(), &snap(Some(ExistingIssues::FromNow), vec![]));
    assert_eq!(d.carry.last_ok_hour, Some(NOW / HOUR_S));
}

#[test_id(tyb5gov)]
#[test]
fn a_rate_limited_read_wakes_at_the_reset_and_a_retry_apart_when_it_names_none_ahead() {
    let d = observed(&Carry::default(), &rate_limited(NOW + 90));
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 90_000));
    assert_eq!(d.carry.look_at, d.next_wake_ms);
    assert_eq!(d.carry.last_ok_hour, Some(NOW / HOUR_S));
    assert!(requests(&d).is_empty());
    for reset in [0, NOW - 1] {
        let d = observed(&Carry::default(), &rate_limited(reset));
        assert_eq!(d.next_wake_ms, Some(NOW_MS + decider::RETRY_BASE_MS), "the repo not read is retried");
        assert_eq!(d.carry.look_at, d.next_wake_ms);
    }
}

#[test_id(tnfkyu2)]
#[test]
fn an_alarm_not_yet_raised_pulls_the_next_look_to_the_moment_it_is_due_and_a_raised_one_does_not() {
    let carry = Carry {
        last_ok_hour: Some(NOW / HOUR_S),
        ..Carry::default()
    };
    let due_s = (NOW / HOUR_S) * HOUR_S + text::RATE_LIMIT_ALARM_SECS as u64 + 1 - NOW;
    let d = observed(&carry, &rate_limited(NOW + 100_000));
    assert_eq!(d.next_wake_ms, Some(NOW_MS + due_s * 1_000));
    let raised = Carry {
        last_ok_hour: Some(1),
        ..Carry::default()
    };
    let d = observed(&raised, &rate_limited(NOW + 100_000));
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 100_000 * 1_000));
}

#[test_id(t2vemqx)]
#[test]
fn a_rate_limit_older_than_the_alarm_bound_is_held_naming_the_reset_and_a_recent_one_is_not() {
    let old = Carry {
        last_ok_hour: Some(1),
        ..Carry::default()
    };
    let d = observed(&old, &rate_limited(0));
    let line = &held_lines(&d)[0];
    assert_eq!(line.0, "rate-limit");
    assert!(line.1.contains("rate limit") && line.1.contains("reset unknown"), "{line:?}");
    let recent = Carry {
        last_ok_hour: Some(NOW / HOUR_S),
        ..Carry::default()
    };
    assert!(held_lines(&observed(&recent, &rate_limited(0))).is_empty());
}

#[test_id(t7i8hl0)]
#[test]
fn a_page_that_errored_or_is_missing_leaves_the_slug_untouched_and_a_failed_read_is_retried() {
    let mut s = snap(Some(ExistingIssues::File), vec![]);
    s.pages.insert(SLUG.into(), Pages::Error("boom".into()));
    let carry = seen(&[1]);
    let d = observed(&carry, &s);
    assert!(requests(&d).is_empty());
    assert_eq!(d.carry.seen, carry.seen);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + decider::RETRY_BASE_MS));
    s.pages.clear();
    let d = observed(&carry, &s);
    assert_eq!((d.carry.seen, d.next_wake_ms), (carry.seen, None));
}

#[test_id(tz1ipzo)]
#[test]
fn a_carried_open_number_the_page_lacks_is_retried_until_an_answer_settles_it() {
    let mut carry = seen(&[3]);
    carry.open.insert(SLUG.into(), vec![3]);
    let s = snap(Some(ExistingIssues::FromNow), vec![]);
    let d = observed(&carry, &s);
    assert!(topics(&d).is_none());
    assert_eq!(d.carry.open[SLUG], [3]);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + decider::RETRY_BASE_MS));
    let mut answered = s.clone();
    answered.closed = vec![Closed {
        slug: SLUG.into(),
        number: 3,
        reason: "completed".into(),
        at: 42,
        ..Closed::default()
    }];
    let d = observed(&carry, &answered);
    let said = topics(&d).expect("the close is published");
    assert_eq!(said["issue/brepo/3"]["state"], "CLOSED");
    assert_eq!(said["issue/brepo/3"]["reason"], "completed");
    assert!(d.carry.open[SLUG].is_empty());
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(tlmvv0h)]
#[test]
fn an_issue_that_enters_the_open_set_is_published_on_its_bead_repo_topic_keyed_by_time_and_content() {
    let s = snap(Some(ExistingIssues::FromNow), vec![issue(1), issue(2)]);
    let mut carry = seen(&[1, 2]);
    carry.open.insert(SLUG.into(), vec![1]);
    let d = observed(&carry, &s);
    let said = topics(&d).expect("a publication");
    assert_eq!(said.keys().collect::<Vec<_>>(), ["issue/brepo/2"]);
    assert_eq!(said["issue/brepo/2"]["state"], "OPEN");
    assert_eq!(d.carry.open[SLUG], [1, 2]);
    let publish = only(&d, PUBLISH);
    assert_eq!(publish.deadline_ms, 30_000);
    assert!(publish.key.starts_with(&format!("intake.gh:publish:{NOW}:")), "{}", publish.key);
    assert_eq!(publish.input, serde_json::to_string(&said).unwrap());
    assert!(!publish.input.contains("cfg"), "a publication is not pinned with the config");
}

#[test_id(t91aiht)]
#[test]
fn an_issue_gone_from_github_leaves_the_open_set_without_a_publication() {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![]);
    s.closed = vec![Closed {
        slug: SLUG.into(),
        number: 3,
        gone: true,
        ..Closed::default()
    }];
    let mut carry = seen(&[3]);
    carry.open.insert(SLUG.into(), vec![3]);
    let d = observed(&carry, &s);
    assert!(topics(&d).is_none());
    assert!(d.carry.open[SLUG].is_empty());
}

#[test_id(tgcx9g4)]
#[test]
fn a_reopened_issue_whose_beads_have_settled_is_filed_again_naming_the_earlier_beads() {
    let mut i = issue(9);
    i.reopened = true;
    let mut s = snap(Some(ExistingIssues::FromNow), vec![i]);
    let mut b = known("b-9", "github:org/repo#9", "LANDED");
    b.updated_at = 100;
    s.store = vec![b];
    s.reopens = vec![Reopened {
        slug: SLUG.into(),
        number: 9,
        at: 500,
        at_text: "then".into(),
        actor: "maint".into(),
        has_access: true,
        hidden: false,
        comments: vec![("a".into(), "t".into(), "x".into())],
    }];
    let d = observed(&seen(&[9]), &s);
    let work = only(&d, FILE_WORK);
    assert_eq!(work.key, "github:org/repo#9@b-9");
    let f: Filing = act(&work);
    assert_eq!(f.reopen_of, ["b-9"]);
    assert_eq!(f.author, "maint");
    let note = f.reopen.expect("the reopen is told");
    assert_eq!((note.actor.as_str(), note.at_text.as_str(), note.comments.len()), ("maint", "then", 1));
    assert_eq!(d.carry.filing[SLUG], [9]);
}

fn reopened_nine() -> (Snapshot, Reopened) {
    let mut i = issue(9);
    i.reopened = true;
    let mut s = snap(Some(ExistingIssues::FromNow), vec![i]);
    s.store = vec![known("b-9", "github:org/repo#9", ""), known("b-8", "github:org/repo#9", "")];
    let reopen = Reopened {
        slug: SLUG.into(),
        number: 9,
        at: 500,
        at_text: "then".into(),
        actor: "maint".into(),
        has_access: true,
        hidden: false,
        comments: vec![],
    };
    (s, reopen)
}

fn both_rows(state: &str) -> serde_json::Value {
    serde_json::json!([
        {"bead_id": "b-9", "state": "LANDED", "updated_at": "200"},
        {"bead_id": "b-8", "state": state, "updated_at": "100"},
    ])
}

fn observed_with(carry: &Carry, s: &Snapshot, facts: &Facts) -> Decision<Carry> {
    let event = answer(OBSERVE, "", Outcome::Succeeded(serde_json::to_string(s).unwrap()));
    turn_with(event, carry, NOW_MS, Ok(facts), &[])
}

fn asking(ids: &str) -> Carry {
    Carry { asking: ids.into(), ..seen(&[9]) }
}

#[test_id(t28ls3a)]
#[test]
fn a_reopened_issue_whose_beads_are_all_terminal_in_the_declared_read_is_filed_again_oldest_first() {
    let (mut s, reopen) = reopened_nine();
    s.reopens = vec![reopen];
    let facts = rows_fact(both_rows("DONE"));
    let d = observed_with(&asking("b-8,b-9"), &s, &facts);
    let f: Filing = act(&only(&d, FILE_WORK));
    assert_eq!(f.reopen_of, ["b-8", "b-9"]);
    assert_eq!(d.carry.filing[SLUG], [9]);
}

#[test_id(tc5ayi9)]
#[test]
fn the_turn_that_first_sees_a_reopen_names_none_to_read_files_nothing_and_asks_for_its_own_next_turn() {
    let (mut s, reopen) = reopened_nine();
    let facts = rows_fact(serde_json::json!([]));
    s.reopens = vec![];
    let d = observed_with(&seen(&[9]), &s, &facts);
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert_eq!(d.carry.asking, "b-8,b-9");
    assert_eq!(d.next_wake_ms, Some(NOW_MS));

    let asks = Decide::default().declares().to_vec();
    let own = serde_json::to_string(&d.carry).unwrap();
    let settled = runtime::facts::settle(&asks, Some(&own), |_| None).unwrap();
    let decider::Ask::Read { argv, .. } = &settled.fetch[0] else { panic!("{:?}", settled.fetch) };
    assert_eq!(argv, &["list", "--ids", "b-8,b-9"].map(decider::Arg::text));

    s.reopens = vec![reopen];
    let filed = observed_with(&d.carry, &s, &rows_fact(both_rows("LANDED")));
    assert_eq!(names(&filed), [FILE_WORK]);
    assert_eq!(filed.next_wake_ms, None);
}

#[test_id(t66ilgf)]
#[test]
fn a_reopened_issue_with_a_bead_in_flight_in_the_declared_read_is_tracked() {
    let (s, _) = reopened_nine();
    let d = observed_with(&asking("b-8,b-9"), &s, &rows_fact(both_rows("WORKING")));
    assert!(names(&d).is_empty(), "{:?}", names(&d));
    assert!(d.carry.filing.get(SLUG).is_none_or(|f| f.is_empty()));
}

#[test_id(teblxil)]
#[test]
fn a_failed_declared_read_leaves_the_reopen_for_a_later_turn_and_decides_the_rest() {
    let (mut s, reopen) = reopened_nine();
    s.reopens = vec![reopen];
    let Pages::Issues(page) = s.pages.get_mut(SLUG).unwrap() else { panic!() };
    page.push(issue(10));
    s.accept = vec![accept(10, true)];
    let facts = Facts {
        reads: [(LIFECYCLE.to_string(), "not json".to_string())].into(),
        ..Facts::default()
    };
    let carry = Carry { seen: BTreeMap::from([(SLUG.to_string(), vec![9])]), ..asking("b-8,b-9") };
    let d = observed_with(&carry, &s, &facts);
    let filed: Vec<_> = requests(&d).iter().filter(|r| r.name == FILE_WORK).map(|r| r.key.clone()).collect();
    assert_eq!(filed, ["github:org/repo#10"]);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + decider::RETRY_BASE_MS));
}

#[test_id(tlcy52b)]
#[test]
fn a_reopened_issue_with_no_answer_from_github_keeps_its_carry_and_asks_nothing() {
    let mut i = issue(9);
    i.reopened = true;
    let mut s = snap(Some(ExistingIssues::FromNow), vec![i]);
    s.store = vec![known("b-9", "github:org/repo#9", "LANDED")];
    let d = observed(&seen(&[9]), &s);
    assert!(requests(&d).is_empty(), "{:?}", names(&d));
    s.reopens = vec![Reopened {
        slug: SLUG.into(),
        number: 9,
        at: 500,
        at_text: "then".into(),
        actor: "maint".into(),
        has_access: true,
        hidden: false,
        comments: vec![],
    }];
    assert_eq!(names(&observed(&seen(&[9]), &s)), [FILE_WORK], "answered, the reopen is filed");
    assert_eq!(d.carry.seen[SLUG], [9]);
}

#[test_id(tg246ux)]
#[test]
fn the_in_flight_work_beads_lacking_the_scope_label_are_held_as_one_condition() {
    let mut s = snap(Some(ExistingIssues::File), vec![]);
    let mut scoped = known("b-1", "github:org/repo#1", "WORKING");
    scoped.labels = vec![SCOPE.into()];
    s.store = vec![
        scoped,
        known("b-2", "github:org/repo#2", "WORKING"),
        known("b-3", "github:org/repo#3", "LANDED"),
        known("b-4", "github-untrusted:org/repo#4", "READY"),
        known("b-5", "github:org/repo#5", ""),
    ];
    assert_eq!(unclaimable(&s, SCOPE), ["b-2 github:org/repo#2", "b-5 github:org/repo#5"]);
    let d = observed(&seen(&[]), &s);
    let lines = held_lines(&d);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].0.starts_with("unclaimable/"), "{lines:?}");
    assert!(
        lines[0].1.contains(&format!("2 work bead(s) carry no {SCOPE} label"))
            && lines[0].1.contains("b-2 github:org/repo#2, b-5 github:org/repo#5"),
        "{lines:?}"
    );
}

#[test_id(tinw932)]
#[test]
fn a_refusal_of_a_ref_no_target_holds_any_more_is_forgotten_and_a_longer_slug_is_not_this_one() {
    let mut carry = seen(&[]);
    let r = Refusal {
        bead_repo: "x".into(),
        why: "w".into(),
        at: 1,
        door: false,
    };
    for held in ["github:org/repo#1", "github:other/repo#1", "github:org/repo-two#1", "other:org/repo#1"] {
        carry.refused.insert(held.into(), r.clone());
    }
    let d = observed(&carry, &snap(Some(ExistingIssues::File), vec![issue(1)]));
    let kept: Vec<_> = d.carry.refused.keys().map(String::as_str).collect();
    assert!(kept.is_empty() || kept == ["github:org/repo#1"], "{kept:?}");
    assert!(!kept.contains(&"github:other/repo#1") && !kept.contains(&"github:org/repo-two#1"));
}

fn filed_answer(name: &str, ext_ref: &str, outcome: Outcome, at: u64) -> Decision<Carry> {
    let input = Pinned {
        cfg: config().0,
        act: Filing {
            title: "t".into(),
            ext_ref: ext_ref.into(),
            bead_repo: "brepo".into(),
            author: "a".into(),
            text: "b".into(),
            reopen_of: vec![],
            reopen: None,
        },
    };
    let carried = seen(&[]);
    turn_with(
        answer(name, &serde_json::to_string(&input).unwrap(), outcome),
        &carried,
        at,
        Ok(&Facts::default()),
        &[],
    )
}

#[test_id(tc7phw7)]
#[test]
fn a_work_filing_that_failed_or_a_door_that_refused_is_remembered_and_said_by_one_more_pass() {
    let failed = filed_answer(FILE_WORK, "github:org/repo#1", Outcome::Failed("no".into()), NOW_MS);
    let r = &failed.carry.refused["github:org/repo#1"];
    assert_eq!((r.why.as_str(), r.door, r.bead_repo.as_str()), ("no", false, "brepo"));
    assert_eq!(failed.next_wake_ms, Some(NOW_MS), "the refusal is said by a pass of its own");
    let input = Pinned {
        cfg: config().0,
        act: Filing {
            title: "t".into(),
            ext_ref: "github:org/repo#1".into(),
            bead_repo: "brepo".into(),
            author: "a".into(),
            text: "b".into(),
            reopen_of: vec![],
            reopen: None,
        },
    };
    let again = answer(FILE_WORK, &serde_json::to_string(&input).unwrap(), Outcome::Failed("no".into()));
    let repeated = turn_with(again, &failed.carry, NOW_MS, Ok(&Facts::default()), &[]);
    assert_eq!(repeated.next_wake_ms, None, "one already held arms nothing");
    let door = filed_answer(
        FILE_UNTRUSTED,
        "github-untrusted:org/repo#2",
        Outcome::Succeeded(r#"{"refused":"the door says no"}"#.into()),
        NOW_MS,
    );
    let r = &door.carry.refused["github-untrusted:org/repo#2"];
    assert!(r.door && r.why.contains("could not create a bead for github-untrusted:org/repo#2: the door says no"));
    let fine = filed_answer(FILE_WORK, "github:org/repo#3", Outcome::Succeeded("filed".into()), NOW_MS);
    assert!(fine.carry.refused.is_empty() && fine.next_wake_ms.is_none());
    let untrusted_failed = filed_answer(FILE_UNTRUSTED, "github-untrusted:org/repo#4", Outcome::Failed("x".into()), NOW_MS);
    assert!(untrusted_failed.carry.refused.is_empty());
    assert_eq!(untrusted_failed.next_wake_ms, None);
}

fn said(carry: &Carry, name: &str, repo: &str, outcome: Outcome) -> Carry {
    let input = Pinned {
        cfg: config().0,
        act: Filing {
            title: "t".into(),
            ext_ref: "github:org/repo#1".into(),
            bead_repo: repo.into(),
            author: "a".into(),
            text: "b".into(),
            reopen_of: vec![],
            reopen: None,
        },
    };
    let event = answer(name, &serde_json::to_string(&input).unwrap(), outcome);
    turn_with(event, carry, NOW_MS, Ok(&Facts::default()), &[]).carry
}

#[test_id(t7yyvcd)]
#[test]
fn the_first_refusal_text_stands_and_only_a_door_refusal_replaces_it() {
    let ext = "github:org/repo#1";
    let carry = said(&seen(&[]), FILE_WORK, "a", Outcome::Failed("first".into()));
    let carry = said(&carry, FILE_WORK, "b", Outcome::Failed("second".into()));
    assert_eq!((carry.refused[ext].why.as_str(), carry.refused[ext].bead_repo.as_str()), ("first", "b"));
    let door = Outcome::Succeeded(r#"{"refused":"door"}"#.into());
    let carry = said(&carry, FILE_WORK, "b", door);
    assert!(carry.refused[ext].door && carry.refused[ext].why.ends_with("door"));
    let later = Outcome::Succeeded(r#"{"refused":"later"}"#.into());
    let carry = said(&carry, FILE_WORK, "b", later);
    assert!(carry.refused[ext].why.ends_with("door"));
}

#[test_id(txyfqj4)]
#[test]
fn refused_filings_are_held_one_condition_per_bead_repo_naming_the_earliest_reason() {
    let mut carry = seen(&[]);
    let r = |why: &str, at: u64, repo: &str| Refusal {
        bead_repo: repo.into(),
        why: why.into(),
        at,
        door: false,
    };
    carry.refused.insert("github:org/repo#2".into(), r("late", 9, "brepo"));
    carry.refused.insert("github:org/repo#1".into(), r("early", 3, "brepo"));
    carry.refused.insert("github:org/repo#3".into(), r("other", 5, "crepo"));
    let d = observed(&carry, &snap(Some(ExistingIssues::File), vec![issue(1), issue(2), issue(3)]));
    let lines = held_lines(&d);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0].0, "refused/brepo");
    assert!(
        lines[0].1.contains("github:org/repo#1, github:org/repo#2") && lines[0].1.ends_with("early"),
        "{lines:?}"
    );
    assert_eq!(lines[1].0, "refused/crepo");
}

#[test_id(teu3oyp)]
#[test]
fn a_refusal_over_the_topic_bound_is_held_losing_its_middle_and_keeping_the_exit_it_names_last() {
    let mut carry = seen(&[]);
    carry.refused.insert(
        "github:org/repo#1".into(),
        Refusal {
            bead_repo: "brepo".into(),
            why: format!("{}MIDDLE{}END-MARK", "a".repeat(2_000), "b".repeat(500)),
            at: 1,
            door: true,
        },
    );
    let d = observed(&carry, &snap(Some(ExistingIssues::File), vec![issue(1)]));
    let line = &held_lines(&d)[0].1;
    assert!(line.len() <= conditions::LINE_BYTES, "{}", line.len());
    assert!(line.ends_with("END-MARK") && line.contains(" … ") && !line.contains("MIDDLE"));
}

#[test_id(tm2ogh2)]
#[test]
fn a_store_write_that_failed_or_timed_out_owes_no_github_read() {
    let carry = Carry {
        look_at: Some(NOW_MS + 300),
        ..seen(&[1])
    };
    for outcome in [Outcome::Failed("no".into()), Outcome::TimedOut { lost_at_restart: false }] {
        let d = turn_with(
            answer(decider::STORE_CALL, "", outcome),
            &carry,
            NOW_MS,
            Ok(&Facts::default()),
            &[],
        );
        assert_eq!(d.carry, carry);
        let next = woke(&d.carry, &["store:planning/sp-1"]);
        let Effect::Probe(p) = &next.effects[0] else { panic!("{:?}", next.effects) };
        assert!(serde_json::from_str::<ObserveIn>(&p.input).unwrap().offline);
    }
}

/// The due each of six failures in a row arms, and the turn the sixth leaves.
fn six_failures(
    carry: Carry,
    fail: impl Fn(&Carry) -> Decision<Carry>,
) -> Decision<Carry> {
    let mut d = Decision { effects: vec![], carry, next_wake_ms: None };
    for wait_s in [60, 120, 240, 480, 960] {
        d = fail(&d.carry);
        assert_eq!(d.next_wake_ms, Some(NOW_MS + wait_s * 1_000));
        assert_eq!(d.carry.look_at, d.next_wake_ms);
        assert!(d.carry.watch.held.is_empty(), "{:?}", d.carry.watch.held);
    }
    let d = fail(&d.carry);
    assert_eq!((d.next_wake_ms, d.carry.look_at), (None, None));
    d
}

fn asks_offline(carry: &Carry) -> ObserveIn {
    let d = woke(carry, &["store:planning/sp-1"]);
    let Effect::Probe(p) = &d.effects[0] else { panic!("{:?}", d.effects) };
    let asked: ObserveIn = serde_json::from_str(&p.input).unwrap();
    assert!(asked.offline);
    asked
}

/// The one condition held, published on `subject`.
fn given_up(d: &Decision<Carry>, subject: &str) -> String {
    let [held] = &d.carry.watch.held[..] else { panic!("{:?}", d.carry.watch.held) };
    assert_eq!(held.subject, subject);
    let change = published(d).expect("the condition is published");
    assert_eq!(change.set.keys().collect::<Vec<_>>(), [subject]);
    held.line.clone()
}

#[test_id(tn4cd7w)]
#[test]
fn a_page_that_keeps_failing_is_retried_on_five_dues_and_then_held_until_a_good_read() {
    let mut failing = snap(Some(ExistingIssues::File), vec![]);
    failing.pages.insert(SLUG.into(), Pages::Error("boom".into()));
    let d = six_failures(seen(&[]), |c| observed(c, &failing));
    let line = given_up(&d, "brepo");
    assert!(
        line.contains(SLUG) && line.contains("boom") && line.contains(&NOW.to_string()),
        "{line}"
    );
    let asked = asks_offline(&d.carry);
    assert_eq!((asked.owed, asked.spent), (BTreeSet::new(), [SLUG.to_string()].into()));

    let good = observed(&d.carry, &snap(Some(ExistingIssues::File), vec![]));
    assert!(good.carry.watch.held.is_empty(), "{:?}", good.carry.watch.held);
    assert_eq!(published(&good).expect("lifted").clear, ["brepo"]);
    let again = observed(&good.carry, &failing);
    assert_eq!(again.next_wake_ms, Some(NOW_MS + decider::RETRY_BASE_MS), "the count starts again");
}

#[test_id(tq8hm2s)]
#[test]
fn an_observe_that_keeps_failing_is_retried_on_five_dues_and_then_held_on_all() {
    for outcome in [Outcome::Failed("no token".into()), Outcome::TimedOut { lost_at_restart: false }] {
        let d = six_failures(seen(&[]), |c| {
            let event = answer(OBSERVE, "", outcome.clone());
            turn_with(event, c, NOW_MS, Ok(&Facts::default()), &[])
        });
        let line = given_up(&d, "all");
        assert!(line.contains("observe") && line.contains(&NOW.to_string()), "{line}");
        let asked = asks_offline(&d.carry);
        assert!(asked.given_up && !asked.no_start);
        let (read, _) = asked_by(&look(&d.carry));
        assert!(!read.offline, "a look reads an observe given up on");
        let good = observed(&d.carry, &snap(Some(ExistingIssues::File), vec![]));
        assert!(good.carry.watch.held.is_empty() && good.carry.failing.is_empty());
    }
}

/// The snapshot of a read that shows only issue 8, a trusted author's, and could not settle 3.
fn three_unsettled() -> Snapshot {
    let mut s = snap(Some(ExistingIssues::FromNow), vec![issue(8)]);
    s.accept = vec![accept(8, true)];
    s.unsettled = vec![Unsettled {
        slug: SLUG.into(),
        number: 3,
        why: "events: HTTP 403".into(),
    }];
    s
}

fn carried_three() -> Carry {
    let mut carry = seen(&[3]);
    carry.open.insert(SLUG.into(), vec![3]);
    carry
}

#[test_id(tw5jx9d)]
#[test]
fn a_departed_number_no_answer_settles_is_held_by_itself_and_new_issues_are_still_filed() {
    let s = three_unsettled();
    assert_eq!(names(&observed(&carried_three(), &s)), [FILE_WORK, PUBLISH]);
    let d = six_failures(carried_three(), |c| observed(c, &s));
    let line = given_up(&d, "brepo");
    assert!(line.contains("org/repo#3") && line.contains("events: HTTP 403"), "{line}");
    assert!(!d.carry.failing.contains_key(SLUG), "the page was read");
    assert!(asks_offline(&d.carry).spent.is_empty());

    let mut settled = three_unsettled();
    settled.unsettled.clear();
    settled.closed = vec![Closed { slug: SLUG.into(), number: 3, ..Closed::default() }];
    let good = observed(&d.carry, &settled);
    assert!(good.carry.failing.is_empty() && good.carry.watch.held.is_empty());
}

#[test_id(tm4qz7a)]
#[test]
fn a_repository_spent_only_for_an_unsettled_issue_files_its_new_issue_once_read() {
    let mut carry = carried_three();
    let spent = Failing { bead_repo: "brepo".into(), count: 6, since: 1, why: "no answer".into(), due: None };
    carry.failing.insert(SLUG.into(), spent);
    let d = observed(&carry, &three_unsettled());
    assert_eq!(names(&d), [FILE_WORK, PUBLISH]);
    assert_eq!(d.carry.failing.keys().collect::<Vec<_>>(), ["org/repo#3"]);
}

fn look(carry: &Carry) -> Decision<Carry> {
    woke(carry, &[decider::LOOK_DELIVERY])
}

#[test_id(tb8fw2n)]
#[test]
fn a_look_asks_for_each_repository_with_spent_retries_and_leaves_one_with_a_retry_ahead() {
    let mut carry = seen(&[]);
    let failing = |due| Failing { count: 6, due, ..Failing::default() };
    carry.failing.insert("org/spent".into(), failing(None));
    carry.failing.insert("org/issue#4".into(), failing(None));
    carry.failing.insert("org/due".into(), failing(Some(NOW_MS + 1)));
    carry.failing.insert("org/waiting#5".into(), failing(Some(NOW_MS + 1)));
    carry.failing.insert("org/passed#6".into(), failing(Some(NOW_MS - 1)));
    carry.reading = Some(NOW_MS - 1);
    let (asked, _) = asked_by(&look(&carry));
    assert!(asked.offline);
    assert_eq!(asked.delivered, ["org/issue".to_string(), "org/spent".to_string()].into());
    assert_eq!(asked.owed, ["org/due".to_string(), "org/waiting".to_string()].into());
    assert!(asked_by(&woke(&carry, &[])).0.delivered.is_empty());
}

#[test_id(tq5dm8r)]
#[test]
fn a_new_reason_an_issue_is_not_settled_is_told_and_one_the_probe_was_not_handed_keeps_the_last() {
    let s = three_unsettled();
    let d = six_failures(carried_three(), |c| observed(c, &s));
    let mut unasked = three_unsettled();
    unasked.unsettled.clear();
    let kept = observed(&d.carry, &unasked);
    assert!(given_up_lines(&kept).contains("events: HTTP 403"));
    let mut other = three_unsettled();
    other.unsettled[0].why = "issue: HTTP 500".into();
    assert!(given_up_lines(&observed(&d.carry, &other)).contains("issue: HTTP 500"));
}

fn given_up_lines(d: &Decision<Carry>) -> String {
    held_lines(d).into_iter().map(|(_, line)| line).collect()
}

#[test_id(tz8nv3c)]
#[test]
fn a_failing_slug_a_rate_limit_stopped_the_read_before_keeps_a_due() {
    const LATER: &str = "org/later";
    let mut s = rate_limited(0);
    s.targets.push(Target { slug: LATER.into(), ..target(None) });
    let mut carry = seen(&[]);
    let reached = Failing { bead_repo: "brepo".into(), count: 2, since: 1, why: "boom".into(), due: Some(NOW_MS) };
    carry.failing.insert(LATER.into(), reached);
    let d = observed(&carry, &s);
    let later = &d.carry.failing[LATER];
    assert_eq!((later.count, later.due), (3, Some(NOW_MS + 4 * decider::RETRY_BASE_MS)));
    let waiting = observed(&carry, &Snapshot { pages: rate_limited(NOW + 90).pages, ..s });
    assert_eq!(waiting.carry.failing[LATER].count, 2, "a reset ahead retries it");
    assert_eq!(waiting.next_wake_ms, Some(NOW_MS + 90_000));
}

#[test_id(tg3mp6a)]
#[test]
fn an_offline_observe_that_fails_between_dues_does_not_spend_a_retry() {
    let failed = |carry: &Carry, input: &str, now| {
        let event = answer(OBSERVE, input, Outcome::Failed("the store is down".into()));
        turn_with(event, carry, now, Ok(&Facts::default()), &[])
    };
    let offline = serde_json::to_string(&ObserveIn { offline: true, ..ObserveIn::default() }).unwrap();
    let first = failed(&seen(&[1]), "", NOW_MS);
    let between = failed(&first.carry, &offline, NOW_MS + 1);
    assert_eq!((&between.carry, between.next_wake_ms), (&first.carry, first.next_wake_ms));
    let due = failed(&first.carry, "", NOW_MS + decider::RETRY_BASE_MS);
    assert_eq!(due.next_wake_ms, Some(NOW_MS + 3 * decider::RETRY_BASE_MS));
}

#[test_id(tk7rv4e)]
#[test]
fn a_slug_the_observe_read_on_its_own_while_asked_offline_is_judged_as_a_read() {
    let mut s = snap(Some(ExistingIssues::File), vec![issue(1)]);
    s.accept = vec![accept(1, true)];
    s.offline = true;
    assert!(names(&observed(&Carry::default(), &s)).is_empty());
    s.read = [SLUG.to_string()].into();
    let d = observed(&Carry::default(), &s);
    assert_eq!(names(&d), [FILE_WORK]);
    assert_eq!(d.carry.last_ok_hour, Some(NOW / HOUR_S));
    s.pages.insert(SLUG.into(), Pages::Error("boom".into()));
    assert_eq!(observed(&seen(&[]), &s).next_wake_ms, Some(NOW_MS + decider::RETRY_BASE_MS));
}

#[test_id(tifqcii)]
#[test]
fn only_a_failed_observe_arms_a_retry_and_a_success_or_a_lost_request_asks_for_nothing() {
    let ask = |name, outcome| turn_with(answer(name, "", outcome), &seen(&[1]), 100, Ok(&Facts::default()), &[]);
    let ok = ask(decider::STORE_CALL, Outcome::Succeeded("noted".into()));
    assert!(ok.effects.is_empty() && ok.next_wake_ms.is_none());
    let lost = ask(decider::STORE_CALL, Outcome::TimedOut { lost_at_restart: true });
    assert!(lost.effects.is_empty() && lost.next_wake_ms.is_none());
    let observe_failed = ask(OBSERVE, Outcome::Failed("no token".into()));
    assert_eq!(observe_failed.next_wake_ms, Some(100 + decider::RETRY_BASE_MS));
    let not_a_snapshot = ask(OBSERVE, Outcome::Succeeded("garbage".into()));
    assert!(not_a_snapshot.effects.is_empty() && not_a_snapshot.next_wake_ms.is_none());
}

#[test_id(t09k3ew)]
#[test]
fn a_publication_lost_with_a_stopping_process_is_asked_for_again_keyed_by_the_time_it_is_asked() {
    let input = r#"{"issue/brepo/1":{"state":"OPEN"}}"#;
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let d = turn_with(answer(PUBLISH, input, lost.clone()), &seen(&[]), 7_000, Ok(&Facts::default()), &[]);
    let again = only(&d, PUBLISH);
    assert_eq!(again.input, input);
    assert!(again.key.starts_with("intake.gh:publish:7000:"), "{}", again.key);
    let d = turn_with(answer(PUBLISH, "not topics", lost), &seen(&[]), 7_000, Ok(&Facts::default()), &[]);
    assert!(d.effects.is_empty());
}

#[test_id(t7h5lxy)]
#[test]
fn a_condition_publish_lost_with_a_stopping_process_is_said_again_for_what_is_still_held() {
    let mut carry = seen(&[]);
    let first = observed(&{
        carry.refused.insert(
            "github:org/repo#1".into(),
            Refusal {
                bead_repo: "brepo".into(),
                why: "w".into(),
                at: 1,
                door: false,
            },
        );
        carry.clone()
    }, &snap(Some(ExistingIssues::File), vec![issue(1)]));
    let change = published(&first).expect("held").clone();
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let d = turn_with(
        answer(decider::PUBLISH, &serde_json::to_string(&change).unwrap(), lost.clone()),
        &first.carry,
        NOW_MS,
        Ok(&Facts::default()),
        &[],
    );
    assert_eq!(published(&d).map(|c| c.set.keys().cloned().collect::<Vec<_>>()), Some(vec!["brepo".to_string()]));
    let gone = Carry {
        watch: Watching::default(),
        ..first.carry
    };
    let d = turn_with(answer(decider::PUBLISH, &serde_json::to_string(&change).unwrap(), lost), &gone, NOW_MS, Ok(&Facts::default()), &[]);
    assert!(published(&d).is_none());
}

#[test_id(toi5qle)]
#[test]
fn the_carry_keeps_the_rows_it_was_stored_as_and_the_decider_declares_the_effects_it_asks_for() {
    let fields: Vec<&str> = Decide::ROWS
        .iter()
        .map(|r| match r {
            Row::Field(n) | Row::Map(n) | Row::Set(n) => *n,
        })
        .collect();
    let carry = serde_json::to_value(Carry::default()).unwrap();
    let mut keys: Vec<&str> = carry.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut rows = fields.clone();
    rows.sort_unstable();
    assert_eq!(keys, rows);
    for effect in [OBSERVE, FILE_WORK, FILE_UNTRUSTED, decider::STORE_CALL, DIGEST, UNVERIFIABLE, PUBLISH] {
        assert!(EFFECTS.contains(&effect));
    }
    let refused = Decide::configure(&Values::of([("SPIRA_SCOPE_LABEL", "x")]));
    assert!(refused.unwrap_err().contains("SPIRA_"));
}

#[test_id(tkl4ffx)]
#[test]
fn a_read_never_answered_does_not_hold_back_an_owed_read_past_its_deadline() {
    let mut owes = snap(Some(ExistingIssues::File), vec![]);
    (owes.offline, owes.owes) = (true, true);
    let stale = Carry { reading: Some(NOW_MS - OBSERVE_DEADLINE_MS), ..seen(&[]) };
    let offline = serde_json::to_string(&ObserveIn { offline: true, ..ObserveIn::default() }).unwrap();
    let said = Outcome::Succeeded(serde_json::to_string(&owes).unwrap());
    let d = turn_with(answer(OBSERVE, &offline, said), &stale, NOW_MS, Ok(&Facts::default()), &[]);
    assert_eq!((d.carry.owed_at, d.next_wake_ms), (Some(NOW_MS + 1), Some(NOW_MS + 1)));
}

#[test_id(t7ioubb)]
#[test]
fn an_owed_due_held_by_a_read_is_dropped_when_that_read_answers() {
    let mut owes = snap(Some(ExistingIssues::File), vec![]);
    (owes.offline, owes.owes) = (true, true);
    let catch_up = woke_at(&observed(&seen(&[]), &owes).carry, NOW_MS + 1);
    let between = woke_at(&catch_up.carry, NOW_MS + 2);
    let said = |s: &Snapshot| Outcome::Succeeded(serde_json::to_string(s).unwrap());
    let event = answer(OBSERVE, &asked_by(&between).1, said(&owes));
    let held = turn_with(event, &between.carry, NOW_MS + 3, Ok(&Facts::default()), &[]);
    assert_eq!(held.carry.owed_at, Some(NOW_MS + 1 + OBSERVE_DEADLINE_MS));
    owes.owes = false;
    owes.read = [SLUG.to_string()].into();
    let event = answer(OBSERVE, &asked_by(&catch_up).1, said(&owes));
    let done = turn_with(event, &held.carry, NOW_MS + 4, Ok(&Facts::default()), &[]);
    assert_eq!((done.carry.owed_at, done.next_wake_ms), (None, None));
}

#[test_id(tpk87ep)]
#[test]
fn a_passed_retry_held_by_a_read_is_kept_when_an_offline_answer_moves_the_failing_reads() {
    let retry = Failing { count: 1, since: 1, why: "boom".into(), due: Some(NOW_MS - 1), ..Failing::default() };
    let carry = Carry {
        failing: BTreeMap::from([(SLUG.to_string(), retry.clone()), (LIFECYCLE.to_string(), Failing::default())]),
        look_at: retry.due,
        reading: Some(NOW_MS - 5),
        ..seen(&[])
    };
    let mut offline = snap(Some(ExistingIssues::File), vec![]);
    offline.offline = true;
    let asked = serde_json::to_string(&ObserveIn { offline: true, ..ObserveIn::default() }).unwrap();
    let event = answer(OBSERVE, &asked, Outcome::Succeeded(serde_json::to_string(&offline).unwrap()));
    let rows = Facts { reads: [(LIFECYCLE.to_string(), "[]".to_string())].into(), ..Facts::default() };
    let d = turn_with(event, &carry, NOW_MS, Ok(&rows), &[]);
    assert!(!d.carry.failing.contains_key(LIFECYCLE), "the answer moved the failing reads");
    assert_eq!((d.carry.look_at, d.next_wake_ms), (retry.due, Some(NOW_MS - 5 + OBSERVE_DEADLINE_MS)));
}


#[test_id(tw8k3qd)]
#[test]
fn a_failing_read_no_longer_made_is_forgotten_by_the_next_read() {
    let mut carry = seen(&[]);
    let spent = Failing { count: 9, since: 1, why: "w".into(), ..Failing::default() };
    carry.failing.insert("refs".into(), spent);
    let d = observed(&carry, &snap(Some(ExistingIssues::File), vec![]));
    assert!(d.carry.failing.is_empty() && d.carry.watch.held.is_empty());
}

#[test_id(tk7r3wd)]
#[test]
fn the_disagreement_a_read_finds_replaces_the_reason_of_a_retry_armed_before_it_looked() {
    let mut carry = seen(&[]);
    carry.awaiting = BTreeMap::from([(SLUG.to_string(), BTreeMap::from([(1, Told::Opened)]))]);
    let unlooked = snap(Some(ExistingIssues::File), vec![]);
    let carry = observed(&carry, &unlooked).carry;
    let mut looked = snap(Some(ExistingIssues::File), vec![]);
    looked.looked.push(Looked {
        slug: SLUG.into(),
        number: 1,
        told: Told::Opened,
        lag: Some("still missing".into()),
    });
    let carry = observed(&carry, &looked).carry;
    assert_eq!(carry.failing[&format!("{SLUG}#1")].why, "still missing");
}
