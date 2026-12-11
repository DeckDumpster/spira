//! A decider's row is composed from its directory alone: the build reads the fixture directory
//! under `tests/.fixtures/deciders` as it reads `deciders/`, and the row it generates is the one
//! these tests build and run.

use std::marker::PhantomData;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Request, Values, Watch};

/// What a fixture decider declares in code; the rest of what it declares is in its directory.
/// Each turn it records the event and what was delivered with it, asks for each of `REQUESTS`
/// when it wakes and, if it `REARMS`, wakes again one period on.
pub trait Plan: Send + Sync + 'static {
    const WATCHES: &'static [Watch] = &[];
    const ARRIVALS: &'static [Watch] = &[];
    const UNIT_KEYS: &'static [&'static str] = &[];
    const UNITS: &'static [&'static str] = &[];
    const HEARS: &'static [&'static str] = &[];
    const DELIVERS_KEYS: bool = false;
    const UNITS_PAST_GAP: bool = false;
    const REARMS: bool = false;
    const REQUESTS: &'static [&'static str] = &[];

    fn gap_ms(_: &Values) -> u64 {
        0
    }

    fn period_ms(_: &Values) -> u64 {
        0
    }
}

#[derive(Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Log {
    pub turns: Vec<String>,
}

pub struct Recorded<P>(PhantomData<P>);

impl<P> Default for Recorded<P> {
    fn default() -> Self {
        Recorded(PhantomData)
    }
}

impl<P: Plan> Decider for Recorded<P> {
    type State = Log;
    type Config = Values;

    const WATCHES: &'static [Watch] = P::WATCHES;
    const ARRIVALS: &'static [Watch] = P::ARRIVALS;
    const UNIT_KEYS: &'static [&'static str] = P::UNIT_KEYS;
    const UNITS: &'static [&'static str] = P::UNITS;
    const HEARS: &'static [&'static str] = P::HEARS;
    const DELIVERS_KEYS: bool = P::DELIVERS_KEYS;
    const UNITS_PAST_GAP: bool = P::UNITS_PAST_GAP;

    fn min_gap_ms(config: &Values) -> u64 {
        P::gap_ms(config)
    }

    fn period_ms(config: &Values) -> u64 {
        P::period_ms(config)
    }

    fn configure(values: &Values) -> Result<Values, String> {
        Ok(values.clone())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Log, Values>) -> Decision<Log> {
        let event = match input.event {
            Event::Woke => "woke".to_string(),
            Event::Answered { asked, .. } => format!("answered {}", asked.name),
            Event::Heard { tag, body } => format!("heard {tag} {body}"),
        };
        let mut turns = input.carried.turns.clone();
        turns.push(format!("{event} delivered={:?}", input.delivered));
        let effects = match input.event {
            Event::Woke => P::REQUESTS
                .iter()
                .map(|name| {
                    Effect::Request(Request {
                        name: name.to_string(),
                        key: format!("{name}/{}", input.now_ms),
                        input: String::new(),
                        deadline_ms: 1_000,
                    })
                })
                .collect(),
            Event::Answered { .. } | Event::Heard { .. } => vec![],
        };
        Decision {
            effects,
            carry: Log { turns },
            next_wake_ms: P::REARMS.then(|| input.now_ms + P::period_ms(input.config)),
        }
    }
}

