//! Every decision `queue.step` makes, each made by the decider: an event, a time and the store's
//! facts go in; the effects, the carry and the next wake come out.

use super::tests::{names, observed, only, requests, NOW};
use super::*;
use decider::Facts;

fn decide_on(
    event: &Event,
    carried: &Carry,
    now_ms: u64,
    facts: Result<&Facts, &str>,
    config: &Config,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config,
    })
}

/// Open round `b1` of repository `r` as the store lists it, version 3, with `extra` fields over
/// the batcher's defaults; an empty `pr` is a round with no pull request.
fn round(extra: &[(&str, &str)]) -> serde_json::Value {
    let mut fields = vec![
        ("forge.phase", "open"),
        ("owner", "batcher"),
        ("branch", "queue/b1"),
        ("head", "head1"),
        ("members", "sp-a:t1 sp-b:t2"),
        ("pr", "41"),
        ("opened", "100"),
        ("version", "3"),
    ];
    fields.extend_from_slice(extra);
    let round: serde_json::Map<String, serde_json::Value> = fields
        .iter()
        .map(|(k, v)| (k.to_string(), serde_json::json!(v)))
        .collect();
    serde_json::json!({
        "key": "batches/r/b1",
        "create_rev": { "main": 1 },
        "value": { "data": { "batch_id": "b1", "repo": "r", "state": "Open", "round": round } },
    })
}

/// What the store, the observe and the forge say, and the config the decider is given.
#[derive(Clone)]
struct World {
    snap: Snapshot,
    rounds: Vec<serde_json::Value>,
    forge: RepoAnswer,
    config: Config,
    store_down: Option<&'static str>,
}

impl World {
    /// Repository `r` in `mode` on base `base1`, its round `b1` open with pull request 41.
    fn new(mode: &str) -> World {
        World {
            snap: Snapshot {
                repos: [("r".to_string(), repo(mode))].into(),
                world_running: true,
                batches_on_store: true,
            },
            rounds: vec![round(&[])],
            forge: RepoAnswer::default(),
            config: Config::default(),
            store_down: None,
        }
    }

    fn round(mut self, extra: &[(&str, &str)]) -> World {
        self.rounds = vec![round(extra)];
        self
    }

    fn no_round(mut self) -> World {
        self.rounds.clear();
        self
    }

    fn said(mut self, pr_state: &str, status: Option<&str>) -> World {
        self.forge.pr_state = Some(pr_state.into());
        self.forge.status = status.map(str::to_string);
        self
    }

    /// The pending check lists run `id` (started, last active at those seconds); `None` leaves them unread.
    fn run(mut self, started: Option<u64>, last_activity: Option<u64>) -> World {
        self.forge.run = Some(RunRead {
            id: "run1".into(),
            started,
            last_activity,
            timeout_sec: 0,
        });
        self
    }

    fn base_moved(mut self) -> World {
        self.repo_mut().sealed_base = Some("older".into());
        self
    }

    /// A standing publish record for pull request 8, whose check the forge calls `status`.
    fn publishing(mut self, status: &str) -> World {
        self.repo_mut().publish_rec = Some(PublishRec {
            pr: 8,
            head: "h".into(),
            branch: "p".into(),
        });
        self.forge.publish_status = Some(status.into());
        self
    }

    fn retries(mut self, pinned: &str) -> World {
        self.config =
            Config::new([("SPIRA_QUEUE_INFRA_RETRIES".to_string(), pinned.to_string())].into());
        self
    }

    fn repo_mut(&mut self) -> &mut Repo {
        self.snap.repos.get_mut("r").expect("repository r")
    }

    fn facts(&self) -> Facts {
        let listed = serde_json::json!({ "ok": { "items": self.rounds, "list_rev": 9 } });
        Facts {
            reads: [
                (IN_DELIVERY.to_string(), "[]".to_string()),
                (BATCHES.to_string(), listed.to_string()),
            ]
            .into(),
            ..Facts::default()
        }
    }

    fn turn(&self, event: Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        let facts = self.facts();
        let facts = match self.store_down {
            Some(why) => Err(why),
            None => Ok(&facts),
        };
        decide_on(&event, carried, now_ms, facts, &self.config)
    }

    /// The observe's answer, then the forge's to the read it planned, if it planned one.
    fn look(&self, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        let planned = self.turn(observed(&self.snap), carried, now_ms);
        let Some(read) = requests(&planned)
            .into_iter()
            .find(|r| r.name == FORGE_READ)
            .cloned()
        else {
            return planned;
        };
        let answer = ForgeAnswer {
            repos: self
                .snap
                .repos
                .keys()
                .map(|name| (name.clone(), self.forge.clone()))
                .collect(),
        };
        let body = serde_json::to_string(&answer).unwrap();
        self.answer(&read, Answer::Succeeded(body), carried, now_ms)
    }

    fn answer(
        &self,
        asked: &Request,
        outcome: Answer,
        carried: &Carry,
        now_ms: u64,
    ) -> Decision<Carry> {
        let event = Event::Answered {
            asked: Asked {
                name: asked.name.clone(),
                input: asked.input.clone(),
            },
            outcome,
        };
        self.turn(event, carried, now_ms)
    }

    fn ran(
        &self,
        task: &str,
        key: &str,
        exit: Exit,
        carried: &Carry,
        now_ms: u64,
    ) -> Decision<Carry> {
        let ran = UnitRan {
            handle: UnitHandle::of(task, key).unwrap(),
            exit,
            duration_ms: 0,
        };
        let event = Event::Heard {
            tag: UNIT_RAN.into(),
            body: serde_json::to_string(&ran).unwrap(),
        };
        self.turn(event, carried, now_ms)
    }
}

fn repo(mode: &str) -> Repo {
    Repo {
        mode: mode.into(),
        base_sha: "base1".into(),
        ..Repo::default()
    }
}

fn ok() -> Answer {
    Answer::Succeeded(String::new())
}

fn lost() -> Answer {
    Answer::TimedOut {
        lost_at_restart: true,
    }
}

fn step_in(r: &Request) -> Step {
    serde_json::from_str(&r.input).expect("a request's input is its Step")
}

fn emitted(d: &Decision<Carry>) -> Vec<(&str, &str)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Emit { stream, tag, .. } => Some((stream.as_str(), tag.as_str())),
            _ => None,
        })
        .collect()
}

fn state_of(c: &Carry) -> State {
    c.repos.get("r").map_or(State::Idle, |rc| rc.state)
}

fn rc(c: &Carry) -> &RepoCarry {
    c.repos.get("r").expect("repository r is carried")
}

fn waiting(c: &Carry) -> &Waiting {
    rc(c).waiting.as_ref().expect("r waits on something")
}

fn green() -> World {
    World::new("queue.local").said("OPEN", Some("green"))
}

fn red() -> World {
    World::new("queue.local").said("OPEN", Some("red"))
}

fn fault() -> World {
    World::new("queue.local").said("OPEN", Some("harness_fault"))
}

/// A green batch asked to push, and the decision its push answering `outcome` makes.
fn pushed(w: &World, outcome: Answer) -> (Decision<Carry>, Decision<Carry>) {
    let pushed = w.look(&Carry::default(), NOW);
    let push = only(&pushed, PUSH).clone();
    let after = w.answer(&push, outcome, &pushed.carry, NOW);
    (pushed, after)
}

/// A pushed batch asked to land, and the decision its land answering `outcome` makes.
fn landed(w: &World, outcome: Answer) -> (Decision<Carry>, Decision<Carry>) {
    let (_, landing) = pushed(w, ok());
    let land = only(&landing, LAND).clone();
    let after = w.answer(&land, outcome, &landing.carry, NOW);
    (landing, after)
}

/// A red batch judged from `at_ms`: the decision that starts the leg, and the leg's key.
fn judging(at_ms: u64) -> (Decision<Carry>, String) {
    let d = red().look(&Carry::default(), at_ms);
    let leg = only(&d, JUDGEMENT).key.clone();
    (d, leg)
}

/// A harness fault rerun at 1 000 ms whose rerun has answered: the carry it leaves.
fn rerun_answered(w: &World) -> Carry {
    let first = w.look(&Carry::default(), 1_000);
    let rerun = only(&first, RERUN).clone();
    w.answer(&rerun, ok(), &first.carry, 1_001).carry
}

