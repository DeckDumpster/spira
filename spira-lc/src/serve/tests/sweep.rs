use super::*;

#[test_id(tqcpy2t)]
#[test]
fn the_store_sweep_expires_an_overdue_mending_row_and_leaves_a_live_one() {
    use state_store::{Config, Contract, MemBackend, Ports};
    const AT: i64 = 1_767_225_600;
    let clock = runtime::ports::VirtualClock::new(AT as u64 * 1_000);
    let contract = Contract::open(
        MemBackend::new(),
        Ports::virtual_clock(&clock),
        Config {
            min_lock_ttl_ms: 1_000,
        },
    )
    .unwrap();
    let store = crate::control::store::Store::new(contract, 1_000);
    let tip = "1".repeat(40);
    let run = |argv: &[&str]| lc(&store, argv, AT);
    run(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    run(&[
        "event",
        "bead",
        "sp-a",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#,
    ]);
    run(&[
        "event",
        "bead",
        "sp-a",
        "--expect",
        "WORKING",
        "--version",
        "1",
        "--actor",
        "t",
        "--kind",
        &format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#),
    ]);
    run(&[
        "cut",
        "b-1",
        "--repo",
        "spira",
        "--head",
        "H",
        "--base",
        "B",
        "--members",
        &format!("sp-a:{tip}"),
        "--actor",
        "t",
    ]);
    let round = |expect: &str, v: u64, kind: &str| {
        run(&[
            "event",
            "batch",
            "b-1",
            "--expect",
            expect,
            "--version",
            &v.to_string(),
            "--actor",
            "t",
            "--kind",
            kind,
        ])
    };
    round("OPEN", 1, r#"{"PassStarted":{"n":1,"head":"H"}}"#);
    round("CI_RUNNING", 2, r#"{"SuitesStarted":{"n":1}}"#);
    round("CI_RUNNING", 3, r#"{"Failed":{"suite":"test-a.sh","n":1}}"#);
    round("CI_RUNNING", 4, r#"{"Failed":{"suite":"test-b.sh","n":1}}"#);
    for (suite, secs) in [("test-a.sh", "60"), ("test-b.sh", "3600")] {
        run(&[
            "mending",
            "pickup",
            "b-1",
            "--pass",
            "1",
            "--suite",
            suite,
            "--deadline-secs",
            secs,
            "--actor",
            "mender",
        ]);
    }
    let state = |suite: &str| {
        store
            .mending("b-1", 1, suite)
            .unwrap()
            .unwrap()
            .row
            .state
            .as_str()
            .to_string()
    };
    assert_eq!(
        super::store_sweep(&store, AT),
        Ok(0),
        "nothing is overdue yet"
    );
    assert_eq!(super::store_sweep(&store, AT + 61), Ok(1));
    assert_eq!(state("test-a.sh"), "RETURNED", "the overdue row expired");
    assert_eq!(
        state("test-b.sh"),
        "MENDING",
        "the row within its deadline is left"
    );
    assert_eq!(
        super::store_sweep(&store, AT + 61),
        Ok(0),
        "a second sweep finds nothing overdue"
    );
}

#[test_id(tjnghcv)]
#[test]
fn the_journal_sweep_finishes_over_many_steps_each_bounded() {
    use crate::control::journal::SWEEP_STEP;
    use crate::journal::counting::Counting;
    use serde_json::{json, Value};
    use state_store::{Config, Contract, MemBackend, Object, Ports, Request, Txn};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let counter = Arc::new(AtomicUsize::new(0));
    let backend = Counting::new(MemBackend::new(), counter.clone());
    let ports = || Ports::virtual_clock(&runtime::ports::VirtualClock::new(1_000));
    let raw = Contract::open(
        backend.clone(),
        ports(),
        Config {
            min_lock_ttl_ms: 1_000,
        },
    )
    .unwrap();
    let store = Arc::new(crate::control::store::Store::new(
        Contract::open(
            backend,
            ports(),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap(),
        1_000,
    ));
    let key = |table: &str, id: &str| crate::control::keys::runtime(table, &[id]);
    let mut writes: Vec<(String, Value)> = Vec::new();
    for n in 0..2_500 {
        writes.push((
            key("schedule", &format!("carried{n:05}")),
            json!({"at": 0, "stream": "s"}),
        ));
    }
    for n in 0..2_000 {
        writes.push((key("resolved", &format!("ghost{n:05}")), json!({})));
    }
    for n in 0..30 {
        writes.push((key("schedule", &format!("old{n}")), json!({"id": format!("old{n}"), "at": 1, "stream": "s", "kind": {"tag": "t", "body": "b"}, "cause": null, "correlation": "c"})));
        writes.push((key("fired", &format!("old{n}")), json!({})));
        let effect = |id: String| json!({"task": "t", "ekey": format!("e{id}"), "request_id": id, "stream": "s", "spec": {}, "requested_at": 1, "deadline_at": 2});
        writes.push((
            crate::control::keys::runtime("effect", &["t", &format!("edone{n}")]),
            effect(format!("done{n}")),
        ));
        writes.push((key("resolved", &format!("done{n}")), json!({})));
    }
    writes.push((key("schedule", "live"), json!({"id": "live", "at": 1, "stream": "s", "kind": {"tag": "t", "body": "b"}, "cause": null, "correlation": "c"})));
    writes.push((crate::control::keys::runtime("effect", &["t", "eopen"]), json!({"task": "t", "ekey": "eopen", "request_id": "open", "stream": "s", "spec": {}, "requested_at": 1, "deadline_at": 2})));
    for (n, chunk) in writes.chunks(100).enumerate() {
        let txn = chunk
            .iter()
            .fold(Txn::new(), |t, (k, v)| t.put(k, Object::new(v.clone())));
        assert!(
            raw.txn(&txn, &Request::new(&format!("seed-{n}"), "test", "seed"))
                .unwrap()
                .succeeded
        );
    }
    let step = |argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        crate::journal::answer(crate::journal::run(&argv, &*store))
    };
    let bound = 2 * SWEEP_STEP + 100;
    let sweep = |dry: bool| -> (u64, u64, u64) {
        let mut cursor: Option<String> = None;
        let mut totals = (0, 0, 0);
        let mut steps = 0;
        loop {
            let mut argv = vec!["sweep"];
            if dry {
                argv.push("--dry-run");
            }
            if let Some(c) = &cursor {
                argv.extend(["--from", c]);
            }
            counter.store(0, Ordering::SeqCst);
            let (code, out) = step(&argv);
            assert_eq!(code, 0, "{out}");
            steps += 1;
            let asked = counter.load(Ordering::SeqCst);
            assert!(
                asked <= bound,
                "one step asked the backend for {asked} keys (bound {bound})"
            );
            let v: Value = serde_json::from_str(&out).unwrap();
            totals = (
                totals.0 + v["idless_schedules"].as_u64().unwrap(),
                totals.1 + v["indexed_schedules"].as_u64().unwrap(),
                totals.2 + v["indexed_effects"].as_u64().unwrap(),
            );
            match v["next"].as_str() {
                Some(c) => cursor = Some(c.to_string()),
                None => {
                    assert!(
                        steps >= 3,
                        "{steps} steps: the per-step bound was checked over one step"
                    );
                    return totals;
                }
            }
        }
    };
    let exists = |k: &str| raw.get(k).unwrap().is_some();
    let indexed = crate::control::keys::runtime("journal-meta", &["indexed"]);
    let count = |table: &str| {
        raw.list(
            &[crate::control::keys::runtime_table(table).as_str()],
            &state_store::Selector::Everything,
        )
        .unwrap()
        .0
        .len()
    };
    let tables = || {
        [
            "schedule",
            "pending",
            "open-effect",
            "resolved",
            "journal-meta",
        ]
        .map(count)
    };
    let before = tables();
    assert_eq!(sweep(true), (2_500, 1, 1));
    assert!(
        tables() == before && !exists(&indexed),
        "a dry run writes nothing"
    );
    assert_eq!(sweep(false), (2_500, 1, 1));
    assert!(
        exists(&indexed) && !exists(&key("schedule", "carried00000")) && count("resolved") == 0
    );
    assert!(
        exists(&key("pending", "live")) && exists(&key("open-effect", "open")),
        "the open rows are indexed"
    );
    for (argv, wanted) in [(["open-effects"], "open"), (["due"], "live")] {
        counter.store(0, Ordering::SeqCst);
        let (code, out) = step(&argv);
        let rows: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(code, 0, "{out}");
        assert!(
            rows.as_array().unwrap().len() == 1 && out.contains(wanted),
            "{argv:?}: {out}"
        );
        let asked = counter.load(Ordering::SeqCst);
        assert!(asked <= 8, "{argv:?} asked the backend for {asked} keys");
    }
}

mod idle {
    use crate::control::store::counting::Counting;
    use crate::control::store::Store;
    use state_store::{events_key, Config, Contract, Ports, EVENTS_PREFIX};

    const AT: i64 = 1_767_225_600;
    const DAY: i64 = 86_400;

    struct Rig {
        store: Store<Counting>,
        clock: runtime::ports::VirtualClock,
    }

    impl Rig {
        fn new() -> Rig {
            let clock = runtime::ports::VirtualClock::new(AT as u64 * 1_000);
            let contract = Contract::open(
                Counting::default(),
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap();
            Rig {
                store: Store::new(contract, 1_000),
                clock,
            }
        }

        fn run(&self, argv: &[&str], now: i64) {
            let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            let request = crate::control::served::request_id();
            let (code, out) = crate::control::state::run(
                &self.store,
                &args,
                &crate::control::state::Call {
                    now,
                    request: &request,
                    inputs: &crate::control::claimable::FIXED,
                },
            );
            assert_eq!(code, 0, "{argv:?}: {out}");
        }

        /// Audited commits the folds count: a claim and a refused claim.
        fn busy(&self, id: &str, now: i64) {
            self.run(&["create-bead", id, "--repo", "spira", "--ready"], now);
            self.run(
                &[
                    "event",
                    "bead",
                    id,
                    "--expect",
                    "READY",
                    "--version",
                    "0",
                    "--actor",
                    "t",
                    "--kind",
                    r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#,
                ],
                now,
            );
            let again: Vec<String> = [
                "event",
                "bead",
                id,
                "--expect",
                "READY",
                "--version",
                "0",
                "--actor",
                "u",
                "--kind",
                r#"{"Claim":{"holder":"dwarf-2","lease_until":1767229200}}"#,
            ]
            .map(String::from)
            .to_vec();
            let request = crate::control::served::request_id();
            let (code, out) = crate::control::state::run(
                &self.store,
                &again,
                &crate::control::state::Call {
                    now,
                    request: &request,
                    inputs: &crate::control::claimable::FIXED,
                },
            );
            assert_eq!(code, crate::REFUSED, "{out}");
        }

        /// The rows under a tally's prefix, its cursor aside.
        fn tallied(&self, prefix: &str) -> usize {
            let held = self
                .store
                .contract()
                .list(&[prefix], &state_store::Selector::Everything)
                .unwrap()
                .0;
            held.iter().filter(|i| !i.key.ends_with("/cursor")).count()
        }

        fn sweep(&self, now: i64) {
            super::super::sweep_tick(&self.store, now, Ok(DAY as u64));
        }

        fn calls(&self) -> Vec<(&'static str, String, usize)> {
            self.store.contract().backend().take()
        }

        fn head(&self) -> u64 {
            self.store.contract().head().unwrap()
        }

        /// A mending row a mender picks up, due `secs` after `AT`.
        fn mending(&self, secs: &str) {
            let tip = "1".repeat(40);
            let run = |argv: &[&str]| self.run(argv, AT);
            run(&["create-bead", "sp-m", "--repo", "spira", "--ready"]);
            run(&[
                "event",
                "bead",
                "sp-m",
                "--expect",
                "READY",
                "--version",
                "0",
                "--actor",
                "t",
                "--kind",
                r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#,
            ]);
            run(&[
                "event",
                "bead",
                "sp-m",
                "--expect",
                "WORKING",
                "--version",
                "1",
                "--actor",
                "t",
                "--kind",
                &format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#),
            ]);
            run(&[
                "cut",
                "b-1",
                "--repo",
                "spira",
                "--head",
                "H",
                "--base",
                "B",
                "--members",
                &format!("sp-m:{tip}"),
                "--actor",
                "t",
            ]);
            let round = |expect: &str, v: u64, kind: &str| {
                run(&[
                    "event",
                    "batch",
                    "b-1",
                    "--expect",
                    expect,
                    "--version",
                    &v.to_string(),
                    "--actor",
                    "t",
                    "--kind",
                    kind,
                ])
            };
            round("OPEN", 1, r#"{"PassStarted":{"n":1,"head":"H"}}"#);
            round("CI_RUNNING", 2, r#"{"SuitesStarted":{"n":1}}"#);
            round("CI_RUNNING", 3, r#"{"Failed":{"suite":"test-a.sh","n":1}}"#);
            run(&[
                "mending",
                "pickup",
                "b-1",
                "--pass",
                "1",
                "--suite",
                "test-a.sh",
                "--deadline-secs",
                secs,
                "--actor",
                "mender",
            ]);
        }
    }

    #[test_id(thm2pne)]
    #[test]
    fn the_sweep_indexes_the_newest_audits_of_a_log_written_without_the_index() {
        let rig = Rig::new();
        rig.busy("sp-a", AT);
        let index = || rig.tallied("newest-audit/into/");
        let written = index();
        let (held, _) = rig
            .store
            .contract()
            .list(&["newest-audit/"], &state_store::Selector::Everything)
            .unwrap();
        for (n, item) in held.iter().enumerate() {
            let req = state_store::Request::new(&format!("drop-{n}"), "t", "t");
            rig.store.contract().delete(&item.key, None, &req).unwrap();
        }
        assert!(written > 0 && index() == 0, "{written} entries to rebuild");
        rig.sweep(AT + 5);
        assert_eq!(index(), written);
        rig.calls();
        assert!(rig.store.newest_audit_into(0, "WORKING").unwrap().is_some());
        let asked = rig.calls();
        assert!(
            asked.iter().all(|(_, key, _)| key != EVENTS_PREFIX),
            "the answer walked the log: {asked:?}"
        );
    }

    #[test_id(t8gkv1f)]
    #[test]
    fn a_second_sweep_with_no_commit_between_asks_the_store_nothing() {
        let rig = Rig::new();
        rig.busy("sp-a", AT);
        rig.calls();
        rig.sweep(AT + 5);
        assert!(
            !rig.calls().is_empty(),
            "the first sweep reads: the matcher can see a call"
        );
        rig.sweep(AT + 10);
        assert_eq!(rig.calls(), vec![]);
        rig.sweep(AT + 15);
        assert_eq!(rig.calls(), vec![]);
    }

    #[test_id(t8agk8p)]
    #[test]
    fn a_commit_between_sweeps_is_read_only_past_the_cursor() {
        let rig = Rig::new();
        rig.busy("sp-a", AT);
        rig.sweep(AT + 5);
        rig.sweep(AT + 10);
        let seen = rig.head();
        rig.busy("sp-b", AT + 11);
        rig.calls();
        rig.store
            .contract()
            .backend()
            .afters
            .lock()
            .unwrap()
            .clear();
        rig.sweep(AT + 15);
        let events: Vec<Option<String>> = rig
            .store
            .contract()
            .backend()
            .afters
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _)| p == EVENTS_PREFIX)
            .map(|(_, a)| a.clone())
            .collect();
        assert!(!events.is_empty(), "the new commit is read");
        assert!(
            events
                .iter()
                .all(|a| a.as_ref().is_some_and(|a| *a >= events_key(seen))),
            "an events/ read before revision {seen}: {events:?}"
        );
        match rig.store.edge_tally(AT + 15).unwrap() {
            crate::control::edges::EdgeTally::Ready(c) => assert_eq!(
                c.applied.values().map(|v| v.1).sum::<u64>(),
                2,
                "both claims counted once"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test_id(tt67c40)]
    #[test]
    fn what_ages_out_is_expired_when_it_falls_due_and_nothing_is_asked_before() {
        let rig = Rig::new();
        rig.busy("sp-a", AT);
        rig.sweep(AT + 5);
        rig.sweep(AT + 10);
        let moves = rig.store.day_moves("bead", AT + 10).unwrap();
        assert!(
            matches!(&moves, crate::control::landed::Landed::Ready(m) if !m.is_empty()),
            "the tick keeps the day's moves: {moves:?}"
        );
        rig.calls();
        let held = || {
            [crate::control::keys::EDGES, crate::control::keys::REFUSALS].map(|p| rig.tallied(p))
        };
        assert!(
            held().iter().all(|n| *n > 0),
            "there are minutes to age out: {:?}",
            held()
        );
        rig.calls();
        rig.sweep(AT + DAY - 60);
        assert_eq!(rig.calls(), vec![], "nothing is due inside the day");
        rig.sweep(AT + DAY + 120);
        assert_eq!(held(), [0, 0]);
        rig.sweep(AT + DAY + 125);
        rig.calls();
        rig.sweep(AT + DAY + 130);
        assert_eq!(rig.calls(), vec![]);
    }

    #[test_id(tyu6xr5)]
    #[test]
    fn the_mending_sweep_asks_nothing_until_its_earliest_deadline_and_then_expires_the_row() {
        let rig = Rig::new();
        rig.mending("60");
        let sweep = |now| super::super::store_sweep(&rig.store, now);
        rig.calls();
        assert_eq!(sweep(AT + 5), Ok(0));
        assert!(!rig.calls().is_empty(), "the first sweep reads the rows");
        assert_eq!(sweep(AT + 10), Ok(0));
        assert_eq!(rig.calls(), vec![]);
        rig.clock.advance(61_000);
        assert_eq!(sweep(AT + 61), Ok(1));
        assert_eq!(
            rig.store
                .mending("b-1", 1, "test-a.sh")
                .unwrap()
                .unwrap()
                .row
                .state
                .as_str(),
            "RETURNED"
        );
    }

    #[test_id(tlhio17)]
    #[test]
    fn a_pickup_after_a_sweep_that_found_no_deadline_is_expired_when_it_falls_due() {
        let rig = Rig::new();
        assert_eq!(super::super::store_sweep(&rig.store, AT), Ok(0));
        rig.mending("60");
        assert_eq!(super::super::store_sweep(&rig.store, AT + 5), Ok(0));
        assert_eq!(super::super::store_sweep(&rig.store, AT + 61), Ok(1));
    }

    #[test_id(ti7nxs3)]
    #[test]
    fn a_cursor_with_nothing_to_write_is_stored_once_it_runs_a_page_ahead() {
        const PAGE: usize = 5;
        let rig = Rig::new();
        let s = &rig.store;
        use crate::control::keys;
        let folds: [(&str, &dyn Fn(usize)); 4] = [
            (keys::STAYS_CURSOR, &|page| {
                s.fold_stays(AT, page).unwrap();
            }),
            (keys::EDGES_CURSOR, &|page| {
                s.fold_edges(AT, page).unwrap();
            }),
            (keys::REFUSALS_CURSOR, &|page| {
                s.fold_refusals(AT, page).unwrap();
            }),
            (keys::LANDED_CURSOR, &|page| {
                s.fold_landed(AT, page).unwrap();
            }),
        ];
        for (key, fold) in folds {
            let stored = || {
                s.contract().get(key).unwrap().unwrap().value.data["rev"]
                    .as_u64()
                    .unwrap()
            };
            fold(1_000);
            let first = stored();
            let written: Vec<u64> = (0..PAGE - 1)
                .map(|n| {
                    let put = state_store::Txn::new().put(
                        &format!("unrelated/{key}/{n}"),
                        state_store::Object::new(serde_json::json!(1)),
                    );
                    s.contract()
                        .txn(
                            &put,
                            &state_store::Request::new(&format!("{key}-{n}"), "t", "t"),
                        )
                        .unwrap();
                    fold(PAGE);
                    stored()
                })
                .collect();
            assert_eq!(
                written[..PAGE - 2],
                [first; PAGE - 2],
                "{key}: nothing is written inside a page"
            );
            assert_eq!(
                written[PAGE - 2],
                rig.head() - 1,
                "{key}: written once a page ahead"
            );
        }
    }
}

mod priced {
    use runtime::ports::VirtualClock;
    use state_store::{
        Backend, Config, Contract, Error, LogEntry, MemBackend, Object, Ports, Request, Result,
        Txn, Version, Write,
    };
    use std::sync::{Arc, Mutex};

    const MAX_READ_MS: u64 = 100;

    #[derive(Default)]
    pub(super) struct Seen {
        /// (revision asked for, head at that moment) of each `range` call.
        pub ranges: Vec<(u64, u64)>,
        /// (revision asked for, revision of the `range` before it) of each page's lookups.
        pub lookups: Vec<(u64, u64)>,
        /// Ends the `range` call that makes `ranges` this long.
        pub refuse_range: Option<usize>,
        /// Ends this `get_many` call, counting from the first.
        pub refuse_get_many: Option<usize>,
        get_manys: usize,
    }

    /// A backend charging a virtual clock 1 ms per KiB it reads, ending a read charged over the limit.
    #[derive(Clone)]
    pub(super) struct Priced {
        inner: MemBackend,
        clock: VirtualClock,
        pub seen: Arc<Mutex<Seen>>,
    }

    fn ended() -> Error {
        Error::Backend(format!(
            "{} (100 ms; 0 ms at the gate)",
            state_store::READ_ENDED
        ))
    }

    impl Priced {
        fn charge(&self, bytes: usize) -> Result<()> {
            let ms = bytes as u64 / 1_024;
            self.clock.advance(ms);
            if ms > MAX_READ_MS {
                return Err(ended());
            }
            Ok(())
        }
    }

    impl Backend for Priced {
        fn head(&self) -> Result<u64> {
            self.inner.head()
        }
        fn get(&self, key: &str, at: u64) -> Result<Option<Version>> {
            self.inner.get(key, at)
        }
        fn get_many(&self, keys: &[&str], at: u64) -> Result<Vec<Option<Version>>> {
            let refused = {
                let mut seen = self.seen.lock().unwrap();
                seen.get_manys += 1;
                if let (false, Some((page, _))) = (
                    keys.iter().any(|k| k.contains("journal-meta")),
                    seen.ranges.last().copied(),
                ) {
                    seen.lookups.push((at, page));
                }
                seen.refuse_get_many == Some(seen.get_manys)
            };
            if refused {
                return Err(ended());
            }
            let v = self.inner.get_many(keys, at)?;
            self.charge(v.iter().flatten().map(|v| v.value.len()).sum())?;
            Ok(v)
        }
        fn range(
            &self,
            prefix: &str,
            after: Option<&str>,
            limit: usize,
            at: u64,
        ) -> Result<Vec<(String, Version)>> {
            let head = self.inner.head()?;
            let refused = {
                let mut seen = self.seen.lock().unwrap();
                seen.ranges.push((at, head));
                seen.refuse_range == Some(seen.ranges.len())
            };
            if refused {
                return Err(ended());
            }
            let rows = self.inner.range(prefix, after, limit, at)?;
            self.charge(rows.iter().map(|r| r.1.value.len()).sum())?;
            Ok(rows)
        }
        fn owned_by(
            &self,
            owner: &str,
            after: Option<&str>,
            limit: usize,
            at: u64,
        ) -> Result<Vec<String>> {
            self.inner.owned_by(owner, after, limit, at)
        }
        fn due(&self, now: u64, limit: usize, at: u64) -> Result<Vec<String>> {
            self.inner.due(now, limit, at)
        }
        fn commit(&self, expect: u64, batch: &[Write]) -> Result<u64> {
            self.inner.commit(expect, batch)
        }
        fn log(&self, from: u64, max_mains: usize) -> Result<Vec<LogEntry>> {
            self.inner.log(from, max_mains)
        }
        fn compact(&self, rev: u64) -> Result<()> {
            self.inner.compact(rev)
        }
    }

    pub(super) struct Fixture {
        pub store: crate::control::store::Store<Priced>,
        pub raw: Contract<MemBackend>,
        pub seen: Arc<Mutex<Seen>>,
    }

    impl Fixture {
        /// `rows` closed effects, each padded by `pad` bytes of spec and named by its marker.
        pub(super) fn closed_effects(rows: usize, pad: usize) -> Self {
            let (inner, clock) = (MemBackend::new(), VirtualClock::new(1_000));
            let config = || Config {
                min_lock_ttl_ms: 1_000,
            };
            let raw =
                Contract::open(inner.clone(), Ports::virtual_clock(&clock), config()).unwrap();
            let seen: Arc<Mutex<Seen>> = Default::default();
            let backend = Priced {
                inner,
                clock: clock.clone(),
                seen: seen.clone(),
            };
            let store = crate::control::store::Store::new(
                Contract::open(backend, Ports::virtual_clock(&clock), config()).unwrap(),
                1_000,
            );
            let mut writes = Vec::new();
            for n in 0..rows {
                let id = format!("r{n:05}");
                let row = serde_json::json!({"task": "t", "ekey": format!("e{n:05}"), "request_id": id, "stream": "s", "spec": "x".repeat(pad), "requested_at": 1, "deadline_at": 2});
                writes.push((Self::effect_key(n), row));
                writes.push((
                    crate::control::keys::runtime("resolved", &[&id]),
                    serde_json::json!({}),
                ));
            }
            for (n, chunk) in writes.chunks(100).enumerate() {
                let txn = chunk
                    .iter()
                    .fold(Txn::new(), |t, (k, v)| t.put(k, Object::new(v.clone())));
                assert!(
                    raw.txn(&txn, &Request::new(&format!("seed-{n}"), "test", "seed"))
                        .unwrap()
                        .succeeded
                );
            }
            Fixture { store, raw, seen }
        }

        pub(super) fn effect_key(n: usize) -> String {
            crate::control::keys::runtime("effect", &["t", &format!("e{n:05}")])
        }

        pub(super) fn call(&self, argv: &[String]) -> (i32, String) {
            crate::journal::answer(crate::journal::run(&argv[1..], &self.store))
        }

        /// Forgets what was seen so far and ends the numbered calls from here on.
        pub(super) fn arm(&self, refuse_range: Option<usize>, refuse_get_many: Option<usize>) {
            *self.seen.lock().unwrap() = Seen {
                refuse_range,
                refuse_get_many,
                ..Seen::default()
            };
        }

        pub(super) fn dry_effect_step(&self) -> (i32, String) {
            self.call(&["journal", "sweep", "--dry-run", "--from", "effect:"].map(String::from))
        }

        pub(super) fn keys_under(&self, table: &str) -> usize {
            self.raw
                .list(
                    &[crate::control::keys::runtime_table(table).as_str()],
                    &state_store::Selector::Everything,
                )
                .unwrap()
                .0
                .len()
        }
    }
}

#[test_id(ta47wlt)]
#[test]
fn the_journal_sweep_completes_when_a_read_is_priced_by_the_bytes_it_returns() {
    let f = priced::Fixture::closed_effects(200, 4_850);
    let mut effect_steps: Vec<usize> = Vec::new();
    let mut step = |argv: &[String]| {
        let before = f.seen.lock().unwrap().ranges.len();
        let answered = f.call(argv);
        if argv.iter().any(|a| a.starts_with("effect:")) {
            effect_steps.push(f.seen.lock().unwrap().ranges.len() - before);
        }
        answered
    };
    let (code, out) = crate::journal::sweep_until_done(&mut step, true, None);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (v["complete"].as_bool(), v["deleted_effects"].as_u64()),
        (Some(true), Some(200)),
        "{out}"
    );
    let (_, before_last) = effect_steps.split_last().unwrap();
    assert!(
        !before_last.is_empty() && before_last.iter().all(|pages| *pages > 1),
        "pages per effect step: {effect_steps:?}"
    );
    let (code, out) = crate::journal::sweep_until_done(&mut |argv| f.call(argv), false, None);
    assert_eq!(code, 0, "{out}");
    assert_eq!((f.keys_under("effect"), f.keys_under("resolved")), (0, 0));
}

#[test_id(t7z37jh)]
#[test]
fn a_sweep_step_whose_later_read_is_ended_answers_the_pages_it_finished() {
    // Small enough that 25 rows fit inside the step's budget, so a second page is always asked.
    let f = priced::Fixture::closed_effects(60, 900);
    f.arm(Some(2), None);
    assert_kept_the_first_page(&f.dry_effect_step());
}

#[test_id(to0e3dj)]
#[test]
fn each_sweep_page_is_read_at_the_head_current_when_it_is_asked() {
    let f = priced::Fixture::closed_effects(100, 0);
    let (code, out) = crate::journal::sweep_until_done(&mut |argv| f.call(argv), false, None);
    assert_eq!(code, 0, "{out}");
    let seen = f.seen.lock().unwrap();
    let split: Vec<&(u64, u64)> = seen
        .lookups
        .iter()
        .filter(|(at, page)| at != page)
        .collect();
    assert!(
        seen.lookups.len() > 2 && split.is_empty(),
        "(lookup, page) revisions that differ: {split:?}"
    );
    let stale: Vec<&(u64, u64)> = seen.ranges.iter().filter(|(at, head)| at != head).collect();
    assert!(
        seen.ranges.len() > 2 && stale.is_empty(),
        "(asked, head) of the stale reads: {stale:?}"
    );
}

fn assert_kept_the_first_page((code, out): &(i32, String)) {
    assert_eq!(*code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(out).unwrap();
    assert_eq!(v["deleted_effects"].as_u64(), Some(4), "{out}");
    assert_eq!(
        v["next"].as_str(),
        Some(format!("effect:{}", priced::Fixture::effect_key(3)).as_str()),
        "{out}"
    );
}

#[test_id(tf80wq4)]
#[test]
fn a_sweep_step_whose_later_lookup_is_ended_answers_only_the_pages_it_finished() {
    let f = priced::Fixture::closed_effects(60, 900);
    // The step's first `get_many` is the indexed mark, then one per page.
    f.arm(None, Some(3));
    assert_kept_the_first_page(&f.dry_effect_step());
}

#[test_id(tcejh2p)]
#[test]
fn a_sweep_step_whose_first_page_read_is_ended_answers_the_error() {
    for (range, get_many) in [(Some(1), None), (None, Some(2))] {
        let f = priced::Fixture::closed_effects(60, 900);
        f.arm(range, get_many);
        let (code, out) = f.dry_effect_step();
        assert!(
            code != 0 && out.contains(state_store::READ_ENDED),
            "range {range:?}, get_many {get_many:?}: {code} {out}"
        );
    }
}