include!(concat!(env!("OUT_DIR"), "/fixture_deciders.rs"));

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use runtime::pools::EffectClass;
    use runtime::taskrig::TaskRig;
    use runtime::{EffectSpec, EventKind, FileChanged, Registration, StoreChanged};
    use task_kernel::Reads;

    use super::{DeciderRows, Log, DECIDER_CLASSES};

    struct Pins {
        config: BTreeMap<String, String>,
        run: PathBuf,
        queue: PathBuf,
    }

    impl task_kernel::Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.config
        }
        fn run_dir(&self) -> &Path {
            &self.run
        }
        fn queue_dir(&self) -> &Path {
            &self.queue
        }
        fn repo_map(&self) -> &Path {
            Path::new("")
        }
        fn wiki(&self) -> &Path {
            Path::new("")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    fn pinned(set: &[(&str, &str)]) -> Pins {
        Pins {
            config: set
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            run: "fixture/run".into(),
            queue: "fixture/queue".into(),
        }
    }

    fn pins(word: &str) -> Pins {
        pinned(&[("FIXTURE_ECHO_WORD", word)])
    }

    fn named(name: &str) -> &'static task_kernel::Task<Pins, ()> {
        DeciderRows::<Pins, ()>::TASKS
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("the fixture directory holds no decider {name}"))
    }

    fn row() -> &'static task_kernel::Task<Pins, ()> {
        named("fixture-echo")
    }

    /// The row's registration as the service makes it: what it builds, and the wake it declares.
    fn registration(row: &task_kernel::Task<Pins, ()>, s: &Pins) -> Registration {
        (row.build)(s)
            .with_effects(row.effects)
            .with_wake(task_kernel::wake::of(row, s, vec![], vec![]))
    }

    /// The row under a sweeping engine, declared as the service declares it, not yet woken.
    fn declared(name: &str, s: &Pins) -> TaskRig {
        let row = named(name);
        let (_, stream, tick) = (row.boot)();
        let mut rig = TaskRig::new(1, registration(row, s))
            .expect("the row boots")
            .with_sweep();
        rig.declare(name, stream, tick);
        rig
    }

    fn turns(rig: &TaskRig, name: &str) -> Vec<String> {
        let tag = format!("{name}.state");
        rig.journaled()
            .iter()
            .rev()
            .find(|e| e.kind.tag == tag)
            .map(|e| {
                serde_json::from_str::<Log>(&e.kind.body)
                    .expect("a log")
                    .turns
            })
            .unwrap_or_default()
    }

    fn files(paths: &[&str], gone: &[&str]) -> EventKind {
        FileChanged {
            seq: 1,
            paths: paths.iter().map(|p| p.to_string()).collect(),
            gone: gone.iter().map(|p| p.to_string()).collect(),
            ..Default::default()
        }
        .kind()
    }

    #[test_id(t7e65oe)]
    #[test]
    fn a_row_composed_from_a_directory_carries_exactly_what_its_declaration_names() {
        let row = row();
        assert_eq!(row.name, "fixture-echo");
        assert_eq!(
            row.reads,
            Reads::Looks {
                wakes: &["fixture/"],
                looks: &["fixture-look/"]
            }
        );
        assert_eq!(row.effects, ["fixture.say"]);
        assert_eq!(row.keys, [&["FIXTURE_ECHO_WORD"][..]]);
        assert_eq!((row.cadence_ms)(&pins("w")), 7_000);
        assert!(row.runners.is_empty());
        assert_eq!((row.files)(&pins("w")), Vec::<PathBuf>::new());
        assert!(row.period.is_none());
        assert_eq!(row.stream(), "watch.fixture-echo");
    }

    #[test_id(t7rbold)]
    #[test]
    fn the_turn_of_a_composed_row_receives_the_value_of_the_config_key_it_declared() {
        for word in ["gold", "silver"] {
            let row = row();
            let (_, stream, tick) = (row.boot)();
            let mut rig = TaskRig::new(1, (row.build)(&pins(word)))
                .expect("the row boots")
                .double("fixture.say", |_| Ok(String::new()));
            rig.tick(stream, tick).expect("the tick runs");
            let said: Vec<String> = rig
                .requested()
                .iter()
                .filter(|q| q.name == "fixture.say")
                .map(|q| q.input.clone())
                .collect();
            assert_eq!(said, [word]);
        }
    }

    #[test_id(trkw42j)]
    #[test]
    fn a_config_key_the_settings_lack_builds_the_row_refused_naming_the_key() {
        let lacking = pinned(&[]);
        let why = (row().build)(&lacking).refused.expect("it refuses");
        assert!(why.contains("FIXTURE_ECHO_WORD"), "{why}");
        assert_eq!((row().cadence_ms)(&lacking), 0);
    }

    #[test_id(tlbuk5e)]
    #[test]
    fn a_composed_row_with_a_period_fires_on_it_with_the_duty_it_declared() {
        let s = pinned(&[("FIXTURE_PERIOD_MS", "60000")]);
        let row = named("fixture-period");
        let period = row.period.expect("the declared period");
        assert_eq!(period.duty, task_kernel::Duty::Probe);
        assert!(period.why.contains("nothing to wake on"), "{}", period.why);
        assert_eq!((period.every)(&s), 60_000);
        let mut rig = declared("fixture-period", &s);
        rig.advance(59_999).unwrap();
        assert!(turns(&rig, "fixture-period").is_empty());
        rig.advance(1).unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(
            turns(&rig, "fixture-period").len(),
            2,
            "one turn on each period"
        );
    }

    #[test_id(toptpc0)]
    #[test]
    fn a_composed_row_that_declares_keys_is_handed_those_that_moved_and_one_that_does_not_is_not() {
        let s = pinned(&[("FIXTURE_ECHO_WORD", "w")]);
        let moved = StoreChanged {
            rev: 2,
            keys: vec![
                "fixture-keys/a".into(),
                "fixture-keys-look/c".into(),
                "other/x".into(),
                "fixture/b".into(),
            ],
            ..Default::default()
        };
        let mut keyed = declared("fixture-keys", &s);
        keyed.deliver(runtime::STORE_STREAM, moved.kind()).unwrap();
        keyed.advance(60_000).unwrap();
        assert_eq!(
            turns(&keyed, "fixture-keys"),
            ["woke delivered=[\"store:fixture-keys/a\"]"]
        );
        let mut plain = declared("fixture-echo", &s);
        plain.deliver(runtime::STORE_STREAM, moved.kind()).unwrap();
        plain.advance(60_000).unwrap();
        let said: Vec<_> = plain.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(
            said,
            ["fixture.say"],
            "it woke, and a row declaring no keys is told none"
        );
        assert!(!(named("fixture-echo").wake)(&s, Default::default()).keys);
    }

    #[test_id(tfg044r)]
    #[test]
    fn a_period_whose_length_the_decider_gives_as_zero_refuses_the_row_and_wakes_it_on_none() {
        let zero = pinned(&[("FIXTURE_PERIOD_MS", "0")]);
        let row = named("fixture-period");
        let why = (row.build)(&zero).refused.expect("it refuses");
        assert!(
            why.contains("fixture-period") && why.contains("period"),
            "{why}"
        );
        let every = row.period.expect("declared").every;
        assert_eq!(every(&zero), task_kernel::decide::REFUSED_PERIOD_MS);
        assert_eq!(every(&pinned(&[])), task_kernel::decide::REFUSED_PERIOD_MS);
        assert!((row.build)(&pinned(&[("FIXTURE_PERIOD_MS", "5")]))
            .refused
            .is_none());
    }

    #[test_id(t6hgkwe)]
    #[test]
    fn every_duty_and_pool_a_declaration_names_is_one_the_row_and_the_engine_have() {
        use task_kernel::Duty;
        let kernel = |d: Duty| match d {
            Duty::Heartbeat => "Heartbeat",
            Duty::Sampler => "Sampler",
            Duty::Probe => "Probe",
            Duty::Poll => "Poll",
            Duty::Backstop => "Backstop",
        };
        let declared: Vec<_> = task_declaration::Duty::ALL
            .iter()
            .map(|d| d.variant())
            .collect();
        let named: Vec<_> = [
            Duty::Heartbeat,
            Duty::Sampler,
            Duty::Probe,
            Duty::Poll,
            Duty::Backstop,
        ]
        .map(kernel)
        .into();
        assert_eq!(declared, named);
        let pools: Vec<_> = task_declaration::Pool::ALL
            .iter()
            .map(|p| p.variant().to_string())
            .collect();
        let classes: Vec<_> = EffectClass::ALL.iter().map(|c| format!("{c:?}")).collect();
        assert_eq!(pools, classes);
    }

    #[test_id(tmcdtd5)]
    #[test]
    fn a_composed_rows_unit_end_arrives_inside_its_gap_only_when_it_declares_so() {
        let s = pinned(&[
            ("FIXTURE_UNIT", "fixture-keyed.service"),
            ("FIXTURE_GAP_MS", "600000"),
        ]);
        let end = |unit: &str| runtime::units::scripted_end(unit, "success");
        let mut prompt = declared("fixture-unit-gap", &s);
        let (_, stream, tick) = (named("fixture-unit-gap").boot)();
        prompt.tick(stream, tick).unwrap();
        prompt.advance(1_000).unwrap();
        prompt
            .deliver(runtime::TOPIC_STREAM, end("fixture-keyed.service"))
            .unwrap();
        prompt.advance(1_000).unwrap();
        assert_eq!(
            turns(&prompt, "fixture-unit-gap").len(),
            2,
            "the boot turn, then the unit's end inside the gap"
        );
        prompt
            .deliver(runtime::TOPIC_STREAM, end("another.service"))
            .unwrap();
        prompt.advance(1_000).unwrap();
        assert_eq!(
            turns(&prompt, "fixture-unit-gap").len(),
            2,
            "a unit it does not declare wakes none"
        );
    }

    #[test_id(tc1z7d5)]
    #[test]
    fn the_end_of_a_unit_a_row_names_itself_wakes_it_once_its_gap_has_passed() {
        let s = pinned(&[("FIXTURE_GAP_MS", "600000")]);
        let row = named("fixture-unit-fixed");
        assert_eq!((row.units)(&s), ["fixture-fixed.service"]);
        let (_, stream, tick) = (row.boot)();
        let mut rig = declared("fixture-unit-fixed", &s);
        rig.tick(stream, tick).unwrap();
        rig.advance(1_000).unwrap();
        let end = runtime::units::scripted_end("fixture-fixed.service", "success");
        rig.deliver(runtime::TOPIC_STREAM, end).unwrap();
        rig.advance(1_000).unwrap();
        assert_eq!(
            turns(&rig, "fixture-unit-fixed").len(),
            1,
            "inside its gap it is not run"
        );
        rig.advance(600_000).unwrap();
        assert_eq!(
            turns(&rig, "fixture-unit-fixed").len(),
            2,
            "its end woke it when the gap passed"
        );
    }

    #[test_id(t8onykt)]
    #[test]
    fn a_composed_row_that_declares_arrivals_is_woken_by_a_file_arriving_and_not_by_one_taken_away()
    {
        let s = pinned(&[("FIXTURE_DIR", "fixture/arrivals")]);
        let row = named("fixture-arrivals");
        assert_eq!((row.files)(&s), [PathBuf::from("fixture/arrivals")]);
        let mut rig = declared("fixture-arrivals", &s);
        rig.deliver(
            runtime::FILE_STREAM,
            files(&["fixture/arrivals/a"], &["fixture/arrivals/a"]),
        )
        .unwrap();
        rig.advance(60_000).unwrap();
        assert!(
            turns(&rig, "fixture-arrivals").is_empty(),
            "a removal wakes nothing"
        );
        rig.deliver(runtime::FILE_STREAM, files(&["fixture/arrivals/b"], &[]))
            .unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(
            turns(&rig, "fixture-arrivals").len(),
            1,
            "an arrival wakes it"
        );
    }

    #[test_id(tfylu6s)]
    #[test]
    fn a_composed_row_watches_a_directory_for_each_registered_repository_and_a_change_under_the_second_wakes_it(
    ) {
        let reg = spira_config::repos::Registry::new(
            Some("one|sim/one|queue.local\ntwo|sim/two|queue.local\n"),
            &BTreeMap::new(),
            Path::new("sim/home"),
        );
        let names = reg.all();
        assert!(names.contains(&"one".to_string()) && names.contains(&"two".to_string()));
        let _scope = task_kernel::topics::scoped_registry(reg);
        let s = pinned(&[]);
        let under = |dir: &'static str| names.iter().map(move |n| PathBuf::from(dir).join(n));
        assert_eq!(
            (named("fixture-repos").files)(&s),
            under("fixture/run/fixture-rounds")
                .chain(under("fixture/queue"))
                .collect::<Vec<_>>()
        );
        let mut rig = declared("fixture-repos", &s);
        rig.deliver(
            runtime::FILE_STREAM,
            files(
                &["fixture/run/fixture-rounds/two/r1"],
                &["fixture/run/fixture-rounds/two/r1"],
            ),
        )
        .unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(
            turns(&rig, "fixture-repos").len(),
            1,
            "a removal under it is a change"
        );
        rig.deliver(runtime::FILE_STREAM, files(&["fixture/queue/two/q1"], &[]))
            .unwrap();
        rig.advance(60_000).unwrap();
        assert_eq!(turns(&rig, "fixture-repos").len(), 2);
    }

    #[test_id(tqpvya3)]
    #[test]
    fn a_request_runs_in_the_pool_its_decider_declared_and_one_it_declared_none_for_runs_in_host() {
        let composition = runtime_host::Composition::<crate::Settings, ()> {
            groups: &[DeciderRows::<crate::Settings, ()>::TASKS],
            shared: &[],
            signal_effects: &[],
            classes: &[DECIDER_CLASSES],
            shared_classes: &[],
            declared: &[],
            extra_forge_kinds: |_| Default::default(),
            unit_ran: "",
            repin_hold: |_, _| None,
            routes: Default::default(),
        };
        let class = |name: &str| composition.class(&EffectSpec::keyed(name, "k", "", 1_000));
        assert_eq!(class("fixture.fetch"), EffectClass::Store);
        assert_eq!(class("fixture.say"), EffectClass::Host);
        assert!(named("fixture-pool").effects.contains(&"fixture.fetch"));
    }

    fn earlier_row(stream: &'static str) -> Registration {
        use task_kernel::decide::{Decides, Wiring};
        let wiring = Wiring {
            stream,
            wake: "fixture-stream.tick",
            state: "fixture-stream.state",
            heard: "fixture-stream.heard",
            source: None,
        };
        Registration::new(
            "fixture-stream",
            Decides::new(
                super::stream::Decide::default(),
                decider::Values::default(),
                wiring,
            ),
        )
        .with_rows(runtime::event::RowCodec {
            stream,
            also: &[],
            tag: "fixture-stream.state",
            split: runtime::rows::split_whole,
            join: runtime::rows::join_whole,
        })
    }

    #[test_id(tbxwt0o)]
    #[test]
    fn a_row_composed_for_a_declared_stream_is_handed_the_state_journaled_there_and_hears_events_sent_to_it(
    ) {
        let row = named("fixture-stream");
        let (_, stream, tick) = (row.boot)();
        assert_eq!(stream, "task.fixture.stream");
        let mut rig = TaskRig::new(1, earlier_row("task.fixture.stream")).unwrap();
        rig.tick(stream, tick.clone()).unwrap();
        assert_eq!(turns(&rig, "fixture-stream"), ["woke delivered=[]"]);
        assert!(rig
            .journaled()
            .iter()
            .any(|e| e.kind.tag == "fixture-stream.state" && e.stream.0 == "task.fixture.stream"));
        rig.reopen(registration(row, &pinned(&[]))).unwrap();
        rig.boot_again().unwrap();
        assert_eq!(
            turns(&rig, "fixture-stream"),
            ["woke delivered=[]", "woke delivered=[]"],
            "the first turn of the composed row is handed what the stream carried"
        );
        rig.deliver(stream, EventKind::new("fixture.ping", "hello"))
            .unwrap();
        assert_eq!(
            turns(&rig, "fixture-stream").last().unwrap(),
            "heard fixture.ping hello delivered=[]"
        );
        assert!(rig
            .journaled()
            .iter()
            .all(|e| !e.stream.0.starts_with("watch.fixture-stream")));
    }
}
