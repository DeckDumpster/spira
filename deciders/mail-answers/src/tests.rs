use decider::Facts;
use serde_json::json;

use super::*;

const NOW: u64 = 1_000_000;
const CADENCE_MS: u64 = 20_000;

fn config() -> Config {
    Config {
        gap_ms: CADENCE_MS,
        readers: "ann".into(),
        no_store: false,
        retries: 3,
    }
}

fn turn_with(config: &Config, carried: &Carry, event: &Event, now_ms: u64) -> Decision<Carry> {
    Decide.decide(&Input {
        event,
        now_ms,
        facts: Ok(&Facts::default()),
        delivered: &[],
        carried,
        config,
    })
}

fn turn(carried: &Carry, event: &Event) -> Decision<Carry> {
    turn_with(&config(), carried, event, NOW)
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

fn observed_with(config: &Config, carried: &Carry, replies: Vec<Reply>, unread: Mailboxes, now_ms: u64) -> Decision<Carry> {
    let body = serde_json::to_string(&Snapshot { replies, unread }).unwrap();
    turn_with(config, carried, &answer(OBSERVE, "", Outcome::Succeeded(body)), now_ms)
}

fn observed(replies: Vec<Reply>, unread: Mailboxes) -> Decision<Carry> {
    observed_with(&config(), &Carry::default(), replies, unread, NOW)
}

fn orig(bead: &str, kind: &str, work: &str) -> Option<Orig> {
    Some(Orig {
        bead: bead.into(),
        kind: kind.into(),
        work_bead: work.into(),
        subject: "Subj".into(),
    })
}

fn reply(o: Option<Orig>) -> Reply {
    Reply {
        key: "k".into(),
        actor: "ann".into(),
        body: "the answer".into(),
        orig: o,
        ..Reply::default()
    }
}

fn done(r: &mut Reply, steps: &[&str]) {
    r.done = steps.iter().map(|s| s.to_string()).collect();
}

fn boxes(mailbox: &str, ids: &[(&str, Value)]) -> Mailboxes {
    BTreeMap::from([(
        mailbox.to_string(),
        ids.iter().map(|(i, v)| (i.to_string(), v.clone())).collect(),
    )])
}

fn names(requests: &[Request]) -> Vec<&str> {
    requests.iter().map(|r| r.name.as_str()).collect()
}

fn steps(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|r| serde_json::from_str::<Job>(&r.input).unwrap().step)
        .collect()
}

fn requests(d: &Decision<Carry>) -> Vec<Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r.clone()),
            _ => None,
        })
        .collect()
}

/// What one pass over `r` alone asks: the steps its ledger lacks, or the mark that it is complete.
fn asks_for(r: &Reply) -> Vec<Request> {
    requests(&observed(vec![r.clone()], Mailboxes::new()))
}

fn job(r: &Request) -> Job {
    serde_json::from_str(&r.input).unwrap()
}

fn mail_change(set: &[(&str, Value)], clear: &[&str]) -> Change<Value> {
    Change {
        prefix: "mail/op".into(),
        set: set.iter().map(|(i, v)| (i.to_string(), v.clone())).collect(),
        clear: clear.iter().map(|c| c.to_string()).collect(),
        seq: 1,
        event: None,
    }
}

#[test_id(tlpfq80)]
#[test]
fn a_reply_with_no_original_asks_no_step() {
    assert_eq!(steps(&asks_for(&reply(None))), ["complete"]);
}

#[test_id(tz1z7oi)]
#[test]
fn a_reply_to_mail_that_is_no_question_is_noted_on_its_bead_only() {
    let asked = asks_for(&reply(orig("b1", "note", "")));
    assert_eq!(names(&asked), [NOTE]);
    assert_eq!(steps(&asked), ["note-orig"]);
    assert_eq!((asked[0].key.as_str(), asked[0].deadline_ms), ("k/note-orig", STORE_MS));
    let j = job(&asked[0]);
    assert_eq!(j.conn_retries, 3);
    assert_eq!(j.text, "Reply from ann to \"Subj\": the answer");
}

