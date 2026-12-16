use super::*;

const NOW_S: i64 = 10_000;
const NOW_MS: u64 = NOW_S as u64 * 1_000;

fn config() -> Config {
    config_shipping("true")
}

fn config_shipping(ships: &str) -> Config {
    Decide::configure(&Values::of([("SPIRA_RELEASES", "releases-here"), ("SPIRA_HOME_REPO_SHIPS_RELEASE", ships)]))
        .expect("the keys are declared")
}

fn duty(id: &str, state: &str, condition: Option<&str>) -> Duty {
    Duty {
        duty_id: id.into(),
        owner: "o".into(),
        item: Some("it".into()),
        condition: condition.map(String::from),
        deadline: NOW_S + 1_000,
        text: "do it".into(),
        state: state.into(),
        overdue: false,
        owed_to_operator: false,
        version: 3,
    }
}

fn waiting_on(id: &str, state: &str) -> Duty {
    duty(id, "WAITING", Some(&format!("item-state={state}")))
}

/// The facts a turn is given: the open duties, the item states and the fleet.
struct World {
    open: Vec<Duty>,
    next: Option<&'static str>,
    items: Vec<(&'static str, &'static str)>,
    batches: Vec<(&'static str, &'static str)>,
    working: bool,
    asks: Vec<(&'static str, &'static str)>,
    owed: Vec<&'static str>,
    notes_owed: Vec<&'static str>,
}

fn world(open: Vec<Duty>) -> World {
    World {
        open,
        next: None,
        items: vec![],
        batches: vec![],
        working: false,
        asks: vec![],
        owed: vec![],
        notes_owed: vec![],
    }
}

impl World {
    fn facts(&self) -> Facts {
        let rows = |pairs: &[(&str, &str)], id: &str| -> String {
            serde_json::to_string(
                &pairs
                    .iter()
                    .map(|(a, b)| json!({ id: a, "state": b, "repo": a, "bead_id": a, "ask_id": a }))
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        Facts {
            reads: [
                (OPEN.to_string(), json!({ "duties": self.open, "next": self.next }).to_string()),
                (ROUNDS.to_string(), rows(&self.batches, "repo")),
                (
                    WORKING.to_string(),
                    if self.working { r#"[{"bead_id":"x"}]"#.into() } else { "[]".into() },
                ),
                (STATES.to_string(), rows(&self.items, "bead_id")),
                (ASKS.to_string(), rows(&self.asks, "ask_id")),
                (OWED.to_string(), json!(self.owed).to_string()),
                (NOTES_OWED.to_string(), json!(self.notes_owed).to_string()),
            ]
            .into(),
            ..Facts::default()
        }
    }
}

fn carry(ids: &str) -> Carry {
    Carry {
        ids: Some(ids.into()),
        ..Carry::default()
    }
}

fn waiting_for(id: &str, condition: &str) -> Duty {
    Duty {
        item: None,
        ..duty(id, "WAITING", Some(condition))
    }
}

fn turn(w: &World, event: Event, delivered: &[&str], carried: &Carry, now_ms: u64) -> Decision<Carry> {
    turn_with(&config(), w, event, delivered, carried, now_ms)
}

fn turn_with(config: &Config, w: &World, event: Event, delivered: &[&str], carried: &Carry, now_ms: u64) -> Decision<Carry> {
    let facts = w.facts();
    let delivered: Vec<String> = delivered.iter().map(|d| d.to_string()).collect();
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &delivered,
        carried,
        config,
    })
}

fn boot(w: &World, carried: &Carry) -> Decision<Carry> {
    turn(w, Event::Woke, &[], carried, NOW_MS)
}

fn answered(name: &str, input: &str, body: &str) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome: Outcome::Succeeded(body.into()),
    }
}

fn mark_input(as_: &str) -> String {
    serde_json::json!({ "argv": ["mark-duty", "d1", "--as", as_] }).to_string()
}

