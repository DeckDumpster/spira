use super::*;

const NOW_S: u64 = 10_000_000;
const NOW: u64 = NOW_S * 1000;
const FRESH_S: u64 = 3_600;

fn config() -> Config {
    Config {
        cadence_ms: 900_000,
        mailbox: "operator".into(),
        mail: "mail-root".into(),
        fresh_s: FRESH_S,
        label: "ask".into(),
        store_set: true,
    }
}

fn facts(open: &[&str]) -> Facts {
    let rows = |ids: &[&str]| serde_json::to_string(&ids.iter().map(|i| serde_json::json!({ "id": i })).collect::<Vec<_>>()).unwrap();
    Facts {
        reads: [
            (OPEN_ASKS.to_string(), rows(open)),
            (STORE_PROBE.to_string(), "[]".to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn turn(carried: &Carry, event: &Event, facts: Result<&Facts, &str>) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms: NOW,
        facts,
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn answer(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked { name: name.into(), input: String::new() },
        outcome,
    }
}

fn msg(path: &str, subject: &str, age: u64, unread: bool) -> Msg {
    Msg {
        path: path.into(),
        subject: subject.into(),
        mtime: NOW_S - age,
        unread,
        ..Msg::default()
    }
}

fn observed(carry: &Carry, messages: Vec<Msg>, facts: &Facts) -> Decision<Carry> {
    let snapshot = Snapshot { messages, error: None };
    turn(carry, &answer(STATUS, Outcome::Succeeded(serde_json::to_string(&snapshot).unwrap())), Ok(facts))
}

fn archived(d: &Decision<Carry>) -> Vec<String> {
    match d.effects.as_slice() {
        [] => vec![],
        [Effect::Request(r)] => {
            assert_eq!((r.name.as_str(), r.deadline_ms), (ARCHIVE, 5_000));
            let batch: Archive = serde_json::from_str(&r.input).unwrap();
            assert_eq!(batch.mail, "mail-root");
            batch.paths
        }
        other => panic!("{other:?}"),
    }
}

fn paths_archived(mut messages: Vec<Msg>, open: &[&str], closed: &[&str]) -> Vec<String> {
    for m in &mut messages {
        m.bead_closed = m.bead.as_deref().map(|b| closed.contains(&b));
    }
    archived(&observed(&Carry::default(), messages, &facts(open)))
}

#[test_id(tmqwktf)]
#[test]
fn a_wake_probes_the_mailbox_under_the_observe_name_and_changes_nothing_else() {
    let carry = Carry { phase: Phase::Archived };
    let d = turn(&carry, &Event::Woke, Ok(&Facts::default()));
    assert_eq!(
        d.effects,
        [Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: "operator".into(),
            deadline_ms: 10_000,
        })]
    );
    assert_eq!((d.carry, d.next_wake_ms), (carry, None));
}

#[test_id(tcsvfn3)]
#[test]
fn a_stale_read_message_is_archived_and_a_fresh_unread_one_is_kept() {
    let paths = paths_archived(
        vec![
            msg("fresh", "a", 10, true),
            msg("old-unread", "b", 7_200, true),
            msg("read", "c", 10, false),
        ],
        &[],
        &[],
    );
    assert_eq!(paths, ["old-unread", "read"]);
}

#[test_id(tg37vzh)]
#[test]
fn an_urgent_message_outlives_the_fresh_window_but_not_a_week() {
    let mut week = msg("week", "w", URGENT_MAX_S, true);
    week.urgent = true;
    let mut day = msg("day", "d", 86_400, true);
    day.urgent = true;
    assert_eq!(paths_archived(vec![day, week], &[], &[]), ["week"]);
}

#[test_id(tsdgqy9)]
#[test]
fn a_second_copy_of_a_subject_is_archived_even_when_fresh() {
    let paths = paths_archived(vec![msg("new", "same", 1, true), msg("dup", "same", 2, true)], &[], &[]);
    assert_eq!(paths, ["dup"]);
}

#[test_id(t3c3dhu)]
#[test]
fn a_message_naming_an_open_ask_is_kept_whatever_its_age() {
    let mut m = msg("ask", "s", 99_999, false);
    m.bead = Some("sp-1".into());
    assert!(paths_archived(vec![m], &["sp-1"], &[]).is_empty());
}

#[test_id(tetmni0)]
#[test]
fn a_fresh_message_whose_bead_is_closed_is_archived_and_one_whose_bead_is_not_listed_stays() {
    let mut closed = msg("closed", "s", 1, true);
    closed.bead = Some("sp-1".into());
    let mut unknown = msg("unknown", "t", 1, true);
    unknown.bead = Some("sp-2".into());
    assert_eq!(paths_archived(vec![closed, unknown], &[], &["sp-1"]), ["closed"]);
}

#[test_id(tanra9n)]
#[test]
fn a_read_digest_and_a_read_alarm_whose_condition_ended_go_but_a_raised_or_unknown_one_stays() {
    let mut digest = msg("digest", "d", 1, false);
    digest.digest = true;
    let alarm = |path: &str, subject: &str, raised| {
        let mut m = msg(path, subject, 1, false);
        m.condition = Some(format!("owner:{path}"));
        m.condition_raised = raised;
        m
    };
    let paths = paths_archived(
        vec![
            digest,
            alarm("ended", "e", Some(false)),
            alarm("raised", "r", Some(true)),
            alarm("unknown", "u", None),
        ],
        &[],
        &[],
    );
    assert_eq!(paths, ["digest", "ended"]);
}

#[test_id(tju7krf)]
#[test]
fn a_pass_that_keeps_everything_leaves_the_carry_alone_and_asks_for_nothing() {
    let carry = Carry { phase: Phase::Archived };
    let d = observed(&carry, vec![msg("fresh", "a", 1, true)], &facts(&[]));
    assert_eq!((d.carry, d.effects), (carry, vec![]));
}

#[test_id(t467o4m)]
#[test]
fn a_refused_snapshot_an_unset_store_or_label_and_unreadable_facts_decide_nothing() {
    let old = vec![msg("old", "a", 9_000_000, false)];
    let good = facts(&[]);
    let plain = Snapshot { messages: old.clone(), error: None };
    let body = |s: &Snapshot| answer(OBSERVE, Outcome::Succeeded(serde_json::to_string(s).unwrap()));
    let errored = Snapshot { messages: old, error: Some("mailbox not found".into()) };
    let broken = {
        let mut f = good.clone();
        f.reads.insert(OPEN_ASKS.into(), "not json".into());
        f
    };
    let missing_probe = {
        let mut f = good.clone();
        f.reads.remove(STORE_PROBE);
        f
    };
    for (event, facts) in [
        (body(&errored), Ok(&good)),
        (body(&plain), Ok(&broken)),
        (body(&plain), Ok(&missing_probe)),
        (body(&plain), Err("the store is down")),
    ] {
        let d = turn(&Carry::default(), &event, facts);
        assert_eq!((d.carry.phase, d.effects.len()), (Phase::Refused, 0));
    }
    for broken_config in [
        Config { label: " ".into(), ..config() },
        Config { store_set: false, ..config() },
    ] {
        let d = Decide::default().decide(&Input {
            event: &body(&plain),
            now_ms: NOW,
            facts: Ok(&good),
            delivered: &[],
            carried: &Carry::default(),
            config: &broken_config,
        });
        assert_eq!((d.carry.phase, d.effects.len()), (Phase::Refused, 0));
    }
}

#[test_id(t0u920c)]
#[test]
fn the_same_batch_has_the_same_idempotency_key_and_another_batch_does_not() {
    let key = |path: &str| match &observed(&Carry::default(), vec![msg(path, "a", 9_000, false)], &facts(&[])).effects[..] {
        [Effect::Request(r)] => r.key.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(key("p1"), key("p1"));
    assert_ne!(key("p1"), key("p2"));
    assert!(key("p1").starts_with("mail-root/"));
}

#[test_id(tbyqci0)]
#[test]
fn an_archive_that_succeeded_ends_the_pass_and_any_other_ending_leaves_it_decided() {
    let decided = Carry { phase: Phase::Decided };
    let ended = |outcome| turn(&decided, &answer(ARCHIVE, outcome), Ok(&Facts::default())).carry.phase;
    assert_eq!(ended(Outcome::Succeeded("archived 2".into())), Phase::Archived);
    for outcome in [
        Outcome::Failed("archived 1, failed 1".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::TimedOut { lost_at_restart: true },
        Outcome::Shadowed,
    ] {
        assert_eq!(ended(outcome.clone()), Phase::Decided, "{outcome:?}");
    }
}

#[test_id(tmuayjt)]
#[test]
fn an_archive_answer_outside_a_decided_pass_and_an_observe_that_is_not_a_snapshot_change_nothing() {
    let idle = Carry { phase: Phase::Observe };
    for event in [
        answer(ARCHIVE, Outcome::Succeeded("archived 1".into())),
        answer(OBSERVE, Outcome::Succeeded("not json".into())),
        answer(OBSERVE, Outcome::Failed("no mailbox".into())),
        answer(OBSERVE, Outcome::TimedOut { lost_at_restart: true }),
        answer(OBSERVE, Outcome::Shadowed),
    ] {
        let d = turn(&idle, &event, Ok(&facts(&[])));
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (idle.clone(), vec![], None));
    }
}

#[test_id(tzaeqtz)]
#[test]
fn the_next_look_is_when_the_soonest_freshness_runs_out_and_a_message_past_its_window_is_none() {
    let mut urgent = msg("u", "u", 0, false);
    urgent.urgent = true;
    let soon = vec![msg("a", "a", 3_000, true), msg("b", "b", 1_000, true), urgent];
    let d = observed(&Carry::default(), soon, &facts(&[]));
    assert_eq!(d.next_wake_ms, Some(NOW + 600_000));
    for messages in [vec![msg("read", "r", 0, false)], vec![msg("a", "a", 7_200, true)]] {
        assert_eq!(observed(&Carry::default(), messages, &facts(&[])).next_wake_ms, None);
    }
}

#[test_id(tj76moc)]
#[test]
fn the_row_is_configured_by_its_keys_and_an_unreadable_window_or_cadence_refuses_the_task() {
    let ok = [
        (CADENCE_KEY, "900"),
        (MAILBOX_KEY, "operator"),
        (MAIL_KEY, "mail-root"),
        (FRESH_KEY, "3600"),
        (LABEL_KEY, "ask"),
        (DB_KEY, "db"),
    ];
    assert_eq!(Decide::configure(&Values::of(ok)), Ok(config()));
    assert_eq!(Decide::min_gap_ms(&config()), 900_000);
    for (key, bad) in [(FRESH_KEY, "soon"), (CADENCE_KEY, "0")] {
        let set = ok.map(|(k, v)| (k, if k == key { bad } else { v }));
        let why = Decide::configure(&Values::of(set)).unwrap_err();
        assert!(why.contains(key), "{why}");
    }
    let mut unset = ok;
    unset[5].1 = "";
    assert!(!Decide::configure(&Values::of(unset)).unwrap().store_set);
}

#[test_id(telmy57)]
#[test]
fn the_open_asks_are_listed_under_the_configured_label_and_no_closed_list_is_declared() {
    let asks = Decide::for_config(&config()).unwrap();
    let argv = |fact: &str| match asks.declares().iter().find(|a| matches!(a, Ask::Read { fact: f, .. } if f == fact)) {
        Some(Ask::Read { argv, .. }) => argv.clone(),
        other => panic!("{other:?}"),
    };
    let text = |fact| {
        argv(fact)
            .into_iter()
            .map(|a| match a {
                Arg::Text(t) => t,
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(
        text(OPEN_ASKS),
        "content list --status open,in_progress,blocked,deferred --label ask --limit 0 --brief --json"
    );
    assert_eq!(asks.declares().len(), 2, "the open asks and the control are the only reads declared as facts");
    assert_eq!(text(STORE_PROBE), "content list --limit 1 --brief --json");
}

#[test_id(tdngi0x)]
#[test]
fn the_mail_root_and_the_mailbox_directories_are_watched() {
    assert_eq!(
        Decide::watched_paths(&config()),
        [
            PathBuf::from("mail-root"),
            PathBuf::from("mail-root/operator/new"),
            PathBuf::from("mail-root/operator/cur"),
        ]
    );
}

fn named(path: &str, subject: &str, bead: &str) -> Msg {
    let mut m = msg(path, subject, 10, true);
    m.bead = Some(bead.into());
    m
}

fn looked_up(d: &Decision<Carry>) -> Lookup {
    match d.effects.as_slice() {
        [Effect::Probe(r)] => {
            assert_eq!((r.name.as_str(), r.deadline_ms), (STATUS, STATUS_DEADLINE_MS));
            serde_json::from_str(&r.input).unwrap()
        }
        other => panic!("{other:?}"),
    }
}

#[test_id(tpq0v1d)]
#[test]
fn the_mailbox_answer_asks_the_status_of_the_beads_fresh_messages_name_that_are_not_open_asks_and_decides_nothing_yet() {
    let mut old = msg("old", "o", 9_000, true);
    old.bead = Some("sp-old".into());
    let messages = vec![
        named("a", "a", "sp-1"),
        named("b", "b", "sp-1"),
        named("c", "c", "sp-open"),
        old,
        msg("none", "n", 10, true),
    ];
    let snapshot = Snapshot { messages, error: None };
    let body = serde_json::to_string(&snapshot).unwrap();
    let d = turn(&Carry::default(), &answer(OBSERVE, Outcome::Succeeded(body)), Ok(&facts(&["sp-open"])));
    let lookup = looked_up(&d);
    assert_eq!(lookup.beads, ["sp-1"]);
    assert_eq!(lookup.snapshot, snapshot);
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tm8xk3w)]
#[test]
fn a_mailbox_naming_no_bead_to_look_up_is_decided_from_the_observe_answer_alone() {
    let snapshot = Snapshot { messages: vec![msg("old", "a", 9_000_000, false)], error: None };
    let body = serde_json::to_string(&snapshot).unwrap();
    let d = turn(&Carry::default(), &answer(OBSERVE, Outcome::Succeeded(body)), Ok(&facts(&[])));
    assert_eq!(archived(&d), ["old"]);
}

#[test_id(tn4zr7e)]
#[test]
fn a_fresh_message_whose_beads_status_could_not_be_read_is_kept() {
    let mut unread = named("unread", "s", "sp-1");
    unread.bead_closed = None;
    let mut open = named("open", "t", "sp-2");
    open.bead_closed = Some(false);
    let mut closed = named("closed", "u", "sp-3");
    closed.bead_closed = Some(true);
    assert_eq!(archived(&observed(&Carry::default(), vec![unread, open, closed], &facts(&[]))), ["closed"]);
}

#[test_id(tz2hb9s)]
#[test]
fn a_refused_observe_asks_no_status_and_a_status_answer_without_facts_decides_nothing() {
    let snapshot = Snapshot { messages: vec![named("a", "a", "sp-1")], error: None };
    let body = serde_json::to_string(&snapshot).unwrap();
    for event in [OBSERVE, STATUS] {
        let d = turn(&Carry::default(), &answer(event, Outcome::Succeeded(body.clone())), Err("the store is down"));
        assert_eq!((d.carry.phase, d.effects.len()), (Phase::Refused, 0), "{event}");
    }
}

#[test_id(tr6ke2j)]
#[test]
fn one_pass_asks_the_status_of_no_more_beads_than_fit_the_status_deadline() {
    let messages: Vec<Msg> = (0..STATUS_MAX_BEADS + 5).map(|i| named(&format!("m{i}"), &format!("s{i}"), &format!("sp-{i:02}"))).collect();
    let body = serde_json::to_string(&Snapshot { messages, error: None }).unwrap();
    let d = turn(&Carry::default(), &answer(OBSERVE, Outcome::Succeeded(body)), Ok(&facts(&[])));
    let beads = looked_up(&d).beads;
    assert_eq!(beads.len(), STATUS_MAX_BEADS);
    assert_eq!(beads[0], "sp-00");
}