#[test_id(tb8v2sq)]
#[test]
fn a_reply_to_a_question_closes_the_bead_lifts_the_work_and_answers_in_that_order() {
    assert_eq!(names(&asks_for(&reply(orig("b1", "question", "w1")))), [CLOSE, LIFT, ANSWER]);
    assert_eq!(names(&asks_for(&reply(orig("b1", "suit", "")))), [CLOSE]);
    let mut r = reply(orig("b1", "question", "w1"));
    r.channel = "loom".into();
    assert_eq!(job(&asks_for(&r)[2]).channel, "loom", "the ask records how it was answered");
}

#[test_id(tfus7rg)]
#[test]
fn a_reply_with_only_a_work_bead_is_noted_there_and_lifts_it() {
    let asked = asks_for(&reply(orig("", "question", "w1")));
    assert_eq!(names(&asked), [NOTE, LIFT]);
    assert_eq!(steps(&asked), ["note-work", "lift"]);
}

#[test_id(tpdaowv)]
#[test]
fn a_step_the_ledger_records_is_not_asked_again() {
    let mut r = reply(orig("b1", "question", "w1"));
    done(&mut r, &["close", "lift"]);
    assert_eq!(names(&asks_for(&r)), [ANSWER]);
    done(&mut r, &["close", "lift", "answer"]);
    assert_eq!(steps(&asks_for(&r)), ["complete"]);
}

#[test_id(tmuwrvc)]
#[test]
fn a_refused_close_is_noted_and_told_to_the_inbox_then_marked_closed() {
    let mut r = reply(orig("b1", "suit", ""));
    done(&mut r, &["close:refused"]);
    let asked = asks_for(&r);
    assert_eq!(names(&asked), [NOTE, INBOX]);
    assert_eq!(steps(&asked), ["refused-note", "refused-inbox"]);
    assert_eq!(asked[1].deadline_ms, INBOX_MS);
    assert_eq!(job(&asked[1]).subject, "Mail reply to b1 refused as a close");
    done(&mut r, &["close:refused", "refused-note", "refused-inbox"]);
    let asked = asks_for(&r);
    assert_eq!(names(&asked), [MARK]);
    assert_eq!((asked[0].key.as_str(), asked[0].deadline_ms), ("k/mark/close", MARK_MS));
}

#[test_id(trsq5xl)]
#[test]
fn a_step_that_failed_the_maximum_times_is_abandoned_and_said_once() {
    let mut r = reply(orig("b1", "note", ""));
    r.fails.insert("note-orig".into(), MAX_ATTEMPTS);
    let asked = asks_for(&r);
    assert_eq!(names(&asked), [INBOX]);
    let j = job(&asked[0]);
    assert_eq!(j.step, "abandoned-inbox");
    assert_eq!(j.subject, "Mail reply reconciliation gave up");
    assert!(j.text.contains("steps [note-orig] failed 30 times"));
    r.fails.insert("note-orig".into(), MAX_ATTEMPTS - 1);
    assert_eq!(names(&asks_for(&r)), [NOTE]);
    r.fails.insert("note-orig".into(), MAX_ATTEMPTS);
    done(&mut r, &["abandoned-inbox"]);
    assert_eq!(steps(&asks_for(&r)), ["complete"]);
}

#[test_id(th3a3mr)]
#[test]
fn a_wake_asks_one_unjournaled_observe_of_the_mail_and_the_replies_told_what_is_retained() {
    let held = Carry {
        published: BTreeMap::from([("op/m1".to_string(), json!(1)), ("op/m2".to_string(), Value::Null)]),
        seq: 0,
    };
    let d = turn(&held, &Event::Woke);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((p.name.as_str(), p.deadline_ms), (OBSERVE, OBSERVE_MS));
    let asked: ObserveIn = serde_json::from_str(&p.input).unwrap();
    assert!(!asked.mail_only);
    assert_eq!(asked.readers, "ann");
    assert_eq!(asked.published, boxes("op", &[("m1", json!(1))]));
    assert_eq!((d.carry, d.next_wake_ms), (held, None));
}