fn named(d: &Decision<Carry>) -> Vec<(String, String)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => Some((r.name.clone(), r.key.clone())),
            _ => None,
        })
        .collect()
}

fn asked(d: &Decision<Carry>, name: &str) -> Vec<Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r.clone()),
            _ => None,
        })
        .collect()
}

fn marks(d: &Decision<Carry>) -> Vec<(String, String)> {
    named(d)
        .into_iter()
        .filter(|(n, _)| n == STORE_CALL)
        .map(|(_, key)| (key.split('/').nth(2).unwrap_or_default().to_string(), key))
        .collect()
}

fn publishes(d: &Decision<Carry>) -> Vec<Change<Value>> {
    asked(d, PUBLISH)
        .iter()
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect()
}

#[test_id(t3v8xsa)]
#[test]
fn a_lifecycle_key_names_its_item_and_a_duty_key_its_duty_and_other_shapes_name_none() {
    let m = moved_by(&["store:lifecycle/sp-a".into(), "store:duties/d-1".into()]);
    assert_eq!((m.items, m.duties, m.sessions), (vec!["sp-a".to_string()], vec!["d-1".to_string()], true));
    for other in ["store:lifecycle/sp-a/x", "store:lifecycle/", "store:duties/", "store:readiness/sp-a", "lifecycle/sp-a"] {
        assert!(moved_by(&[other.into()]).is_empty(), "{other}");
    }
}

#[test_id(t3zqlyz)]
#[test]
fn a_batch_key_names_its_repository_once_and_a_progress_key_names_none() {
    let m = moved_by(&[
        "store:batches/r/1".into(),
        "store:batches/r/2".into(),
        "store:batches/r/progress".into(),
        "store:batches/q/1".into(),
    ]);
    assert_eq!(m.rounds, ["r", "q"]);
    assert!(moved_by(&["store:batches/r/progress".into()]).is_empty());
}

#[test_id(tc1azc4)]
#[test]
fn a_moved_current_link_outside_the_store_is_the_link_and_a_store_key_ending_in_it_is_not() {
    assert!(moved_by(&["releases-here/current".into()]).link);
    assert!(!moved_by(&["store:lifecycle/current".into()]).link);
}

#[test_id(tppsvdd)]
#[test]
fn a_waiting_duty_reads_its_condition_as_an_item_state_or_one_of_the_facts() {
    assert_eq!(waiting_on("a", "LANDED").item_state(), Some("LANDED"));
    assert!(duty("b", "DUE", Some("item-state=LANDED")).item_state().is_none());
    for (spec, ok) in [
        ("round-finished=r", true),
        ("fleet-idle", true),
        ("release-active=x", true),
        ("item-live", true),
        ("round-finished", false),
        ("nonsense", false),
    ] {
        assert_eq!(duty("c", "WAITING", Some(spec)).fact().is_some(), ok, "{spec}");
    }
    assert!(duty("d", "WAITING", None).fact().is_none());
}

#[test_id(t5aytcy)]
#[test]
fn an_open_duty_holds_a_topic_only_when_due_or_overdue() {
    assert_eq!(duty("a", "WAITING", None).open_topic(), None);
    assert_eq!(duty("a", "DUE", None).open_topic().unwrap()["state"], "DUE");
    let overdue = Duty { overdue: true, ..duty("a", "WAITING", None) };
    assert_eq!(overdue.open_topic().unwrap()["state"], "OVERDUE");
    let closed = Duty { overdue: true, ..duty("a", "DONE", None) };
    assert_eq!(closed.open_topic(), None);
}

#[test_id(tmebhh9)]
#[test]
fn a_duty_whose_item_has_reached_its_state_is_marked_due_once_under_its_version() {
    let mut w = world(vec![waiting_on("d1", "LANDED"), waiting_on("d2", "LANDED")]);
    w.items = vec![("it", "LANDED")];
    let d = boot(&w, &carry("it"));
    assert_eq!(
        marks(&d),
        [
            ("due".to_string(), "duties/d1/due/3".to_string()),
            ("due".to_string(), "duties/d2/due/3".to_string())
        ]
    );
    let mut w = world(vec![waiting_on("d1", "LANDED")]);
    w.items = vec![("it", "READY")];
    assert!(marks(&boot(&w, &carry("it"))).is_empty());
}