#[test_id(ttvq4w1)]
#[test]
fn a_world_that_is_not_running_changes_nothing_and_asks_for_nothing() {
    let w = green();
    assert_eq!(
        names(&w.look(&Carry::default(), NOW)),
        [PUSH],
        "a running world pushes it"
    );
    let mut stopped = w.clone();
    stopped.snap.world_running = false;
    let d = stopped.look(&Carry::default(), NOW);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tj12vla)]
#[test]
fn a_repo_whose_store_could_not_be_read_is_left_as_it_was() {
    let pending = World::new("queue.local").said("OPEN", Some("pending"));
    let carried = pending.look(&Carry::default(), NOW).carry;
    assert_eq!(state_of(&carried), State::Waiting);
    let gone = pending.clone().no_round().look(&carried, NOW + 1);
    assert_eq!(
        state_of(&gone.carry),
        State::Idle,
        "a readable store with no batch moves it"
    );
    let mut down = pending.no_round();
    down.store_down = Some("the store is down");
    let d = down.look(&carried, NOW + 1);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, carried);
}

#[test_id(t1u3avz)]
#[test]
fn a_repo_whose_batch_is_gone_goes_idle_waits_on_nothing_and_asks_for_nothing() {
    let pending = World::new("queue.local").said("OPEN", Some("pending"));
    let carried = pending.look(&Carry::default(), NOW).carry;
    assert_eq!(state_of(&carried), State::Waiting);
    let d = pending.no_round().look(&carried, NOW + 1);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(state_of(&d.carry), State::Idle);
    assert_eq!(rc(&d.carry).waiting, None);
}

#[test_id(tarm001)]
#[test]
fn a_green_batch_whose_auto_merge_is_armed_is_not_pushed_and_one_that_is_not_armed_is() {
    let armed = green().round(&[("forge.phase", "armed")]);
    let d = armed.look(&Carry::default(), NOW);
    assert!(!names(&d).contains(&PUSH), "{:?}", d.effects);
    assert_eq!(state_of(&d.carry), State::Waiting);
    let open = green().round(&[("forge.phase", "open")]);
    let d = open.look(&Carry::default(), NOW);
    assert_eq!(only(&d, PUSH).key, "r/queue/b1/head1");
}

#[test_id(tarm002)]
#[test]
fn an_armed_batch_the_forge_merged_is_reconciled_and_no_not_landed_mail_is_sent() {
    let armed = World::new("queue.local")
        .round(&[("forge.phase", "armed")])
        .said("MERGED", None);
    let d = armed.look(&Carry::default(), NOW);
    assert_eq!(names(&d), [RECONCILE]);
    assert!(!names(&d).contains(&NOTIFY), "{:?}", d.effects);
}

#[test_id(tarm003)]
#[test]
fn an_armed_batch_keeps_waiting_while_its_pull_request_is_open_and_is_reconciled_once_merged() {
    let open = green().round(&[("forge.phase", "armed")]);
    let first = open.look(&Carry::default(), NOW);
    let again = open.look(&first.carry, NOW + 1);
    assert!(!names(&again).contains(&PUSH), "{:?}", again.effects);
    let merged = World::new("queue.local")
        .round(&[("forge.phase", "armed")])
        .said("MERGED", None);
    assert_eq!(names(&merged.look(&again.carry, NOW + 2)), [RECONCILE]);
}

#[test_id(tztqn13)]
#[test]
fn a_green_batch_whose_base_has_not_moved_is_pushed_under_a_key_of_branch_and_head() {
    let d = green().look(&Carry::default(), NOW);
    assert_eq!(names(&d), [PUSH]);
    let push = only(&d, PUSH);
    assert_eq!(push.key, "r/queue/b1/head1");
    let s = step_in(push);
    assert_eq!(
        (s.batch.as_str(), s.version, s.members),
        ("b1", 3, vec!["sp-a".to_string(), "sp-b".to_string()])
    );
    assert_eq!(state_of(&d.carry), State::Pushing);
}

#[test_id(t13mw13)]
#[test]
fn a_green_batch_sealed_on_a_base_that_has_moved_is_swept_not_pushed() {
    let d = green().base_moved().look(&Carry::default(), 77);
    assert_eq!(names(&d), [SWEEP]);
    assert_eq!(only(&d, SWEEP).key, "r/77");
    assert_eq!(state_of(&d.carry), State::Settling);
}

#[test_id(trodyhd)]
#[test]
fn a_batch_whose_check_is_pending_waits_on_the_check_and_asks_for_nothing() {
    let d = World::new("queue.local")
        .said("OPEN", Some("pending"))
        .look(&Carry::default(), 9);
    assert!(names(&d).is_empty(), "{:?}", d.effects);
    assert_eq!(state_of(&d.carry), State::Waiting);
    let w = waiting(&d.carry);
    assert_eq!(
        (w.on.as_str(), w.id.as_str(), w.since_ms),
        ("check", "b1:3", 9)
    );
}

#[test_id(tjm3ai1)]
#[test]
fn a_batch_a_hand_owns_is_waited_on_by_its_owner_and_never_pushed() {
    let d = green()
        .round(&[("owner", "concierge")])
        .look(&Carry::default(), 9);
    assert!(!names(&d).contains(&PUSH), "{:?}", d.effects);
    let w = waiting(&d.carry);
    assert_eq!((w.on.as_str(), w.owner.as_str()), ("batch", "concierge"));
}

#[test_id(twnlzqr)]
#[test]
fn a_red_batch_starts_one_judgement_leg_and_waits_for_its_unit_ran() {
    let (d, leg) = judging(1_000);
    assert_eq!(names(&d), [JUDGEMENT]);
    assert_eq!(state_of(&d.carry), State::Judging);
    let r = rc(&d.carry);
    assert_eq!(r.leg.as_deref(), Some(leg.as_str()));
    assert_eq!((r.leg_at_ms, r.base.as_str()), (1_000, "base1"));
    let w = waiting(&d.carry);
    assert_eq!(
        (w.on.as_str(), w.ends_by.as_str()),
        ("unit", "verdict leg unit.ran")
    );
}

#[test_id(tjf47e3)]
#[test]
fn a_red_batch_judged_less_than_a_cadence_ago_is_not_judged_again() {
    let (d, leg) = judging(1_000);
    let failed = red().ran(NAME, &leg, Exit::Code(1), &d.carry, 2_000);
    assert_eq!(names(&failed), [NOTIFY]);
    assert!(step_in(only(&failed, NOTIFY)).about_verdict);
    let soon = red().look(&failed.carry, 1_000 + CADENCE_MS - 1);
    assert!(names(&soon).is_empty(), "{:?}", soon.effects);
    let due = red().look(&failed.carry, 1_000 + CADENCE_MS);
    assert_eq!(names(&due), [JUDGEMENT]);
}

#[test_id(tmzp09h)]
#[test]
fn a_harness_fault_is_rerun_until_the_pinned_retries_are_spent_then_a_hand_is_told() {
    let w = fault().retries("1");
    let first = w.look(&Carry::default(), 1_000);
    assert_eq!(names(&first), [RERUN]);
    assert_eq!(rc(&first.carry).fault_retries, 1);
    let carried = rerun_answered(&w);
    let spent = w.look(&carried, 1_000 + CADENCE_MS);
    assert_eq!(names(&spent), [NOTIFY]);
    assert_eq!(rc(&spent.carry).fault_retries, 1);
    assert!(step_in(only(&spent, NOTIFY))
        .subject
        .contains("retries spent"));
}

#[test_id(tnv9igu)]
#[test]
fn a_batch_whose_workflow_the_repo_does_not_have_is_mailed_once_and_never_rerun() {
    let w = World::new("queue.local").said("OPEN", Some("harness_fault\nmissing-workflow: Gate"));
    let first = w.look(&Carry::default(), 1_000);
    assert_eq!(names(&first), [NOTIFY]);
    assert!(step_in(only(&first, NOTIFY))
        .subject
        .contains("r has no workflow Gate"));
    let again = w.look(&first.carry, 1_000 + CADENCE_MS);
    assert!(names(&again).is_empty(), "{:?}", again.effects);
}

#[test_id(tf3xrtp)]
#[test]
fn a_harness_fault_seen_inside_one_cadence_of_the_last_is_left_for_the_next_look() {
    let w = fault();
    let carried = rerun_answered(&w);
    let soon = w.look(&carried, 1_000 + CADENCE_MS - 1);
    assert!(names(&soon).is_empty(), "{:?}", soon.effects);
    assert_eq!(names(&w.look(&carried, 1_000 + CADENCE_MS)), [RERUN]);
}