#[test_id(ta0zh2l)]
#[test]
fn a_delivery_asks_the_unread_mail_alone() {
    let heard = Event::Heard {
        tag: ARRIVED.into(),
        body: String::new(),
    };
    let d = turn(&Carry::default(), &heard);
    let [Effect::Probe(p)] = &d.effects[..] else {
        panic!("{:?}", d.effects)
    };
    assert!(serde_json::from_str::<ObserveIn>(&p.input).unwrap().mail_only);
    let other = Event::Heard {
        tag: "x".into(),
        body: String::new(),
    };
    assert!(turn(&Carry::default(), &other).effects.is_empty());
}

#[test_id(tafn6gc)]
#[test]
fn an_observe_asks_for_the_steps_of_each_reply_with_the_configured_retries() {
    let d = observed(vec![reply(orig("b1", "note", ""))], Mailboxes::new());
    let asked = requests(&d);
    assert_eq!(names(&asked), [NOTE]);
    assert_eq!(job(&asked[0]).conn_retries, 3);
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tv77864)]
#[test]
fn a_reply_with_nothing_left_to_do_is_marked_complete() {
    let d = observed(vec![reply(None)], Mailboxes::new());
    let asked = requests(&d);
    assert_eq!(names(&asked), [MARK]);
    assert_eq!(steps(&asked), ["complete"]);
    assert_eq!(asked[0].key, "k/mark/complete");
}

#[test_id(tzgr8vl)]
#[test]
fn a_reply_already_complete_asks_nothing_of_the_pass() {
    let mut r = reply(None);
    done(&mut r, &["complete"]);
    let unread = boxes("op", &[("m1", json!(1))]);
    let d = observed(vec![r, reply(orig("b1", "note", ""))], unread);
    assert_eq!((d.carry, d.effects), (Carry::default(), vec![]));
}

#[test_id(txi13x4)]
#[test]
fn an_inbox_row_is_reported_unless_the_write_failed_before() {
    let mut r = reply(orig("b1", "note", ""));
    r.fails.insert("note-orig".into(), MAX_ATTEMPTS);
    let d = observed(vec![r.clone()], Mailboxes::new());
    assert_eq!(d.effects.len(), 2);
    let Effect::Publish(report) = &d.effects[1] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(report.prefix, "watch/mail.answers");
    assert!(report.event.as_ref().unwrap().text.starts_with("Mail reply reconciliation gave up: "));
    r.fails.insert("abandoned-inbox".into(), 1);
    let d = observed(vec![r], Mailboxes::new());
    assert_eq!(names(&requests(&d)), [INBOX]);
    assert_eq!(d.effects.len(), 1);
}

#[test_id(tzuyl20)]
#[test]
fn unread_mail_that_is_not_retained_is_published_and_the_seq_moves_to_the_pass() {
    let d = observed(vec![], boxes("op", &[("m1", json!({"s": 1}))]));
    let asked = requests(&d);
    assert_eq!(names(&asked), [PUBLISH]);
    assert_eq!(asked[0].deadline_ms, PUBLISH_MS);
    let change: Change<Value> = serde_json::from_str(&asked[0].input).unwrap();
    assert_eq!(change.prefix, "mail/op");
    assert_eq!(change.set["m1"], json!({"s": 1}));
    assert_eq!(d.carry.seq, NOW);
    assert_eq!(d.carry.published["op/m1"], json!({"s": 1}));
}

#[test_id(t4nwrxx)]
#[test]
fn the_seq_never_goes_back_and_a_quiet_pass_leaves_it() {
    let held = Carry {
        seq: NOW + 10,
        ..Carry::default()
    };
    let unread = boxes("op", &[("m1", json!(1))]);
    let first = observed_with(&config(), &held, vec![], unread.clone(), NOW);
    assert_eq!(first.carry.seq, NOW + 11);
    let quiet = observed_with(&config(), &first.carry, vec![], unread, NOW + 50);
    assert!(quiet.effects.is_empty());
    assert_eq!(quiet.carry.seq, NOW + 11);
}

#[test_id(tlq8zkb)]
#[test]
fn mail_read_since_is_cleared_from_the_topic() {
    let held = Carry {
        published: BTreeMap::from([("op/m1".to_string(), json!(1))]),
        seq: 1,
    };
    let d = observed_with(&config(), &held, vec![], Mailboxes::new(), NOW);
    let change: Change<Value> = serde_json::from_str(&requests(&d)[0].input).unwrap();
    assert_eq!(change.clear, ["m1"]);
    assert!(d.carry.published.is_empty());
}