#[test_id(tmx8hsw)]
#[test]
fn a_duty_marked_due_is_published_due_and_one_marked_overdue_is_published_and_mailed() {
    let w = world(vec![]);
    let due = waiting_on("d1", "LANDED");
    let d = turn(&w, answered(STORE_CALL, &mark_input("due"), &serde_json::to_string(&due).unwrap()), &[], &Carry::default(), NOW_MS);
    assert_eq!(publishes(&d)[0].set["d1"]["state"], "DUE");
    assert_eq!(d.carry.held["d1"].topic["state"], "DUE");
    assert!(asked(&d, MAIL).is_empty());
    let late = Duty { overdue: true, ..waiting_on("d2", "LANDED") };
    let d = turn(&w, answered(STORE_CALL, &mark_input("overdue"), &serde_json::to_string(&late).unwrap()), &[], &Carry::default(), NOW_MS);
    assert_eq!(publishes(&d)[0].set["d2"]["state"], "OVERDUE");
    let mail = asked(&d, MAIL);
    assert_eq!(mail.len(), 1);
    assert_eq!(mail[0].key, "duties/d2/mail");
    assert_eq!(serde_json::from_str::<Duty>(&mail[0].input).unwrap().owner, "o");
}

#[test_id(t5rgjna)]
#[test]
fn a_mark_that_moved_nothing_or_an_answer_that_is_not_json_is_ignored() {
    let w = world(vec![]);
    for (input, body) in [(mark_input("overdue"), "not json".to_string()), (r#"{"argv":["show","x"]}"#.to_string(), serde_json::to_string(&waiting_on("d1", "LANDED")).unwrap())] {
        let d = turn(&w, answered(STORE_CALL, &input, &body), &[], &Carry::default(), NOW_MS);
        assert!(d.effects.is_empty() && d.carry == Carry::default(), "{input}");
    }
    let moved = serde_json::to_string(&waiting_on("d1", "LANDED")).unwrap();
    let d = turn(&w, answered(STORE_CALL, &mark_input("due"), &moved), &[], &Carry::default(), NOW_MS);
    assert_eq!(d.effects.len(), 1);
}

#[test_id(taa71cq)]
#[test]
fn a_duty_past_its_deadline_is_marked_overdue_under_its_version_and_the_next_deadline_arms_the_wake() {
    let late = Duty { deadline: NOW_S - 5, ..waiting_on("late", "LANDED") };
    let soon = Duty { deadline: NOW_S + 60, ..waiting_on("soon", "LANDED") };
    let mut w = world(vec![late, soon]);
    w.items = vec![("it", "READY")];
    let d = boot(&w, &carry("it"));
    assert_eq!(marks(&d), [("overdue".to_string(), "duties/late/overdue/3".to_string())]);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 60_000));
    let at_most_a_second_on = Duty { deadline: NOW_S, ..waiting_on("edge", "LANDED") };
    let mut w = world(vec![at_most_a_second_on, Duty { deadline: NOW_S + 1, ..waiting_on("next", "LANDED") }]);
    w.items = vec![("it", "READY")];
    let d = boot(&w, &carry("it"));
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 1_000));
}

#[test_id(t35wahx)]
#[test]
fn a_duty_is_marked_due_and_then_overdue_when_its_item_landed_and_its_deadline_passed() {
    let both = Duty { deadline: NOW_S - 1, ..waiting_on("d1", "LANDED") };
    let mut w = world(vec![both]);
    w.items = vec![("it", "LANDED")];
    let d = boot(&w, &carry("it"));
    assert_eq!(
        marks(&d),
        [
            ("due".to_string(), "duties/d1/due/3".to_string()),
            ("overdue".to_string(), "duties/d1/overdue/3".to_string())
        ]
    );
}

