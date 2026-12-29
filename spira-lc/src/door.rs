//! The request door over a store of the caller's own: the production door's request path
//! (`serve::serve_one`, which records each task's reads) on a unix socket, answering from an
//! in-memory control store on a clock that `clock <ms>` advances. It serves the verbs the control
//! store serves, with no bd half where a composed verb has one, `task-reads`, and the reads answered
//! from that store outside those verbs; a composed verb the store does not serve, which needs the
//! content store, answers cannot-tell. No answer joins the content store's planning fields.

use std::collections::BTreeMap;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use runtime::ports::Clock;
use state_store::{Backend, Config, Contract, MemBackend, Ports};

use crate::callers::Answer;
use crate::control::store::Store;
use crate::serve::{Door, Ledger, TaskReadsSink, Work};

pub struct MemoryDoor<B: Backend = MemBackend> {
    store: Arc<Store<B>>,
}

impl MemoryDoor {
    /// An empty store served on `socket` by a thread that lives as long as the process.
    pub fn serve(socket: &Path) -> Result<MemoryDoor, String> {
        MemoryDoor::serve_backend(socket, MemBackend::new())
    }
}

impl MemoryDoor<state_store_sqlite::SqliteBackend> {
    /// The store in the file at `path`, served on `socket`: what a restart of the caller finds again.
    pub fn serve_file(socket: &Path, path: &Path) -> Result<Self, String> {
        Self::serve_file_with(socket, path, state_store_sqlite::Options::default())
    }

    /// [`serve_file`](Self::serve_file) with the caller's read clock and probe; the door sets
    /// the rest of what it needs over `options`.
    pub fn serve_file_with(
        socket: &Path,
        path: &Path,
        options: state_store_sqlite::Options,
    ) -> Result<Self, String> {
        let backend = state_store_sqlite::SqliteBackend::open(
            path,
            state_store_sqlite::Options {
                jump_on_open: false,
                // No other process reads this file, so a slow host costs time and not the answer.
                max_read_ms: state_store_sqlite::OFFLINE_MAX_READ_MS,
                ..options
            },
        )
        .map_err(|e| format!("{}: {e}", path.display()))?;
        Self::serve_backend(socket, backend)
    }
}

impl<B: Backend + Send + Sync + 'static> MemoryDoor<B> {
    fn serve_backend(socket: &Path, backend: B) -> Result<Self, String> {
        let clock = runtime::ports::VirtualClock::new(1_000);
        let contract = Contract::open(
            backend,
            Ports::virtual_clock(&clock),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .map_err(|e| e.to_string())?;
        let store = Arc::new(Store::new(contract, 1_000));
        let reads = Arc::new(crate::task_reads::TaskReads::default());
        let sink: TaskReadsSink = {
            let (store, reads) = (store.clone(), reads.clone());
            Arc::new(move |task, prefixes| {
                if let Err(e) = reads.note(&store, task, prefixes) {
                    eprintln!("memory door: task reads of {task} not recorded: {e}");
                }
            })
        };
        let served = store.clone();
        let ruled = clock.clone();
        let work: Work = Arc::new(move |req| work(&served, &reads, &ruled, req));
        let door = Arc::new(Door {
            ledger: Ledger::new(Duration::from_secs(5)),
            work,
            deadlines: crate::serve::Deadlines::of(Duration::from_secs(5)),
            task_reads: Some(sink),
            host: crate::control::served::Host::unconfigured(Arc::new(clock.clone())),
        });
        let listener =
            UnixListener::bind(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let door = door.clone();
                std::thread::spawn(move || {
                    crate::serve::serve_one(stream, None, Instant::now(), &door)
                });
            }
        });
        Ok(MemoryDoor { store })
    }

    /// Every task's recorded read prefixes, as the field's `task-reads` answers them.
    pub fn task_reads(&self) -> Result<BTreeMap<String, Vec<String>>, String> {
        let (code, out) = crate::task_reads::answer(&self.store);
        if code != 0 {
            return Err(out);
        }
        serde_json::from_str(&out).map_err(|e| format!("task-reads unparsed: {e}"))
    }
}

struct OnStore<'a, B: Backend>(&'a Store<B>, &'a dyn Clock);

impl<B: Backend> crate::callers::Machine for OnStore<'_, B> {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        let no_run_dir = || Err("the memory door has no run directory".to_string());
        crate::control::served::dispatch_on(self.0, args, &no_run_dir, self.1).unwrap_or((
            crate::CANNOT_TELL,
            format!("cannot tell: {} is not served by the memory door", args[0]),
        ))
    }
}