#[test_id(th136hk)]
#[test]
fn a_batch_whose_pull_request_ended_is_reconciled_and_remembered_as_ended() {
    let d = World::new("queue.local")
        .said("MERGED", None)
        .look(&Carry::default(), NOW);
    assert_eq!(names(&d), [RECONCILE]);
    assert_eq!(only(&d, RECONCILE).key, "b1");
    assert_eq!(state_of(&d.carry), State::Settling);
    let r = rc(&d.carry);
    assert_eq!(
        (r.ended.as_deref(), r.ended_state),
        (Some("b1:3"), PrState::Merged)
    );
}

#[test_id(tpc8qiu)]
#[test]
fn a_batcher_batch_that_has_no_pull_request_yet_is_swept_to_open_one() {
    let d = World::new("queue.local")
        .round(&[("pr", "")])
        .look(&Carry::default(), 12);
    assert_eq!(names(&d), [SWEEP]);
    assert_eq!(only(&d, SWEEP).key, "r/opening/12");
    assert_eq!(state_of(&d.carry), State::Waiting);
}

#[test_id(tb6il0a)]
#[test]
fn a_batch_owed_a_verdict_flip_is_reconciled_once_per_cadence() {
    let w = World::new("queue")
        .round(&[("flip_rerun", "1")])
        .said("OPEN", Some("red"));
    let d = w.look(&Carry::default(), 2_000);
    assert_eq!(names(&d), [RECONCILE]);
    assert_eq!(only(&d, RECONCILE).key, "b1/flip/2000");
    assert_eq!(state_of(&d.carry), State::Waiting);
    let soon = w.look(&d.carry, 2_000 + CADENCE_MS - 1);
    assert!(names(&soon).is_empty(), "{:?}", soon.effects);
    let due = w.look(&d.carry, 2_000 + CADENCE_MS);
    assert_eq!(
        only(&due, RECONCILE).key,
        format!("b1/flip/{}", 2_000 + CADENCE_MS)
    );
}

#[test_id(tbijq4t)]
#[test]
fn a_judged_batch_is_not_acted_on_again_while_its_judgement_is_live() {
    assert_eq!(names(&red().look(&Carry::default(), NOW)), [JUDGEMENT]);
    let d = red()
        .round(&[("mender", "red")])
        .look(&Carry::default(), NOW);
    assert!(names(&d).is_empty(), "{:?}", d.effects);
    assert_eq!(state_of(&d.carry), State::Idle);
}

/// A red forge batch whose record names judgement `j1`, with `ended` read terminal on its row.
fn judged(ended: &str) -> World {
    let mut w = World::new("queue")
        .round(&[("mender", "j1")])
        .said("OPEN", Some("red"));
    w.repo_mut().mender_ended = ended.into();
    w
}

#[test_id(t48k43r)]
#[test]
fn a_red_batch_whose_judgement_row_is_terminal_is_driven_through_the_judgement_leg() {
    let d = judged("j1").look(&Carry::default(), NOW);
    assert_eq!(names(&d), [JUDGEMENT]);
    assert_eq!(state_of(&d.carry), State::Judging);
    for (what, w) in [
        ("a live row", judged("")),
        ("another judgement's row", judged("j0")),
    ] {
        let d = w.look(&Carry::default(), NOW);
        assert!(names(&d).is_empty(), "{what}: {:?}", d.effects);
        assert_eq!(state_of(&d.carry), State::Idle, "{what}");
    }
}