#[test_id(t82x8jd)]
#[test]
fn only_two_hundred_overdue_marks_are_asked_at_once_and_the_rest_ask_for_the_next_second() {
    let many: Vec<Duty> = (0..OVERDUE_BATCH + 5)
        .map(|i| Duty { deadline: NOW_S - 10, ..waiting_on(&format!("d{i:03}"), "LANDED") })
        .collect();
    let d = boot(&world(many), &carry("it"));
    assert_eq!(marks(&d).len(), OVERDUE_BATCH);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + 1_000));
}

#[test_id(tich0tk)]
#[test]
fn an_item_not_yet_read_is_asked_for_by_the_next_turn_and_the_turn_asks_to_run_again_at_once() {
    let mut w = world(vec![waiting_on("d1", "LANDED"), Duty { item: Some("other".into()), ..waiting_on("d2", "LANDED") }]);
    w.items = vec![("it", "LANDED")];
    let d = boot(&w, &Carry::default());
    assert!(marks(&d).is_empty());
    assert_eq!(d.carry.ids.as_deref(), Some("it,other"));
    assert_eq!(d.next_wake_ms, Some(NOW_MS));
    let none = boot(&world(vec![duty("e", "WAITING", None)]), &Carry::default());
    assert_eq!(none.carry.ids.as_deref(), Some(NO_IDS));
    assert_eq!(none.next_wake_ms, Some(NOW_MS + 1_000_000));
}

#[test_id(tmtht6l)]
#[test]
fn a_duty_on_listed_items_is_marked_due_once_on_the_turn_that_delivers_the_last_one_landing() {
    let mut w = world(vec![waiting_for("d1", "items-landed=sp-a,sp-b")]);
    w.items = vec![("sp-a", "LANDED"), ("sp-b", "SUBMITTED")];
    let first = boot(&w, &Carry::default());
    assert_eq!(first.carry.ids.as_deref(), Some("sp-a,sp-b"));
    assert_eq!(first.next_wake_ms, Some(NOW_MS));
    let part = turn(&w, Event::Woke, &["store:lifecycle/sp-a"], &first.carry, NOW_MS);
    assert!(marks(&part).is_empty());
    for never in ["SUPERSEDED", "DROPPED"] {
        w.items = vec![("sp-a", "LANDED"), ("sp-b", never)];
        assert!(marks(&boot(&w, &first.carry)).is_empty(), "{never}");
    }
    w.items = vec![("sp-a", "LANDED"), ("sp-b", "LANDED")];
    let all = turn(&w, Event::Woke, &["store:lifecycle/sp-b"], &part.carry, NOW_MS);
    assert_eq!(marks(&all), [("due".to_string(), "duties/d1/due/3".to_string())]);
}

#[test_id(tnhkg9z)]
#[test]
fn a_duty_on_an_ask_is_marked_due_once_only_when_the_ask_is_answered() {
    let mut w = world(vec![waiting_for("d1", "ask-answered=sp-q")]);
    let first = boot(&w, &Carry::default());
    assert_eq!(first.carry.asks.as_deref(), Some("sp-q"));
    assert_eq!(first.next_wake_ms, Some(NOW_MS));
    for state in ["OPEN", "DEFAULT_TAKEN", "WITHDRAWN"] {
        w.asks = vec![("sp-q", state)];
        let d = turn(&w, Event::Woke, &["store:asks/sp-q"], &first.carry, NOW_MS);
        assert!(marks(&d).is_empty(), "{state}");
    }
    w.asks = vec![("sp-q", "ANSWERED")];
    let answered = turn(&w, Event::Woke, &["store:asks/sp-q"], &first.carry, NOW_MS);
    assert_eq!(marks(&answered), [("due".to_string(), "duties/d1/due/3".to_string())]);
    assert_eq!(marks(&boot(&w, &first.carry)).len(), 1, "a boot turn judges it");
    assert_eq!(marks(&turn(&w, Event::Woke, &["store:*"], &first.carry, NOW_MS)).len(), 1);
}