fn work<B: Backend>(
    store: &Store<B>,
    reads: &crate::task_reads::TaskReads,
    clock: &runtime::ports::VirtualClock,
    req: crate::serve::Request,
) -> Answer {
    let crate::serve::Request {
        argv, stdin, task, ..
    } = req;
    if argv.is_empty() {
        return Answer::out(crate::CANNOT_TELL, "cannot tell: no verb".into());
    }
    let argv = match stdin {
        Some(body) => crate::cutover::inline_payload_from(argv, &mut body.as_bytes()),
        None => argv,
    };
    if argv[0] == "dwell" {
        if let Err(e) = warm_dwell(store, &argv, clock) {
            return Answer::out(crate::CANNOT_TELL, format!("cannot tell: dwell: {e}"));
        }
    }
    let no_run_dir = || Err("the memory door has no run directory".to_string());
    let (code, out) = match crate::control::served::dispatch_on(store, &argv, &no_run_dir, clock) {
        Some(answer) => answer,
        None if argv[0] == "fact" => {
            crate::facts::cmd_on(store, &argv[1..], crate::control::served::epoch(clock))
        }
        // The door's time, in ms: it stands until a caller moves it, and never goes back.
        None if argv[0] == "clock" => match argv.get(1).and_then(|ms| ms.parse().ok()) {
            Some(ms) => {
                clock.advance_to(ms);
                (0, String::new())
            }
            None => (crate::CANNOT_TELL, "cannot tell: clock takes <ms>".into()),
        },
        None if argv[0] == "task-reads" => crate::task_reads::answer(store),
        None if argv[0] == "journal" => {
            crate::journal::answer(crate::journal::run(&argv[1..], store))
        }
        None if argv[0] == "ops-refusals" => {
            // The served process folds the tally on its sweep thread, which the door has none of.
            match store.fold_refusals(crate::control::served::epoch(clock), usize::MAX) {
                Ok(_) => {
                    crate::ops::refusals_on(store, &argv[1..], crate::control::served::epoch(clock))
                }
                Err(e) => (
                    crate::CANNOT_TELL,
                    format!("cannot tell: ops-refusals: {e}"),
                ),
            }
        }
        None if argv[0] == "mend-watch" => {
            crate::mend_watch::answer(store, &argv[1..], crate::control::served::epoch(clock))
        }
        // Nothing ships from the door's store, so nothing waits to.
        None if argv[0] == "ship-status" => {
            crate::ship_status_on(store.contract(), |_| Some(Ok(None)))
        }
        None if argv[0] == "writer-grants" => (0, crate::admin_writer::grants_json()),
        None if argv[0] == crate::control::served::ROSTERED_VERB => {
            crate::control::served::rostered(&argv)
        }
        None if matches!(argv[0].as_str(), "supersede" | "unhold") => {
            let answer = crate::callers::run(&argv[0], &argv[1..], &mut OnStore(store, clock));
            (
                answer.code,
                if answer.code == 0 {
                    answer.stdout
                } else {
                    answer.stderr
                },
            )
        }
        None if matches!(argv[0].as_str(), "bd-supersede" | "bd-note") => {
            match crate::plan::stamp_control(store, false) {
                Ok(_) => {
                    if let Some(task) = task
                        .as_deref()
                        .filter(|t| crate::task_reads::recorded(t, &argv[0]))
                    {
                        let watermark = state_store::phases::key_prefix(
                            crate::control::keys::PLANNING_WATERMARK,
                        );
                        let read: Vec<String> = state_store::phases::tracked_read_prefixes()
                            .into_iter()
                            .filter(|p| p == watermark)
                            .collect();
                        if let Err(e) = reads.note(store, task, &read) {
                            eprintln!("memory door: task reads of {task} not recorded: {e}");
                        }
                    }
                    (0, String::new())
                }
                Err(e) => (crate::CANNOT_TELL, e),
            }
        }
        None if crate::composed::is_served(&argv[0]) => (
            crate::CANNOT_TELL,
            format!(
                "cannot tell: {} is a composed verb, which the memory door does not serve",
                argv[0]
            ),
        ),
        None => (
            crate::CANNOT_TELL,
            format!("cannot tell: {} is not served by the memory door", argv[0]),
        ),
    };
    Answer::out(code, out)
}

