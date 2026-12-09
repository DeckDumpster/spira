//! `brain-dirty` on virtual time with the source program's double answering at the message
//! boundary the scheduler sends over a socket in production.

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use runtime::host::VirtualDriver;
    use runtime::ports::{Clock, VirtualClock};
    use runtime::{
        Command, Ctx, Engine, Event, EventKind, EventKindTag, Handler, MemJournal, Projection,
        Registration,
    };
    use runtime_watchers::brain_dirty::{self, BrainDirty};
    use sim::doubles::Doubles;
    use sim::programs::{ProgramDouble, Step};

    const INTERVAL_MS: u64 = 60_000;
    const NOW_MS: u64 = 1_000_000;
    const TICKER: EventKindTag = "ticker.tick";

    /// Another task on the same clock: it ticks every ten virtual seconds.
    struct Ticker(Arc<AtomicU64>);

    impl Handler for Ticker {
        fn interests(&self) -> &[EventKindTag] {
            &[TICKER]
        }

        fn handle(&self, _: &Ctx, _: &Projection, ev: &Event) -> Vec<Command> {
            self.0.fetch_add(1, Ordering::SeqCst);
            vec![Command::Timer {
                at: ev.at + 10_000,
                kind: EventKind::new(TICKER, ""),
            }]
        }
    }

    fn old_path() -> String {
        serde_json::to_string(&decider::Wiki {
            wiki: "wiki".into(),
            not_repo: false,
            dirty: vec![("old.md".into(), 0)],
        })
        .unwrap()
    }

    struct World {
        driver: VirtualDriver,
        clock: VirtualClock,
        journal: Arc<MemJournal>,
        program: Arc<ProgramDouble>,
        published: Arc<Mutex<Vec<String>>>,
        ticks: Arc<AtomicU64>,
    }

    fn world(program: ProgramDouble) -> World {
        let clock = VirtualClock::new(NOW_MS);
        let journal = MemJournal::new();
        let ticks = Arc::new(AtomicU64::new(0));
        let rows = vec![
            brain_dirty::registration(BrainDirty {
                interval_ms: INTERVAL_MS,
                age_secs: 600,
            }),
            Registration::new("ticker", Ticker(ticks.clone())),
        ];
        let engine = Engine::open(journal.clone(), Arc::new(clock.clone()), rows, 1).unwrap();
        let published = Arc::new(Mutex::new(vec![]));
        let said = published.clone();
        let runner = Doubles::default().double(task_kernel::answers::WATCH_PUBLISH, move |input| {
            said.lock().unwrap().push(input.to_string());
            Ok(String::new())
        });
        let program = Arc::new(program);
        let mut driver = VirtualDriver::new(engine, clock.clone(), Arc::new(runner))
            .with_programs(program.clone());
        driver
            .engine_mut()
            .start(brain_dirty::STREAM, EventKind::new(brain_dirty::TICK, ""));
        driver
            .engine_mut()
            .start("ticker", EventKind::new(TICKER, ""));
        World {
            driver,
            clock,
            journal,
            program,
            published,
            ticks,
        }
    }

    #[test_id(tn6y2sg)]
    #[test]
    fn a_path_past_the_limit_is_held_once_the_double_answers_and_the_clock_waits_for_it() {
        let mut w = world(
            ProgramDouble::new(brain_dirty::PROGRAM, &old_path())
                .then(Step::Withhold)
                .then(Step::Answer(old_path())),
        );
        w.driver.settle().unwrap();
        assert_eq!(w.driver.withheld().len(), 1, "the message is outstanding");
        assert!(w.published.lock().unwrap().is_empty());
        assert!(!w.driver.step(NOW_MS + 600_000).unwrap());
        assert_eq!(
            w.clock.now_ms(),
            NOW_MS,
            "virtual time does not advance while a reply is outstanding"
        );

        w.program.release();
        w.driver.settle().unwrap();
        assert!(w.driver.withheld().is_empty());
        let said = w.published.lock().unwrap().clone();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].contains("watch/brain-dirty")
                && said[0].contains("\"all\"")
                && said[0].contains("old.md")
        );
        assert!(w.driver.step(NOW_MS + 600_000).unwrap());
        assert!(
            w.clock.now_ms() > NOW_MS,
            "with the answer in, the clock moves"
        );
        assert_eq!(w.program.asked()[0].fact, "wiki.dirty");
        assert!(w.program.asked()[0].deadline_ms <= runtime::programs::DEADLINE_MAX_MS);
    }

    #[test_id(tp3d8kw)]
    #[test]
    fn a_program_that_exited_fails_the_message_by_name_while_another_task_ticks_and_the_next_message_starts_it_again(
    ) {
        let mut w = world(
            ProgramDouble::new(brain_dirty::PROGRAM, &old_path())
                .then(Step::Exit("exit status: 3".into()))
                .then(Step::Answer(old_path())),
        );
        w.driver.run_until(NOW_MS + INTERVAL_MS + 5_000).unwrap();

        let failed: Vec<String> = w
            .journal
            .log()
            .into_iter()
            .filter(|e| e.stream.0 == brain_dirty::STREAM && e.kind.tag == runtime::EFFECT_FAILED)
            .map(|e| e.kind.body)
            .collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].contains("source-disk exited") && failed[0].contains("exit status: 3"));
        assert!(
            w.ticks.load(Ordering::SeqCst) >= 6,
            "the other task's ticks ran on the same clock"
        );
        assert_eq!(
            w.program.started(),
            2,
            "the next message started the program again"
        );
        let said = w.published.lock().unwrap().clone();
        assert_eq!(
            said.len(),
            1,
            "the second message was answered and held: {said:?}"
        );
    }
}