#[test_id(t4g65bj)]
#[test]
fn a_duty_waiting_on_a_round_or_an_idle_fleet_is_marked_due_when_the_fleet_says_so() {
    let finished = duty("r", "WAITING", Some("round-finished=app"));
    let idle = duty("i", "WAITING", Some("fleet-idle"));
    let mut w = world(vec![finished.clone(), idle.clone()]);
    assert_eq!(marks(&boot(&w, &carry(NO_IDS))).len(), 2);
    w.batches = vec![("app", "CI_RUNNING")];
    assert!(marks(&boot(&w, &carry(NO_IDS))).is_empty());
    let mut w = world(vec![finished, idle]);
    w.batches = vec![("other", "MERGED")];
    w.working = true;
    let d = boot(&w, &carry(NO_IDS));
    assert_eq!(marks(&d), [("due".to_string(), "duties/r/due/3".to_string())]);
}

#[test_id(trt91cl)]
#[test]
fn a_duty_whose_release_is_active_is_asked_of_the_disk_and_marked_due_on_the_answer() {
    let by_name = duty("n", "WAITING", Some("release-active=r2"));
    let by_commit = duty("c", "WAITING", Some("release-active=abc123"));
    let other = duty("o", "WAITING", Some("release-active=r9"));
    let w = world(vec![by_name, by_commit, other]);
    let d = boot(&w, &carry(NO_IDS));
    assert!(marks(&d).is_empty());
    let [probe] = &asked(&d, RELEASE)[..] else { panic!("expected one release request: {:?}", named(&d)) };
    let ask: ReleaseAsk = serde_json::from_str(&probe.input).unwrap();
    assert_eq!((ask.releases.as_str(), ask.window, ask.judge.len()), ("releases-here", false, 3));
    let look = ReleaseLook {
        active: Some(Active { name: "r2".into(), commit: "abc123".into() }),
        ..ReleaseLook::default()
    };
    let answer = turn(&w, answered(RELEASE, &probe.input, &serde_json::to_string(&look).unwrap()), &[], &carry(NO_IDS), NOW_MS);
    assert_eq!(
        marks(&answer),
        [
            ("due".to_string(), "duties/n/due/3".to_string()),
            ("due".to_string(), "duties/c/due/3".to_string())
        ]
    );
}

#[test_id(tcbgf23)]
#[test]
fn a_duty_waiting_on_a_live_item_is_marked_due_when_the_window_or_the_whole_history_names_it() {
    let live = duty("l", "WAITING", Some("item-live"));
    let w = world(vec![live]);
    let d = turn(&w, Event::Woke, &["store:duties/l"], &carry(NO_IDS), NOW_MS);
    let [probe] = &asked(&d, RELEASE)[..] else { panic!("expected one release request") };
    let ask: ReleaseAsk = serde_json::from_str(&probe.input).unwrap();
    assert_eq!((ask.window, ask.named.as_slice()), (true, ["it".to_string()].as_slice()));
    let active = Some(Active { name: "r".into(), commit: "c".into() });
    let say = |look: ReleaseLook| {
        marks(&turn(&w, answered(RELEASE, &probe.input, &serde_json::to_string(&look).unwrap()), &[], &carry(NO_IDS), NOW_MS)).len()
    };
    assert_eq!(say(ReleaseLook { active: active.clone(), ..ReleaseLook::default() }), 0);
    assert_eq!(say(ReleaseLook { active: active.clone(), items: ["it".to_string()].into(), ..ReleaseLook::default() }), 1);
    assert_eq!(say(ReleaseLook { active: active.clone(), named: ["it".to_string()].into(), ..ReleaseLook::default() }), 1);
    assert_eq!(say(ReleaseLook { active: None, items: ["it".to_string()].into(), ..ReleaseLook::default() }), 0);
}