#[test_id(t9hm32s)]
#[test]
fn the_wake_that_ends_a_judgement_asks_for_its_row_and_drives_the_leg_within_a_cadence_of_the_last() {
    let w = judged("j1");
    let carried = Carry {
        repos: [(
            "r".to_string(),
            RepoCarry {
                leg_batch: Some("b1:3".into()),
                leg_at_ms: NOW - 1_000,
                ..RepoCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    };
    let woke = w.turn(Event::Woke, &carried, NOW);
    let ask: ObserveIn = serde_json::from_str(&only(&woke, OBSERVE).input).unwrap();
    assert_eq!(ask.judgements.get("r").map(String::as_str), Some("j1"));
    let d = w.look(&carried, NOW);
    assert_eq!(names(&d), [JUDGEMENT]);
}

#[test_id(tj8m7qo)]
#[test]
fn a_failed_ended_judgement_leg_is_reported_once_and_not_run_again_until_an_input_changes() {
    let w = judged("j1");
    let first = w.look(&Carry::default(), NOW);
    let leg = only(&first, JUDGEMENT).key.clone();
    let failed = w.ran(NAME, &leg, Exit::Code(1), &first.carry, NOW + 1_000);
    assert_eq!(names(&failed), [NOTIFY]);
    let said = step_in(only(&failed, NOTIFY));
    assert!(said.subject.contains("b1"), "{}", said.subject);
    for word in ["b1", "j1", "queue verdict r"] {
        assert!(said.body.contains(word), "{word}: {}", said.body);
    }
    let later = NOW + 2 * CADENCE_MS;
    let again = w.look(&failed.carry, later);
    assert!(again.effects.is_empty(), "{:?}", again.effects);
    let next = judged("j2").round(&[("mender", "j2")]);
    let mut next = next;
    next.repo_mut().mender_ended = "j2".into();
    assert_eq!(names(&next.look(&failed.carry, later)), [JUDGEMENT]);
    let versioned = w.clone().round(&[("mender", "j1"), ("version", "4")]);
    assert_eq!(names(&versioned.look(&failed.carry, later)), [JUDGEMENT]);
}

#[test_id(tigeqpk)]
#[test]
fn a_failed_ended_judgement_leg_is_driven_again_under_a_new_unit_once_what_it_reads_moves() {
    let mut w = judged("j1");
    w.repo_mut().mended_inputs = "r1;sp-a=t1@IN_DELIVERY:4".into();
    let first = w.look(&Carry::default(), NOW);
    let leg = only(&first, JUDGEMENT).key.clone();
    let failed = w.ran(NAME, &leg, Exit::Code(1), &first.carry, NOW + 1_000);
    let later = NOW + 2 * CADENCE_MS;
    assert!(w.look(&failed.carry, later).effects.is_empty());
    for moved in ["r1;sp-a=t2@IN_DELIVERY:4", "r2;sp-a=t1@IN_DELIVERY:4"] {
        w.repo_mut().mended_inputs = moved.into();
        let again = w.look(&failed.carry, later);
        assert_ne!(only(&again, JUDGEMENT).key, leg, "{moved}");
    }
}

#[test_id(tw76ds3)]
#[test]
fn a_batch_already_settled_is_neither_waited_on_nor_acted_on() {
    let w = green().round(&[("owner", "concierge")]);
    let open = w.look(&Carry::default(), NOW);
    assert_eq!(
        waiting(&open.carry).on,
        "batch",
        "an unsettled one waits on its owner"
    );
    let settled = Carry {
        repos: [(
            "r".to_string(),
            RepoCarry {
                settled: Some("b1:3".into()),
                ..RepoCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    };
    let d = w.look(&settled, NOW);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(rc(&d.carry).waiting, None);
}

#[test_id(td5ksgq)]
#[test]
fn a_green_publish_pr_hands_a_publish_to_the_publisher_for_a_local_repo_and_none_for_a_forge_repo()
{
    let local = World::new("queue.local").no_round().publishing("green");
    let d = local.look(&Carry::default(), 40);
    assert_eq!(emitted(&d), [(PUBLISH_STREAM, PUBLISH_WANTED)]);
    let forge = World::new("queue").no_round().publishing("green");
    let d = forge.look(&Carry::default(), 40);
    assert!(emitted(&d).is_empty(), "{:?}", d.effects);
}

#[test_id(twl0dqj)]
#[test]
fn a_red_publish_pr_hands_a_publish_over_once_and_a_pending_one_waits_on_its_pr() {
    let w = World::new("queue.local").no_round().publishing("red");
    let d = w.look(&Carry::default(), 40);
    assert_eq!(emitted(&d), [(PUBLISH_STREAM, PUBLISH_WANTED)]);
    let again = w.look(&d.carry, 50);
    assert!(emitted(&again).is_empty(), "{:?}", again.effects);
    let pending = World::new("queue.local")
        .no_round()
        .publishing("pending")
        .look(&Carry::default(), 60);
    let w = waiting(&pending.carry);
    assert_eq!((w.on.as_str(), w.id.as_str(), w.pr), ("pr", "#8", Some(8)));
}

#[test_id(tvsh9nb)]
#[test]
fn a_batch_held_for_a_hand_with_a_concluded_check_stands_on_the_held_row() {
    let d = red()
        .round(&[("owner", "concierge")])
        .look(&Carry::default(), NOW);
    let Some(Effect::Publish(change)) = d.effects.iter().find(|e| matches!(e, Effect::Publish(_)))
    else {
        panic!("the held row is published: {:?}", d.effects);
    };
    assert_eq!(change.prefix, "watch/queue-held");
    let said = serde_json::to_string(change).unwrap();
    assert!(said.contains("held for concierge"), "{said}");
    assert_eq!(
        rc(&d.carry).held_check,
        Some(("b1:3".to_string(), Check::Red))
    );
}

#[test_id(t1jb4sv)]
#[test]
fn a_push_that_succeeded_asks_to_land_and_one_that_failed_tells_a_hand_and_lets_go() {
    let (_, landing) = pushed(&green(), ok());
    assert_eq!(names(&landing), [LAND]);
    assert_eq!(only(&landing, LAND).key, "b1/3");
    assert_eq!(state_of(&landing.carry), State::Landing);
    let (_, refused) = pushed(&green(), Answer::Failed("refused".into()));
    assert_eq!(names(&refused), [NOTIFY]);
    assert!(step_in(only(&refused, NOTIFY))
        .subject
        .contains("fast-forward was refused"));
    assert_eq!(state_of(&refused.carry), State::Idle);
    assert_eq!(rc(&refused.carry).batch, None);
}

#[test_id(tzjo8ng)]
#[test]
fn a_push_or_land_lost_at_restart_is_asked_again_unchanged() {
    let (pushed, again) = pushed(&green(), lost());
    assert_eq!(only(&again, PUSH), only(&pushed, PUSH));
    assert_eq!(state_of(&again.carry), State::Pushing);
    let (landing, again) = landed(&green(), lost());
    assert_eq!(only(&again, LAND), only(&landing, LAND));
    assert_eq!(state_of(&again.carry), State::Landing);
}

#[test_id(tvpxgwu)]
#[test]
fn a_landed_batch_closes_each_member_tells_its_pr_merged_hands_off_its_cut_and_is_settled() {
    let (_, d) = landed(&green(), ok());
    let closes: Vec<&Request> = requests(&d)
        .into_iter()
        .filter(|r| r.name == decider::STORE_CALL)
        .collect();
    assert_eq!(
        closes.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        ["sp-a/head1", "sp-b/head1"]
    );
    let argv = decider::store_argv(&closes[1].input).unwrap();
    assert!(argv.join(" ").starts_with("close sp-b "), "{argv:?}");
    assert_eq!(
        emitted(&d),
        [
            (BATCHER_LOCAL_STREAM, CUT_WANTED),
            (BATCHER_FORGE_STREAM, CUT_WANTED),
            (PUBLISH_STREAM, PUBLISH_WANTED),
        ]
    );
    assert!(only(&d, PR_TOPIC).input.contains(told::MERGED));
    assert_eq!(rc(&d.carry).settled.as_deref(), Some("b1:3"));
}

#[test_id(tll91wa)]
#[test]
fn a_land_the_store_refused_is_told_only_if_the_batch_is_still_open_at_the_deadline() {
    let w = green();
    let (_, d) = landed(&w, Answer::Failed("the store holds it as OPEN".into()));
    assert_eq!(rc(&d.carry).batch, None);
    assert!(!names(&d).contains(&NOTIFY), "no note at the refusal");
    assert_eq!(
        next_due(&d.carry, NOW),
        Some(NOW + LAND_DEADLINE_MS),
        "the deadline wakes it"
    );

    let early = w.look(&d.carry, NOW + LAND_DEADLINE_MS - 1);
    assert!(!names(&early).contains(&NOTIFY));

    let late = w.look(&d.carry, NOW + LAND_DEADLINE_MS);
    let note = step_in(only(&late, NOTIFY));
    assert!(note.subject.contains("pushed but not landed"));
    assert!(note.body.contains("OPEN"), "{}", note.body);
    assert_eq!(rc(&late.carry).unlanded, None);
}

#[test_id(tll92wb)]
#[test]
fn a_land_the_store_refused_is_not_told_once_the_reconciler_has_landed_the_batch() {
    let w = green();
    let (_, d) = landed(&w, Answer::Failed("the store holds it as OPEN".into()));
    let gone = w.clone().no_round();
    let later = gone.look(&d.carry, NOW + 30_000);
    assert!(later
        .carry
        .repos
        .get("r")
        .is_none_or(|r| r.unlanded.is_none()));
    let after_deadline = gone.look(&later.carry, NOW + LAND_DEADLINE_MS + 1);
    assert!(!names(&after_deadline).contains(&NOTIFY));
}

#[test_id(tpgh9pe)]
#[test]
fn a_forge_repo_hands_off_its_cut_without_a_publish() {
    let forge = World::new("queue").said("OPEN", Some("green"));
    let (_, d) = landed(&forge, ok());
    let tags: Vec<&str> = emitted(&d).into_iter().map(|(_, tag)| tag).collect();
    assert_eq!(tags, [CUT_WANTED, CUT_WANTED]);
}

fn settling_worlds() -> [(World, &'static str); 2] {
    [
        (World::new("queue.local").said("MERGED", None), RECONCILE),
        (green().base_moved(), SWEEP),
    ]
}

#[test_id(tg7w2hq)]
#[test]
fn a_settling_leg_whose_end_is_never_heard_is_found_over_at_its_cap() {
    for (w, effect) in settling_worlds() {
        let d = w.look(&Carry::default(), NOW);
        let cap = NOW + JUDGEMENT_CAP_MS;
        assert_eq!(d.next_wake_ms, Some(cap + 1), "{effect}");
        let woke = w.turn(Event::Woke, &d.carry, NOW);
        assert_eq!(names(&woke), [OBSERVE, UNIT_FACTS], "{effect}");
        let lost = w.answer(only(&d, effect), lost(), &d.carry, NOW);
        assert_eq!(state_of(&lost.carry), State::Settling, "{effect}");
        assert_eq!(state_of(&w.look(&lost.carry, cap).carry), State::Settling);

        let open = w.look(&lost.carry, cap + 1);
        assert_eq!(rc(&open.carry).leg, None, "{effect}");
        assert_eq!(
            open.next_wake_ms,
            decider::retry_at_ms(1, cap + 1),
            "{effect}"
        );
        let closed = w.clone().no_round().look(&lost.carry, cap + 1);
        assert!(
            emitted(&closed).contains(&(BATCHER_LOCAL_STREAM, CUT_WANTED)),
            "{effect}: {:?}",
            closed.effects
        );
    }
}

#[test_id(tk3v9ne)]
#[test]
fn a_settling_leg_that_will_not_start_or_keeps_failing_backs_off_and_then_arms_no_wake() {
    for (w, effect) in settling_worlds() {
        let d = w.look(&Carry::default(), NOW);
        let refused = w.answer(
            only(&d, effect),
            Answer::Failed("no unit".into()),
            &d.carry,
            NOW,
        );
        assert_eq!(rc(&refused.carry).leg, None, "{effect}");
        assert_eq!(
            rc(&refused.carry).leg_retry.as_ref().map(|r| r.failures),
            Some(1),
            "{effect}"
        );

        let (mut carry, mut at) = (Carry::default(), NOW);
        for failures in 1..=decider::RETRIES + 1 {
            let d = w.look(&carry, at);
            let unit = step_in(only(&d, effect)).unit;
            let failed = w.ran(NAME, &unit, Exit::Code(1), &d.carry, at);
            let due = decider::retry_at_ms(failures, at);
            assert_eq!(failed.next_wake_ms, due, "{effect} failure {failures}");
            carry = failed.carry;
            at = due.unwrap_or(at + CADENCE_MS);
        }
    }
}

#[test_id(tofwfpd)]
#[test]
fn a_settling_batch_cuts_once_its_reconcile_sweep_or_notify_answers_and_a_rerun_just_releases() {
    let told = fault().retries("0");
    let d = told.look(&Carry::default(), NOW);
    assert_eq!(state_of(&d.carry), State::Settling);
    let answered = told.answer(only(&d, NOTIFY), ok(), &d.carry, NOW);
    assert!(emitted(&answered).contains(&(BATCHER_LOCAL_STREAM, CUT_WANTED)));
    assert_eq!(rc(&answered.carry).settled.as_deref(), Some("b1:3"));
    for (w, effect) in settling_worlds() {
        let d = w.look(&Carry::default(), NOW);
        assert_eq!(state_of(&d.carry), State::Settling, "{effect}");
        let started = w.answer(only(&d, effect), ok(), &d.carry, NOW);
        assert!(started.effects.is_empty(), "{effect}: {:?}", started.effects);
        assert_eq!(rc(&started.carry).settled, None, "{effect}");

        let unit = step_in(only(&d, effect)).unit;
        let failed = w.ran(NAME, &unit, Exit::Code(1), &started.carry, NOW + 1);
        assert!(emitted(&failed).is_empty(), "{effect}: {:?}", failed.effects);
        assert_eq!(rc(&failed.carry).settled, None, "{effect}");
        let due = decider::retry_at_ms(1, NOW + 1).unwrap();
        let early = w.look(&failed.carry, due - 1);
        assert!(names(&early).is_empty(), "{effect}: {:?}", early.effects);
        assert_eq!(early.next_wake_ms, Some(due), "{effect}");
        let again = w.look(&early.carry, due);
        let unit = step_in(only(&again, effect)).unit;

        let second = w.ran(NAME, &unit, Exit::Code(1), &again.carry, due);
        assert_eq!(
            rc(&second.carry).leg_retry.as_ref().and_then(|r| r.at_ms),
            decider::retry_at_ms(2, due),
            "{effect}"
        );
        let gone = w.clone().no_round().look(&second.carry, due + 1);
        assert_eq!(gone.next_wake_ms, None, "{effect}");
        assert!(names(&gone).is_empty(), "{effect}: {:?}", gone.effects);

        let well = w.ran(NAME, &unit, Exit::Code(0), &again.carry, due);
        assert!(
            emitted(&well).contains(&(BATCHER_LOCAL_STREAM, CUT_WANTED)),
            "{effect}: {:?}",
            well.effects
        );
        assert_eq!(rc(&well.carry).settled.as_deref(), Some("b1:3"), "{effect}");
        assert_eq!(rc(&well.carry).leg_retry, None, "{effect}");
    }
    let d = fault().look(&Carry::default(), NOW);
    let answered = fault().answer(only(&d, RERUN), ok(), &d.carry, NOW);
    assert!(answered.effects.is_empty(), "{:?}", answered.effects);
    assert_eq!(state_of(&answered.carry), State::Idle);
    assert_eq!(rc(&answered.carry).batch, None);
}

#[test_id(t3eslga)]
#[test]
fn an_outcome_for_an_effect_the_state_did_not_ask_for_changes_nothing() {
    let (pushed, landing) = pushed(&green(), ok());
    let push = only(&pushed, PUSH);
    let land = only(&landing, LAND);
    assert!(!green()
        .answer(land, ok(), &landing.carry, NOW)
        .effects
        .is_empty());
    let d = green().answer(push, ok(), &landing.carry, NOW);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, landing.carry);
}

#[test_id(tgkddjr)]
#[test]
fn a_green_judgement_records_hands_off_its_cut_and_releases_the_repo() {
    let (d, leg) = judging(1_000);
    let ended = red().ran(NAME, &leg, Exit::Code(0), &d.carry, 2_000);
    assert_eq!(names(&ended).first(), Some(&RECORD));
    let tags: Vec<&str> = emitted(&ended).into_iter().map(|(_, tag)| tag).collect();
    assert!(
        tags.contains(&CUT_WANTED) && tags.contains(&PUBLISH_WANTED),
        "{tags:?}"
    );
    assert_eq!(state_of(&ended.carry), State::Idle);
    assert!(ended.carry.repos.get("r").is_none_or(|r| r.leg.is_none()));
}

#[test_id(tpxji47)]
#[test]
fn a_failed_judgement_tells_a_hand_once_and_the_next_failure_of_the_same_batch_stays_quiet() {
    let (d, leg) = judging(1_000);
    let failed = red().ran(NAME, &leg, Exit::Code(1), &d.carry, 2_000);
    assert_eq!(names(&failed), [NOTIFY]);
    assert_eq!(rc(&failed.carry).failed_said.as_deref(), Some("b1:3"));
    let again = red().look(&failed.carry, 1_000 + CADENCE_MS);
    assert_eq!(names(&again), [JUDGEMENT]);
    let quiet = red().ran(
        NAME,
        &leg,
        Exit::Code(1),
        &again.carry,
        1_000 + CADENCE_MS + 1,
    );
    assert!(names(&quiet).is_empty(), "{:?}", quiet.effects);
    assert_eq!(state_of(&quiet.carry), State::Idle);
}

#[test_id(tdqsi6t)]
#[test]
fn a_unit_ran_for_another_task_or_no_judging_leg_is_not_ours() {
    let (d, leg) = judging(1_000);
    assert!(!red()
        .ran(NAME, &leg, Exit::Code(0), &d.carry, 2_000)
        .effects
        .is_empty());
    let foreign = red().ran("sentinel", &leg, Exit::Code(0), &d.carry, 2_000);
    let stray = red().ran(NAME, "not-a-leg", Exit::Code(0), &d.carry, 2_000);
    let unjudged = red().ran(NAME, &leg, Exit::Code(0), &Carry::default(), 2_000);
    for (what, got, carried) in [
        ("another task", foreign, &d.carry),
        ("another key", stray, &d.carry),
        ("no leg", unjudged, &Carry::default()),
    ] {
        assert!(got.effects.is_empty(), "{what}: {:?}", got.effects);
        assert_eq!(&got.carry, carried, "{what}");
    }
}

#[test_id(t9k9fwq)]
#[test]
fn a_judgement_that_outlives_its_cap_is_given_up_and_the_repo_released() {
    let (d, _) = judging(1_000);
    let live = red().look(&d.carry, 1_000 + JUDGEMENT_CAP_MS);
    assert!(names(&live).is_empty(), "{:?}", live.effects);
    assert_eq!(state_of(&live.carry), State::Judging);
    let over = red().look(&d.carry, 1_000 + JUDGEMENT_CAP_MS + 1);
    assert_eq!(names(&over), [NOTIFY]);
    assert!(step_in(only(&over, NOTIFY))
        .body
        .contains("did not finish in time"));
    assert_eq!(rc(&over.carry).leg, None);
    assert_ne!(state_of(&over.carry), State::Judging);
}

#[test_id(twdr77g)]
#[test]
fn a_judgement_that_never_started_is_given_up_but_one_lost_at_restart_waits_for_its_unit_ran() {
    let (d, _) = judging(1_000);
    let leg = only(&d, JUDGEMENT);
    let waits = red().answer(leg, lost(), &d.carry, 2_000);
    assert!(waits.effects.is_empty(), "{:?}", waits.effects);
    assert_eq!(state_of(&waits.carry), State::Judging);
    let refused = red().answer(leg, Answer::Failed("no unit".into()), &d.carry, 2_000);
    assert_eq!(names(&refused), [NOTIFY]);
    assert!(step_in(only(&refused, NOTIFY))
        .body
        .contains("did not start: no unit"));
    assert_ne!(state_of(&refused.carry), State::Judging);
}

#[test_id(tgz8osk)]
#[test]
fn the_next_wake_is_the_judgement_cap_or_the_end_of_a_fault_spacing_and_never_a_time_already_past()
{
    let (d, _) = judging(1_000);
    let cap = 1_000 + JUDGEMENT_CAP_MS + 1;
    assert_eq!(d.next_wake_ms, Some(cap));
    let stray = Request {
        name: PUSH.into(),
        key: String::new(),
        input: serde_json::to_string(&Step {
            repo: "r".into(),
            ..Step::default()
        })
        .unwrap(),
        deadline_ms: 0,
    };
    assert_eq!(
        red().answer(&stray, ok(), &d.carry, cap - 1).next_wake_ms,
        Some(cap)
    );
    assert_eq!(red().answer(&stray, ok(), &d.carry, cap).next_wake_ms, None);
    let spaced = fault().look(&Carry::default(), 500);
    assert_eq!(names(&spaced), [RERUN]);
    assert_eq!(spaced.next_wake_ms, Some(500 + CADENCE_MS));
    assert_eq!(green().look(&Carry::default(), 500).next_wake_ms, None);
}

#[test_id(tlcjdn2)]
#[test]
fn every_row_of_the_state_table_is_reached_by_a_decision_and_a_move_off_the_table_changes_nothing()
{
    use Trigger::*;
    let forge_green = World::new("queue").said("OPEN", Some("green"));
    let pending = World::new("queue").said("OPEN", Some("pending"));
    let waiting = pending.look(&Carry::default(), NOW).carry;
    let (judged, leg) = judging(1_000);
    let merged = World::new("queue.local").said("MERGED", None);
    let reconciling = merged.look(&Carry::default(), NOW);
    let rerunning = fault().look(&Carry::default(), NOW);
    let fresh = Carry::default();
    let walks: Vec<(&str, Carry, Decision<Carry>, &[Trigger])> = vec![
        (
            "no batch, local",
            fresh.clone(),
            green().no_round().look(&fresh, NOW),
            &[Tick, NoBatchNoPublish, EmittedLocal, Emitted],
        ),
        (
            "no batch, forge, from waiting",
            waiting.clone(),
            pending.clone().no_round().look(&waiting, NOW),
            &[Tick, NoBatchNoPublish, EmittedForge],
        ),
        (
            "pending",
            fresh.clone(),
            pending.look(&fresh, NOW),
            &[Tick, CheckPending],
        ),
        (
            "green",
            fresh.clone(),
            green().look(&fresh, NOW),
            &[Tick, CheckGreenSealedBaseUnmoved],
        ),
        (
            "green on a moved base",
            fresh.clone(),
            green().base_moved().look(&fresh, NOW),
            &[Tick, CheckGreenBaseMoved],
        ),
        (
            "red",
            fresh.clone(),
            judged.clone(),
            &[Tick, CheckRedBatcherOwned],
        ),
        (
            "harness fault",
            fresh.clone(),
            rerunning.clone(),
            &[Tick, CheckHarnessFault],
        ),
        (
            "merged",
            fresh.clone(),
            reconciling.clone(),
            &[Tick, PrClosedOrMerged],
        ),
        (
            "flip",
            fresh.clone(),
            World::new("queue")
                .round(&[("flip_rerun", "1")])
                .said("OPEN", Some("red"))
                .look(&fresh, NOW),
            &[Tick, FlipDue],
        ),
        (
            "no pull request",
            fresh.clone(),
            World::new("queue.local")
                .round(&[("pr", "")])
                .look(&fresh, NOW),
            &[Tick, OpeningNoPr],
        ),
        (
            "a hand's batch",
            fresh.clone(),
            green().round(&[("owner", "concierge")]).look(&fresh, NOW),
            &[Tick, Nothing],
        ),
        {
            let (p, d) = pushed(&green(), ok());
            ("push", p.carry, d, &[EffectSucceeded])
        },
        {
            let (p, d) = pushed(&green(), Answer::Failed("refused".into()));
            ("push refused", p.carry, d, &[EffectFailed])
        },
        {
            let (l, d) = landed(&green(), ok());
            (
                "land, local",
                l.carry,
                d,
                &[EffectSucceeded, EmittedLocal, Emitted],
            )
        },
        {
            let (l, d) = landed(&forge_green, ok());
            ("land, forge", l.carry, d, &[EffectSucceeded, EmittedForge])
        },
        {
            let (l, d) = landed(&green(), Answer::Failed("store down".into()));
            ("land refused", l.carry, d, &[EffectFailed])
        },
        (
            "judged green",
            judged.carry.clone(),
            red().ran(NAME, &leg, Exit::Code(0), &judged.carry, 2_000),
            &[JudgementRanOk, EmittedLocal, Emitted],
        ),
        (
            "judged red",
            judged.carry.clone(),
            red().ran(NAME, &leg, Exit::Code(1), &judged.carry, 2_000),
            &[JudgementRanFailed],
        ),
        (
            "reconciled",
            reconciling.carry.clone(),
            merged.ran(NAME, "reconcile.b1", Exit::Code(0), &reconciling.carry, NOW),
            &[Outcome, EmittedLocal, Emitted],
        ),
        (
            "reconcile failed",
            reconciling.carry.clone(),
            merged.ran(NAME, "reconcile.b1", Exit::Code(1), &reconciling.carry, NOW),
            &[EffectFailed],
        ),
        (
            "rerun answered",
            rerunning.carry.clone(),
            fault().answer(only(&rerunning, RERUN), ok(), &rerunning.carry, NOW),
            &[RerunAnswered],
        ),
    ];
    let mut walked: Vec<(State, Trigger)> = vec![];
    for (what, before, after, path) in &walks {
        let mut at = state_of(before);
        for on in *path {
            walked.push((at, *on));
            at = step(at, *on).unwrap_or_else(|refused| panic!("{what}: {refused}"));
        }
        assert_eq!(state_of(&after.carry), at, "{what}: {path:?}");
    }
    for (from, on, _) in TABLE {
        assert!(
            walked.contains(&(*from, *on)),
            "no decision moves {from:?} on {on:?}"
        );
    }
    let refused = step(State::Idle, EffectSucceeded).unwrap_err();
    assert!(refused.contains("Idle"), "{refused}");
    let (landing, _) = landed(&green(), ok());
    let idle = green().answer(only(&landing, LAND), ok(), &fresh, NOW);
    assert!(idle.effects.is_empty(), "{:?}", idle.effects);
    assert_eq!(idle.carry, fresh);
}

#[test_id(t4fvkct)]
#[test]
fn a_verdict_flip_is_owed_when_a_merged_batch_is_owed_or_a_green_one_is_owed_or_a_red_one_is_rerun()
{
    let queue = |extra: &[(&str, &str)], pr_state: &str, status: &str| {
        World::new("queue")
            .round(extra)
            .said(pr_state, Some(status))
            .look(&Carry::default(), NOW)
    };
    let flipped = |d: &Decision<Carry>| {
        requests(d)
            .iter()
            .any(|r| r.name == RECONCILE && r.key == format!("b1/flip/{NOW}"))
    };
    let owed: &[(&str, &str)] = &[("flip_tests", "a;b")];
    assert!(flipped(&queue(owed, "MERGED", "red")));
    assert!(flipped(&queue(owed, "OPEN", "green")));
    assert!(flipped(&queue(&[("flip_rerun", "1")], "OPEN", "red")));
    let pending = queue(owed, "OPEN", "pending");
    assert!(names(&pending).is_empty(), "{:?}", pending.effects);
    let judged = queue(&[("mender", "red")], "OPEN", "red");
    assert!(names(&judged).is_empty(), "{:?}", judged.effects);
    assert_eq!(names(&queue(&[], "OPEN", "green")), [PUSH]);
    let local = World::new("queue.local")
        .round(owed)
        .said("OPEN", Some("green"))
        .look(&Carry::default(), NOW);
    assert_eq!(names(&local), [PUSH], "a local repository owes no flip");
}

#[test_id(troceof)]
#[test]
fn a_check_is_read_from_its_first_line_and_a_provision_fault_is_a_harness_fault() {
    let look = |status: &str| {
        World::new("queue.local")
            .said("OPEN", Some(status))
            .look(&Carry::default(), NOW)
    };
    assert_eq!(names(&look("green\nred-suite: x")), [PUSH]);
    assert_eq!(names(&look("red")), [JUDGEMENT]);
    assert_eq!(names(&look("provision_fault")), [RERUN]);
    assert_eq!(waiting(&look("pending").carry).on, "check");
    for unknown in ["", "gibberish"] {
        let d = look(unknown);
        assert!(names(&d).is_empty(), "{unknown:?}: {:?}", d.effects);
        assert_eq!(rc(&d.carry).waiting, None, "{unknown:?}");
    }
}

#[test_id(tcz1dh0)]
#[test]
fn a_batch_without_a_pull_request_is_decided_without_asking_the_forge() {
    let w = World::new("queue.local");
    let with_pr = w.turn(observed(&w.snap), &Carry::default(), NOW);
    assert_eq!(names(&with_pr), [FORGE_READ]);
    let w = w.round(&[("pr", "")]);
    let d = w.turn(observed(&w.snap), &Carry::default(), NOW);
    assert_eq!(names(&d), [SWEEP]);
}

#[test_id(tv43srr)]
#[test]
fn the_red_suites_of_a_check_are_told_on_the_pull_request_topic_and_a_queue_repo_holds_a_flip() {
    let d = World::new("queue")
        .round(&[("mender", "red")])
        .said("OPEN", Some("red\nred-suite: unit lint\nred-suite: unit"))
        .look(&Carry::default(), NOW);
    assert!(
        names(&d).is_empty(),
        "a judged red is held: {:?}",
        d.effects
    );
    let told: serde_json::Value = serde_json::from_str(&only(&d, PR_TOPIC).input).unwrap();
    assert_eq!(told["pr/r/41"]["state"], told::FAIL_RED);
    assert_eq!(told["pr/r/41"]["fail"], "unit,lint");
    let rerun = |mode: &str| {
        let d = World::new(mode)
            .round(&[("flip_rerun", "1")])
            .said("OPEN", Some("red"))
            .look(&Carry::default(), NOW);
        names(&d)
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(rerun("queue"), [RECONCILE]);
    assert_eq!(rerun("queue.local"), [JUDGEMENT]);
}

#[test_id(tzlvn29)]
#[test]
fn each_repo_waits_on_its_own_thing_and_a_wait_that_still_holds_keeps_its_start() {
    let mut w = red();
    w.snap.repos.insert("q".into(), repo("queue.local"));
    let d = w.look(&Carry::default(), 1_000);
    assert_eq!(waiting(&d.carry).on, "unit");
    assert!(d.carry.repos.get("q").is_none_or(|q| q.waiting.is_none()));
    let pending = World::new("queue.local").said("OPEN", Some("pending"));
    let first = pending.look(&Carry::default(), 9);
    let later = pending.look(&first.carry, 20);
    assert_eq!(waiting(&later.carry).since_ms, 9);
}

#[test_id(t9yuxyx)]
#[test]
fn the_pinned_retry_count_is_read_trimmed_and_a_missing_or_unreadable_one_is_the_default() {
    let carried = rerun_answered(&fault());
    let pinned = |retries: &str| {
        Decide::configure(&Values::of(KEYS.iter().map(|k| {
            let v = if *k == "SPIRA_QUEUE_INFRA_RETRIES" {
                retries
            } else {
                "x"
            };
            (*k, v)
        })))
        .unwrap()
    };
    let after = |config: Config| {
        let mut w = fault();
        w.config = config;
        let d = w.look(&carried, 1_000 + CADENCE_MS);
        names(&d)
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(after(pinned(" 1 ")), [NOTIFY]);
    assert_eq!(after(pinned("many")), [RERUN]);
    assert_eq!(after(Config::new(BTreeMap::new())), [RERUN]);
}

#[test_id(tzosbzo)]
#[test]
fn a_new_repo_that_would_overflow_the_carried_row_is_skipped_for_the_pass() {
    let filler = |len: usize| Carry {
        repos: [(
            "a".to_string(),
            RepoCarry {
                batch: Some("x".repeat(len)),
                ..RepoCarry::default()
            },
        )]
        .into(),
        ..Carry::default()
    };
    let base = serde_json::to_string(&filler(0)).unwrap().len();
    let full = filler(CARRY_BYTES - base - 50);
    assert_eq!(names(&green().look(&filler(0), NOW)), [PUSH]);
    let d = green().look(&full, NOW);
    assert!(names(&d).is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, full);
}

#[test_id(txamlb0)]
#[test]
fn a_settle_hand_off_wakes_it_to_look_and_another_hand_off_does_not() {
    let w = World::new("queue.local");
    let heard = |tag: &str| {
        let event = Event::Heard {
            tag: tag.into(),
            body: String::new(),
        };
        w.turn(event, &Carry::default(), NOW)
    };
    assert_eq!(names(&heard(SETTLE_WANTED)), [OBSERVE]);
    assert!(heard("batch.other").effects.is_empty());
}

#[test_id(tfhm0nh)]
#[test]
fn an_observe_that_saw_no_repository_asks_for_nothing() {
    let w = World::new("queue.local");
    assert_eq!(
        names(&w.turn(observed(&w.snap), &Carry::default(), NOW)),
        [FORGE_READ]
    );
    let d = w.turn(observed(&Snapshot::default()), &Carry::default(), NOW);
    assert!(d.effects.is_empty(), "{:?}", d.effects);
    assert_eq!(d.carry, Carry::default());
}

const BOUND: u64 = 120_000;
const T0: u64 = 1_000_000;

/// A batcher-owned batch whose check is pending and the forge listed no run.
fn no_run() -> World {
    World::new("queue.local").said("OPEN", Some("pending\nno-run: Gate"))
}

/// A batcher-owned batch whose check is pending and whose run listing failed.
fn list_failed() -> World {
    World::new("queue.local").said("OPEN", Some("pending"))
}

fn kind(c: &Carry) -> Option<WaitKind> {
    waiting(c).kind
}

#[test_id(tjdh101)]
#[test]
fn a_batch_with_no_run_has_ci_started_once_when_its_wait_passes_the_bound_with_no_event_between() {
    let w = no_run();
    let first = w.look(&Carry::default(), T0);
    assert!(names(&first).is_empty(), "{:?}", first.effects);
    assert_eq!(kind(&first.carry), Some(WaitKind::CiNotStarted));
    assert_eq!(first.next_wake_ms, Some(T0 + BOUND), "the bound arms a look");
    let early = w.look(&first.carry, T0 + BOUND - 1);
    assert!(names(&early).is_empty(), "{:?}", early.effects);
    let due = w.look(&first.carry, T0 + BOUND);
    let dispatch = only(&due, DISPATCH);
    assert_eq!(step_in(dispatch).branch, "queue/b1");
    assert_eq!(waiting(&due.carry).since_ms, T0);
    assert_eq!(
        due.next_wake_ms,
        Some(T0 + 2 * BOUND),
        "the look after the dispatch is armed from it"
    );
}

#[test_id(tg1h2ge)]
#[test]
fn the_look_after_a_dispatch_that_lists_a_run_makes_a_new_ci_run_wait_bounded_from_the_runs_start()
{
    let due = no_run().look(&no_run().look(&Carry::default(), T0).carry, T0 + BOUND);
    let look_at = T0 + 2 * BOUND;
    let run_started = (look_at / 1000) - 5;
    let ran = World::new("queue.local")
        .said("OPEN", Some("pending"))
        .run(Some(run_started), None)
        .look(&due.carry, look_at);
    assert!(names(&ran).is_empty(), "{:?}", ran.effects);
    assert_eq!(kind(&ran.carry), Some(WaitKind::CiRun));
    assert!(waiting(&ran.carry).since_ms > T0);
    assert_eq!(
        ran.next_wake_ms,
        Some((run_started + 3600) * 1000),
        "a dispatched run that hangs is bounded from its start"
    );
}

#[test_id(t7varrl)]
#[test]
fn a_dispatched_run_that_never_concludes_is_cancelled_once_the_stuck_bound_passes_from_its_start()
{
    let (started, bound) = (1_000, 3_600);
    let w = World::new("queue.local")
        .said("OPEN", Some("pending"))
        .run(Some(started), None);
    let before = w.look(&Carry::default(), (started + bound - 1) * 1000);
    assert!(names(&before).is_empty(), "{:?}", before.effects);
    let due = w.look(&before.carry, (started + bound) * 1000);
    assert_eq!(step_in(only(&due, CANCEL_RUNS)).branch, "queue/b1");
    let again = w.look(&due.carry, (started + bound + 600) * 1000);
    assert!(
        names(&again).is_empty(),
        "one cancel for one run: {:?}",
        again.effects
    );
}

#[test_id(t4jo1e4)]
#[test]
fn a_dispatch_that_starts_no_run_is_not_repeated_and_the_wait_keeps_its_start() {
    let w = no_run();
    let first = w.look(&Carry::default(), T0);
    let due = w.look(&first.carry, T0 + BOUND);
    let look = w.look(&due.carry, T0 + 2 * BOUND);
    assert!(names(&look).is_empty(), "{:?}", look.effects);
    assert_eq!(kind(&look.carry), Some(WaitKind::CiNotStarted));
    assert_eq!(waiting(&look.carry).since_ms, T0);
    assert_eq!(look.next_wake_ms, None, "no look is armed with no new fact");
}

#[test_id(t4mi9xd)]
#[test]
fn a_failed_run_listing_never_has_ci_started_and_is_read_again_spaced_by_the_failed_read_backoff()
{
    let w = list_failed();
    let first = w.look(&Carry::default(), T0);
    assert_eq!(kind(&first.carry), Some(WaitKind::CiNotStarted));
    assert_eq!(first.next_wake_ms, Some(T0 + BOUND));
    let planned = w.turn(observed(&w.snap), &first.carry, T0 + BOUND);
    assert_eq!(names(&planned), [FORGE_READ], "the look reads the forge again");
    let due = w.look(&first.carry, T0 + BOUND);
    assert!(names(&due).is_empty(), "{:?}", due.effects);
    assert_eq!(
        due.next_wake_ms,
        Some(T0 + BOUND + decider::RETRY_BASE_MS),
        "the re-read is spaced by the backoff"
    );
    let again = w.look(&due.carry, T0 + BOUND + decider::RETRY_BASE_MS);
    assert!(names(&again).is_empty(), "{:?}", again.effects);
    assert_eq!(
        again.next_wake_ms,
        Some(T0 + BOUND + decider::RETRY_BASE_MS * 3),
        "and doubles"
    );
    let listed = no_run().look(&again.carry, T0 + 400_000);
    assert_eq!(names(&listed), [DISPATCH], "a re-read that lists no run starts CI");
    assert_eq!(waiting(&listed.carry).since_ms, T0);
}

#[test_id(tci3ajz)]
#[test]
fn a_run_whose_age_cannot_be_read_is_cancelled_once_the_batch_has_been_open_the_stuck_bound() {
    let w = World::new("queue.local")
        .said("OPEN", Some("pending"))
        .run(None, None);
    let opened_s = 100;
    let first = w.look(&Carry::default(), 3_000_000);
    assert!(names(&first).is_empty(), "{:?}", first.effects);
    let due = w.look(&first.carry, (opened_s + 3_600) * 1000);
    assert_eq!(names(&due), [CANCEL_RUNS]);
}

#[test_id(tjjznx3)]
#[test]
fn a_run_past_the_stuck_bound_that_is_still_progressing_is_left_alone_until_its_idle_allowance_ends()
{
    let (started, last) = (1_000, 4_550);
    let now = 4_600 * 1000;
    let w = World::new("queue.local")
        .said("OPEN", Some("pending"))
        .run(Some(started), Some(last));
    let d = w.look(&Carry::default(), now);
    assert!(names(&d).is_empty(), "{:?}", d.effects);
    assert_eq!(d.next_wake_ms, Some((last + 600) * 1000));
    let idle = w.look(&d.carry, (last + 600) * 1000);
    assert_eq!(names(&idle), [CANCEL_RUNS]);
}

#[test_id(t161xsz)]
#[test]
fn a_green_batch_armed_for_auto_merge_is_settled_by_the_queue_when_its_wait_passes_the_bound() {
    let armed = green().round(&[("forge.phase", "armed")]);
    let first = armed.look(&Carry::default(), T0);
    assert!(names(&first).is_empty(), "{:?}", first.effects);
    assert_eq!(kind(&first.carry), Some(WaitKind::AutoMerge));
    assert_eq!(first.next_wake_ms, Some(T0 + BOUND));
    let early = armed.look(&first.carry, T0 + BOUND - 1);
    assert!(names(&early).is_empty(), "{:?}", early.effects);
    let due = armed.look(&first.carry, T0 + BOUND);
    assert_eq!(names(&due), [PUSH]);
    assert_eq!(waiting(&due.carry).since_ms, T0);
    let pushed = armed.answer(only(&due, PUSH), ok(), &due.carry, T0 + BOUND + 1);
    assert_eq!(names(&pushed), [LAND], "the push reaches the landing");
    let moved = armed.clone().base_moved();
    let first = moved.look(&Carry::default(), T0);
    assert!(names(&first).is_empty(), "a moved base waits the bound too");
    assert_eq!(names(&moved.look(&first.carry, T0 + BOUND)), [SWEEP]);
}

#[test_id(tysxeoy)]
#[test]
fn an_action_that_fails_leaves_the_wait_start_unchanged_is_not_repeated_and_sends_no_mail() {
    let armed = green().round(&[("forge.phase", "armed")]);
    let first = armed.look(&Carry::default(), T0);
    let due = armed.look(&first.carry, T0 + BOUND);
    let push = only(&due, PUSH).clone();
    let failed = armed.answer(&push, Answer::Failed("refused".into()), &due.carry, T0 + BOUND + 1);
    assert!(!names(&failed).contains(&NOTIFY), "{:?}", failed.effects);
    let later = armed.look(&failed.carry, T0 + 2 * BOUND);
    assert!(names(&later).is_empty(), "{:?}", later.effects);
    assert_eq!(waiting(&later.carry).since_ms, T0);

    let w = no_run();
    let first = w.look(&Carry::default(), T0);
    let due = w.look(&first.carry, T0 + BOUND);
    let dispatch = only(&due, DISPATCH).clone();
    let failed = w.answer(&dispatch, Answer::Failed("no".into()), &due.carry, T0 + BOUND + 1);
    assert!(!names(&failed).contains(&NOTIFY), "{:?}", failed.effects);
    let later = w.look(&failed.carry, T0 + 3 * BOUND);
    assert!(names(&later).is_empty(), "{:?}", later.effects);
    assert_eq!(waiting(&later.carry).since_ms, T0);

    let stuck = World::new("queue.local")
        .said("OPEN", Some("pending"))
        .run(Some(1_000), None);
    let due = stuck.look(&Carry::default(), 4_700_000);
    let cancel = only(&due, CANCEL_RUNS).clone();
    let failed = stuck.answer(&cancel, Answer::Failed("no".into()), &due.carry, 4_700_001);
    assert!(!names(&failed).contains(&NOTIFY), "{:?}", failed.effects);
    let later = stuck.look(&failed.carry, 5_700_000);
    assert!(names(&later).is_empty(), "{:?}", later.effects);
    assert_eq!(waiting(&later.carry).since_ms, 4_700_000);
}

#[test_id(tx7lvd4)]
#[test]
fn a_forge_batch_wait_ends_with_its_pull_request_and_a_hand_opened_batch_waits_only_on_its_run() {
    let w = no_run();
    let first = w.look(&Carry::default(), T0);
    assert_eq!(kind(&first.carry), Some(WaitKind::CiNotStarted));
    for ended in ["MERGED", "CLOSED"] {
        let d = no_run().said(ended, None).look(&first.carry, T0 + 1);
        assert_eq!(rc(&d.carry).waiting, None, "{ended}");
    }
    let hand = no_run().round(&[("owner", "concierge")]);
    let d = hand.look(&Carry::default(), T0);
    assert_eq!(waiting(&d.carry).kind, None);
    for owner in ["operator", "concierge"] {
        let running = World::new("queue")
            .said("OPEN", Some("pending"))
            .run(Some(1_000), None)
            .round(&[("owner", owner)]);
        let first = running.look(&Carry::default(), T0);
        let later = running.look(&first.carry, T0 + 60_000);
        assert_eq!(kind(&later.carry), Some(WaitKind::HandCiRun), "{owner}");
        assert_eq!(waiting(&later.carry).since_ms, T0, "{owner}");
        assert!(names(&later).is_empty(), "{:?}", later.effects);
        let done = running.said("OPEN", Some("green")).look(&later.carry, T0 + 120_000);
        assert_eq!(rc(&done.carry).last_check, Check::Green, "{owner}");
    }
}

#[test_id(toy96lv)]
#[test]
fn the_bounds_move_with_the_pinned_keys_and_not_with_the_defaults() {
    let pin = |pairs: &[(&str, &str)]| {
        Config::new(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    };
    let mut w = no_run();
    w.config = pin(&[("SPIRA_QUEUE_WAIT_ACT_SEC", "30")]);
    let first = w.look(&Carry::default(), T0);
    assert_eq!(first.next_wake_ms, Some(T0 + 30_000));
    assert_eq!(names(&w.look(&first.carry, T0 + 30_000)), [DISPATCH]);

    let mut w = World::new("queue.local")
        .said("OPEN", Some("pending"))
        .run(Some(1_000), None);
    w.config = pin(&[
        ("SPIRA_QUEUE_CI_MAXSEC", "100"),
        ("SPIRA_QUEUE_CI_IDLE_SEC", "10"),
    ]);
    assert_eq!(names(&w.look(&Carry::default(), 1_099_000)), Vec::<&str>::new());
    assert_eq!(names(&w.look(&Carry::default(), 1_100_000)), [CANCEL_RUNS]);
}