#[test_id(tlfj0yu)]
#[test]
fn a_blank_store_path_publishes_mail_but_works_no_reply() {
    let no_store = Config {
        no_store: true,
        ..config()
    };
    let unread = boxes("op", &[("m1", json!(1))]);
    let d = observed_with(&no_store, &Carry::default(), vec![reply(orig("b", "note", ""))], unread, NOW);
    assert_eq!(names(&requests(&d)), [PUBLISH]);
}

#[test_id(tt6efix)]
#[test]
fn a_backlog_of_unread_mail_is_published_in_parts_that_each_fit_the_journal() {
    let text = "y".repeat(1_000);
    let ids: Vec<(String, Value)> = (0..60).map(|i| (format!("m{i:03}"), json!(text))).collect();
    let unread = boxes("op", &ids.iter().map(|(i, v)| (i.as_str(), v.clone())).collect::<Vec<_>>());
    let asked = requests(&observed(vec![], unread));
    assert!(asked.len() > 1);
    assert!(asked.iter().all(|r| r.input.len() <= conditions::CHANGE_BYTES));
    assert_eq!(asked.iter().map(|r| r.key.clone()).collect::<BTreeSet<_>>().len(), asked.len());
}

#[test_id(tw3iqi6)]
#[test]
fn a_publish_that_failed_leaves_what_it_touched_unknown_and_one_that_landed_changes_nothing() {
    let input = serde_json::to_string(&mail_change(&[("m1", json!(1))], &["m2"])).unwrap();
    let held = Carry::default();
    for outcome in [Outcome::Failed("broker".into()), Outcome::TimedOut { lost_at_restart: false }] {
        let d = turn(&held, &answer(PUBLISH, &input, outcome));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry.published["op/m1"], Value::Null);
        assert_eq!(d.carry.published["op/m2"], Value::Null);
    }
    let landed = turn(&held, &answer(PUBLISH, &input, Outcome::Succeeded("said".into())));
    assert_eq!((landed.carry, landed.effects), (held, vec![]));
}

#[test_id(txablej)]
#[test]
fn a_lost_publish_is_unknown_and_a_lost_step_marks_nothing() {
    let input = serde_json::to_string(&mail_change(&[("m1", json!(1))], &[])).unwrap();
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let d = turn(&Carry::default(), &answer(PUBLISH, &input, lost.clone()));
    assert_eq!(d.carry.published["op/m1"], Value::Null);
    let step = turn(&Carry::default(), &answer(NOTE, "x", lost));
    assert_eq!((step.carry, step.effects), (Carry::default(), vec![]));
}

#[test_id(tpvuezp)]
#[test]
fn a_publish_lost_under_its_earlier_name_is_still_unknown() {
    let input = serde_json::to_string(&mail_change(&[("m1", json!(1))], &[])).unwrap();
    let lost = Outcome::TimedOut { lost_at_restart: true };
    let d = turn(&Carry::default(), &answer(LEGACY_PUBLISH, &input, lost));
    assert_eq!(d.carry.published["op/m1"], Value::Null);
}

#[test_id(txhnzvr)]
#[test]
fn a_publish_input_that_is_not_a_mail_change_marks_nothing_unknown() {
    let held = Carry::default();
    assert_eq!(unknown(&held, "junk"), held);
    let other = Change::<Value> {
        prefix: "other/op".into(),
        ..mail_change(&[("m1", json!(1))], &[])
    };
    assert_eq!(unknown(&held, &serde_json::to_string(&other).unwrap()), held);
}