#[test_id(tjrwd01)]
#[test]
fn where_no_landing_ships_the_release_an_item_is_live_when_it_is_landed_and_the_history_is_not_read() {
    let ships_none = config_shipping("false");
    let mut w = world(vec![duty("l", "WAITING", Some("item-live")), duty("a", "WAITING", Some("release-active=r2"))]);
    w.items = vec![("it", "LANDED")];
    let d = turn_with(&ships_none, &w, Event::Woke, &[], &carry("it"), NOW_MS);
    assert_eq!(marks(&d), [("due".to_string(), "duties/l/due/3".to_string())]);
    let [probe] = &asked(&d, RELEASE)[..] else { panic!("only release-active asks the disk") };
    let ask: ReleaseAsk = serde_json::from_str(&probe.input).unwrap();
    assert_eq!((ask.judge.as_slice(), ask.window, ask.named.as_slice()), (["a".to_string()].as_slice(), false, [].as_slice()));
    w.items = vec![("it", "SUBMITTED")];
    let d = turn_with(&ships_none, &w, Event::Woke, &[], &carry("it"), NOW_MS);
    assert!(marks(&d).is_empty());
    let shipping = turn(&w, Event::Woke, &[], &carry("it"), NOW_MS);
    assert!(asked(&shipping, RELEASE).iter().any(|r| serde_json::from_str::<ReleaseAsk>(&r.input).unwrap().window));
}

#[test_id(tqlle29)]
#[test]
fn a_release_duty_is_asked_of_the_disk_only_when_the_link_moved_the_duty_moved_or_the_turn_catches_up() {
    let w = world(vec![duty("n", "WAITING", Some("release-active=r2"))]);
    let moved_item = turn(&w, Event::Woke, &["store:lifecycle/sp-a"], &carry(NO_IDS), NOW_MS);
    assert!(asked(&moved_item, RELEASE).is_empty());
    let link = turn(&w, Event::Woke, &["releases-here/current"], &carry(NO_IDS), NOW_MS);
    assert_eq!(asked(&link, RELEASE).len(), 1);
    let mine = turn(&w, Event::Woke, &["store:duties/n"], &carry(NO_IDS), NOW_MS);
    assert_eq!(asked(&mine, RELEASE).len(), 1);
    assert_eq!(asked(&boot(&w, &carry(NO_IDS)), RELEASE).len(), 1);
}

#[test_id(txtl2f2)]
#[test]
fn an_overdue_duty_is_published_when_the_topic_does_not_hold_it_and_not_when_it_does() {
    let late = Duty { overdue: true, ..waiting_on("d1", "LANDED") };
    let w = world(vec![late.clone()]);
    let first = boot(&w, &carry("it"));
    let [change] = &publishes(&first)[..] else { panic!("expected one publish") };
    assert_eq!((change.prefix.as_str(), change.seq), ("duty/o", 3));
    assert_eq!(change.set["d1"]["state"], "OVERDUE");
    assert_eq!(first.carry.held["d1"].topic["state"], "OVERDUE");
    assert!(publishes(&boot(&w, &first.carry)).is_empty());
}

#[test_id(t9csqha)]
#[test]
fn a_topic_that_holds_the_wrong_value_is_replaced_with_the_open_one() {
    let due = duty("d1", "DUE", None);
    let stale = Carry {
        held: [("d1".to_string(), Held { owner: "o".into(), version: 2, topic: due.topic_value("OVERDUE") })].into(),
        ..carry(NO_IDS)
    };
    let d = boot(&world(vec![due]), &stale);
    assert_eq!(publishes(&d)[0].set["d1"]["state"], "DUE");
    assert_eq!(d.carry.held["d1"].topic["state"], "DUE");
}