/// The audit index `dwell` reads, filled here as the served process's sweep thread fills it.
fn warm_dwell<B: Backend>(
    store: &Store<B>,
    argv: &[String],
    clock: &dyn Clock,
) -> Result<(), String> {
    let window = crate::flag(argv, "--window")
        .and_then(|w| w.parse().ok())
        .unwrap_or(21_600);
    store
        .prime_dwell(
            || crate::control::served::epoch(clock),
            window,
            crate::control::dwell::WARM_SCANNED,
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(sock: &Path, argv: &[&str], task: Option<&str>) -> Result<String, String> {
        runtime::socket::lc_call_as(sock, argv, task, Duration::from_secs(5))
            .map_err(|e| e.to_string())
    }

    #[test_id(ti9ktuu)]
    #[test]
    fn a_read_made_for_a_task_is_recorded_under_it_and_one_made_for_none_is_not() {
        let dir = testkit::TempDir::new("memory-door");
        let sock = dir.path().join("lc.sock");
        let door = MemoryDoor::serve(&sock).unwrap();
        call(&sock, &["list", "--live"], None).unwrap();
        assert_eq!(
            door.task_reads().unwrap(),
            BTreeMap::new(),
            "a call that names no task records nothing"
        );
        call(&sock, &["list", "--live"], Some("t")).unwrap();
        let read = door.task_reads().unwrap();
        assert!(read["t"].contains(&"lifecycle/".to_string()), "{read:?}");
    }

    #[test_id(tjjah7g)]
    #[test]
    fn a_composed_verb_the_store_does_not_serve_answers_cannot_tell_and_names_the_door() {
        let dir = testkit::TempDir::new("memory-door-composed");
        let sock = dir.path().join("lc.sock");
        let _door = MemoryDoor::serve(&sock).unwrap();
        let said = call(&sock, &["content", "list"], Some("t")).unwrap_err();
        assert!(said.contains("composed verb"), "{said}");
    }

    #[test_id(taannzc)]
    #[test]
    fn a_planning_write_made_for_a_task_records_the_watermark_prefix_under_it_and_a_supersede_runs_on_the_store(
    ) {
        let dir = testkit::TempDir::new("memory-door-planning");
        let sock = dir.path().join("lc.sock");
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[("SPIRA_LC_SOCKET", sock.to_str().unwrap())],
        );
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
        let door = MemoryDoor::serve(&sock).unwrap();
        call(
            &sock,
            &["create-bead", "sp-a", "--repo", "spira", "--ready"],
            None,
        )
        .unwrap();
        call(
            &sock,
            &["create-bead", "sp-b", "--repo", "spira", "--ready"],
            None,
        )
        .unwrap();
        call(&sock, &["supersede", "sp-a", "sp-b", "t"], Some("t")).unwrap();
        assert_eq!(
            door.task_reads().unwrap(),
            BTreeMap::new(),
            "a lifecycle write records no planning read"
        );
        call(&sock, &["bd-note", "sp-a", "n"], Some("t")).unwrap();
        assert_eq!(door.task_reads().unwrap()["t"], ["planning/"]);
    }

    #[test_id(tojao5r)]
    #[test]
    fn a_runtime_socket_read_inside_a_task_scope_is_recorded_under_the_task_and_outside_one_is_not()
    {
        let dir = testkit::TempDir::new("memory-door-scope");
        let sock = dir.path().join("lc.sock");
        let door = MemoryDoor::serve(&sock).unwrap();
        let within = || {
            runtime::socket::lc_call_within(&sock, &["list", "--live"], Duration::from_secs(5))
                .unwrap()
        };
        runtime::socket::lc_call(&sock, &["list", "--live"]).unwrap();
        within();
        assert_eq!(
            door.task_reads().unwrap(),
            BTreeMap::new(),
            "reads made outside any task scope record nothing"
        );
        spira_store::lc_call::as_task("t", || {
            runtime::socket::lc_call(&sock, &["list", "--live"]).unwrap()
        });
        assert!(
            door.task_reads().unwrap()["t"].contains(&"lifecycle/".to_string()),
            "lc_call"
        );
        spira_store::lc_call::as_task("u", within);
        assert!(
            door.task_reads().unwrap()["u"].contains(&"lifecycle/".to_string()),
            "lc_call_within"
        );
    }

    #[test_id(txvf16m)]
    #[test]
    fn a_fact_added_through_the_door_is_read_back_by_the_door() {
        let dir = testkit::TempDir::new("memory-door-fact");
        let sock = dir.path().join("lc.sock");
        let _door = MemoryDoor::serve(&sock).unwrap();
        call(
            &sock,
            &[
                "fact",
                "add",
                "sp-a",
                "--kind",
                "reclaimed",
                "--actor",
                "harness",
                "--cause",
                "stale-lease",
            ],
            Some("t"),
        )
        .unwrap();
        let listed = call(&sock, &["fact", "list", "--ids", "sp-a"], None).unwrap();
        assert!(
            listed.contains("reclaimed") && listed.contains("stale-lease"),
            "{listed}"
        );
    }

    #[test_id(tq7v3nd)]
    #[test]
    fn effects_loaded_by_a_journal_turn_are_the_open_effects_the_door_answers() {
        let dir = testkit::TempDir::new("memory-door-journal");
        let sock = dir.path().join("lc.sock");
        let _door = MemoryDoor::serve(&sock).unwrap();
        let turn = r#"{"effects":[{"task":"t","ekey":"k","request_id":"r1","stream":"s","spec":{"name":"unit.start","input":"{}","deadline_ms":5,"key":"k"},"requested_at":1,"deadline_at":6}]}"#;
        call(&sock, &["journal", "turn", turn], None).unwrap();
        let open = call(&sock, &["journal", "open-effects"], None).unwrap();
        assert!(open.contains(r#""request_id":"r1""#), "{open}");
    }
}