#[test_id(tgafz3x)]
#[test]
fn a_step_that_succeeded_is_recorded_in_the_ledger_and_one_that_failed_is_recorded_failed() {
    let input = serde_json::to_string(&Job {
        key: "k".into(),
        step: "note-orig".into(),
        ..Job::default()
    })
    .unwrap();
    let ok = turn(&Carry::default(), &answer(NOTE, &input, Outcome::Succeeded("k/note-orig".into())));
    let marked = requests(&ok);
    assert_eq!((names(&marked), steps(&marked)), (vec![MARK], vec!["note-orig".to_string()]));
    assert_eq!(marked[0].key, "k/mark/note-orig");
    assert_eq!(job(&marked[0]).conn_retries, 3);
    assert_eq!(ok.next_wake_ms, None);
    for failure in [Outcome::Failed("k/note-orig: lifecycle said no".into()), Outcome::TimedOut { lost_at_restart: false }] {
        let failed = turn(&Carry::default(), &answer(NOTE, &input, failure));
        assert_eq!(steps(&requests(&failed)), ["fail:note-orig"]);
        assert_eq!(failed.next_wake_ms, Some(NOW + CADENCE_MS));
    }
}

#[test_id(ttte7zi)]
#[test]
fn a_close_the_lifecycle_refused_is_recorded_as_refused() {
    let ok = turn(&Carry::default(), &answer(CLOSE, "{}", Outcome::Succeeded("k/close:refused".into())));
    assert_eq!(steps(&requests(&ok)), ["close:refused"]);
}

#[test_id(tv9nws3)]
#[test]
fn a_step_lost_at_a_restart_records_nothing_and_is_asked_again_a_cadence_later() {
    let lost = Outcome::TimedOut { lost_at_restart: true };
    for step in [NOTE, CLOSE, LIFT, ANSWER, INBOX] {
        let d = turn(&Carry::default(), &answer(step, "{}", lost.clone()));
        assert!(d.effects.is_empty(), "{step}");
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS), "{step}");
    }
}

#[test_id(trai0ho)]
#[test]
fn an_answer_that_names_no_step_and_a_mark_answer_change_nothing() {
    let none = turn(&Carry::default(), &answer(NOTE, "{}", Outcome::Succeeded("nokey".into())));
    assert_eq!((none.carry, none.effects), (Carry::default(), vec![]));
    for outcome in [Outcome::Succeeded("k/x".into()), Outcome::Failed("no".into())] {
        let d = turn(&Carry::default(), &answer(MARK, "{}", outcome));
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (Carry::default(), vec![], None));
    }
}

#[test_id(tig7qnd)]
#[test]
fn a_failed_or_unreadable_observe_and_a_foreign_answer_change_nothing() {
    for event in [
        answer(OBSERVE, "", Outcome::Failed("no maildir".into())),
        answer(OBSERVE, "", Outcome::TimedOut { lost_at_restart: false }),
        answer(OBSERVE, "", Outcome::Succeeded("not json".into())),
        answer("zzz", "", Outcome::Succeeded(String::new())),
    ] {
        let d = turn(&Carry::default(), &event);
        assert_eq!((d.carry, d.effects, d.next_wake_ms), (Carry::default(), vec![], None));
    }
}

#[test_id(tujl0tw)]
#[test]
fn an_answer_names_its_key_and_step() {
    assert_eq!(key_step("a/b/step: why: more"), Some(("a/b".into(), "step".into())));
    assert_eq!(key_step("k/s"), Some(("k".into(), "s".into())));
    assert_eq!(key_step("nokey"), None);
}

#[test_id(t42n2g1)]
#[test]
fn the_declared_keys_read_as_the_cadence_the_readers_a_blank_store_and_the_retries() {
    let values = |retries: Option<&str>, db: &str| {
        let mut pairs = vec![(CADENCE_KEY, "20"), (READERS_KEY, "ann"), (DB_KEY, db)];
        pairs.extend(retries.map(|r| (RETRIES_KEY, r)));
        Decide::configure(&Values::of(pairs)).unwrap()
    };
    assert_eq!(values(Some("4"), "db"), Config { gap_ms: CADENCE_MS, readers: "ann".into(), no_store: false, retries: 4 });
    assert_eq!(values(None, "").retries, 1);
    assert!(values(Some("x"), "").no_store);
    assert_eq!(Decide::min_gap_ms(&values(None, "db")), CADENCE_MS);
    assert!(Decide::configure(&Values::of([(CADENCE_KEY, "0"), (READERS_KEY, ""), (DB_KEY, "")])).is_err());
}