#[test_id(tajbvic)]
#[test]
fn a_duty_that_is_no_longer_open_has_its_topic_cleared_and_forgotten() {
    let held = Carry {
        held: [("gone".to_string(), Held { owner: "own".into(), version: 4, topic: json!({"state": "DUE"}) })].into(),
        ..carry(NO_IDS)
    };
    let d = boot(&world(vec![]), &held);
    let [change] = &publishes(&d)[..] else { panic!("expected one clear") };
    assert_eq!((change.prefix.as_str(), change.clear.as_slice(), change.seq), ("duty/own", ["gone".to_string()].as_slice(), 5));
    assert!(d.carry.held.is_empty());
    let mut cut = world(vec![]);
    cut.next = Some("d-9");
    assert!(publishes(&boot(&cut, &held)).is_empty());
}

#[test_id(tyxlvyt)]
#[test]
fn a_boot_or_an_overflow_looks_at_every_open_duty_and_a_moved_key_it_does_not_read_looks_at_nothing() {
    let mut w = world(vec![waiting_on("d1", "LANDED")]);
    w.items = vec![("it", "LANDED")];
    assert_eq!(marks(&turn(&w, Event::Woke, &["store:*"], &carry("it"), NOW_MS)).len(), 1);
    assert_eq!(marks(&boot(&w, &carry("it"))).len(), 1);
    let quiet = turn(&w, Event::Woke, &["store:readiness/x", "other"], &carry("it"), NOW_MS);
    assert!(quiet.effects.is_empty() && quiet.next_wake_ms.is_none());
}

#[test_id(tg7i3qc)]
#[test]
fn a_wake_with_facts_the_scheduler_could_not_fetch_decides_nothing() {
    let event = Event::Woke;
    let d = Decide::default().decide(&Input {
        event: &event,
        now_ms: NOW_MS,
        facts: Err("store down"),
        delivered: &[],
        carried: &Carry::default(),
        config: &config(),
    });
    assert!(d.effects.is_empty() && d.carry == Carry::default());
    let w = world(vec![waiting_on("d1", "LANDED")]);
    assert_eq!(boot(&w, &Carry::default()).carry.ids.as_deref(), Some("it"));
}

#[test_id(tuvfhag)]
#[test]
fn a_failed_request_a_heard_event_and_an_unknown_answer_ask_for_nothing() {
    let w = world(vec![]);
    for event in [
        Event::Answered { asked: Asked { name: STORE_CALL.into(), input: mark_input("due") }, outcome: Outcome::Failed("x".into()) },
        Event::Heard { tag: "t".into(), body: String::new() },
        answered("other", "", "{}"),
    ] {
        let d = turn(&w, event, &[], &Carry::default(), NOW_MS);
        assert!(d.effects.is_empty() && d.next_wake_ms.is_none());
    }
    let due = waiting_on("d1", "LANDED");
    let succeeded = answered(STORE_CALL, &mark_input("due"), &serde_json::to_string(&due).unwrap());
    assert_eq!(turn(&w, succeeded, &[], &Carry::default(), NOW_MS).effects.len(), 1);
}

#[test_id(tslji6h)]
#[test]
fn a_page_that_left_duties_out_is_walked_on_from_its_last_and_none_of_its_topics_are_cleared_until_it_is_whole() {
    let mut first = world(vec![waiting_on("d1", "LANDED")]);
    first.items = vec![("it", "LANDED")];
    first.next = Some("d1");
    let held = Carry {
        held: [("gone".to_string(), Held { owner: "o".into(), version: 1, topic: json!({"state": "DUE"}) })].into(),
        ..carry("it")
    };
    let d = boot(&first, &held);
    assert_eq!(marks(&d).len(), 1);
    assert_eq!((d.carry.after.as_str(), d.next_wake_ms), ("d1", Some(NOW_MS)));
    assert!(publishes(&d).is_empty() && d.carry.held.contains_key("gone"));
    let mut second = world(vec![waiting_on("d2", "LANDED")]);
    second.items = vec![("it", "LANDED")];
    let d = boot(&second, &d.carry);
    assert_eq!(marks(&d), [("due".to_string(), "duties/d2/due/3".to_string())]);
    assert_eq!(d.carry.after, NO_CURSOR);
    assert!(publishes(&d).is_empty() && d.carry.held.contains_key("gone"));
    assert_eq!(boot(&world(vec![]), &d.carry).carry.held.len(), 0);
    assert_eq!(Carry::default().after, NO_CURSOR);
    let cursor = Arg::carried("/after", NO_CURSOR); // not a path: a JSON pointer into the carry
    let after = Decide::default()
        .declares()
        .iter()
        .any(|a| matches!(a, Ask::Read { fact, argv } if fact == OPEN && argv.contains(&cursor)));
    assert!(after);
}

#[test_id(tdrpn5o)]
#[test]
fn every_carry_field_survives_the_declared_rows() {
    let carry = Carry {
        held: [("d-1".to_string(), Held { owner: "o".into(), version: 4, topic: json!({"due": true}) })].into(),
        ids: Some("d-1,d-2".into()),
        asks: Some("sp-q".into()),
        after: "d-9".into(),
    };
    let body = serde_json::to_string(&carry).unwrap();
    let rows = task_kernel::decide::split::<Decide>(&body);
    let back: Carry = serde_json::from_str(&task_kernel::decide::join::<Decide>(&rows)).unwrap();
    assert_eq!(back, carry);
}

#[test_id(twe4mxz)]
#[test]
fn the_follow_through_duty_of_an_answered_ask_is_marked_due_on_the_turn_that_delivers_the_ask() {
    let follow_through = Duty {
        owner: "concierge".into(),
        item: Some("sp-a".into()),
        ..duty("d1", "WAITING", Some("ask-answered=sp-q"))
    };
    let mut w = world(vec![follow_through]);
    w.asks = vec![("sp-q", "OPEN")];
    let first = boot(&w, &Carry::default());
    w.asks = vec![("sp-q", "ANSWERED")];
    let d = turn(&w, Event::Woke, &["store:asks/sp-q"], &first.carry, NOW_MS);
    assert_eq!(marks(&d), [("due".to_string(), "duties/d1/due/3".to_string())]);
}

#[test_id(t1t8yem)]
#[test]
fn a_duty_an_answered_ask_is_still_owed_is_asked_to_open_and_asked_again_while_owed() {
    let mut w = world(vec![]);
    w.owed = vec!["sp-q"];
    let d = turn(&w, Event::Woke, &["store:asks/sp-q"], &Carry::default(), NOW_MS);
    let calls: Vec<_> = asked(&d, STORE_CALL)
        .iter()
        .filter_map(|r| decider::store_argv(&r.input))
        .collect();
    assert_eq!(calls, [["open-ask-duty", "sp-q"].map(String::from)]);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + REDRIVE_MS));
    w.owed = vec![];
    let settled = turn(&w, Event::Woke, &[], &d.carry, NOW_MS + REDRIVE_MS);
    assert!(asked(&settled, STORE_CALL).is_empty());
    assert_eq!(settled.next_wake_ms, None);
}

#[test_id(t65wd98)]
#[test]
fn an_answered_ask_whose_item_has_no_note_is_noted_and_noted_again_while_owed() {
    let mut w = world(vec![]);
    w.notes_owed = vec!["sp-q"];
    let d = turn(&w, Event::Woke, &["store:asks/sp-q"], &Carry::default(), NOW_MS);
    let calls: Vec<_> = asked(&d, STORE_CALL)
        .iter()
        .filter_map(|r| decider::store_argv(&r.input))
        .collect();
    assert_eq!(calls, [["note-ask-answer", "sp-q"].map(String::from)]);
    assert_eq!(d.next_wake_ms, Some(NOW_MS + REDRIVE_MS));
    w.notes_owed = vec![];
    let settled = turn(&w, Event::Woke, &[], &d.carry, NOW_MS + REDRIVE_MS);
    assert!(asked(&settled, STORE_CALL).is_empty());
    assert_eq!(settled.next_wake_ms, None);
}
