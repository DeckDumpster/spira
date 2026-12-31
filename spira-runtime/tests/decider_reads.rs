//! A task whose declared facts read the store reads only under the prefixes its row declares.
//! Every row of the composed table that declares a store fact runs, behind the in-process view
//! the service keeps and with its store calls carried out, against a served store holding the
//! records a read can join, and each prefix the store recorded for it is judged by the wake
//! audit's own rule against the row's reads.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts};
use runtime::facts::FactSource;
use runtime::host::EffectRunner;
use runtime::pools::EffectClass;
use runtime::ports::VirtualClock;
use runtime::taskrig::TaskRig;
use runtime::units::ScriptedUnits;
use runtime::EffectSpec;
use runtime_host::facts::{StoreFacts, FETCH_BOUND, STORE_CALL};
use runtime_watchers::checks::wake_audit;
use spira_runtime::{tasks, Effects};
use spira_store::lc_call::LcClient;
use testkit::lc_store::LcStore;

use spira_test_id::test_id;

#[path = "support/settings.rs"]
mod settings;

/// Kinds a task reads only from the store itself: the in-process view holds lifecycle and readiness.
const SEEDED_PREFIXES: [&str; 3] = ["deliveries/", "locks/lifecycle/", "planning/"];
/// The bead a seeded scoped stop waits on, so `watch.mend.observe` reads its history.
const STOPPED_ON: &str = "sp-seed-claimed";
/// Long enough after the seeded rounds were cut that `requeue-orphans` judges each never begun.
const AFTER_A_ROUND_IS_STALE_SECS: u64 = 3_600;
/// Past the grace and backstop `settings_over` gives every row, so a row that raises has raised.
const PAST_EVERY_GRACE_MS: u64 = 3_600_000;
/// Verbs the test store cannot answer: they read the content store, or a tally the store's age fills.
const REFUSABLE_VERBS: [&str; 3] = ["content", "plan", "ops-refusals"];
/// Verbs whose answer reads no key: some never do, the rest not until the store holds a row
/// of their kind.
const KEYLESS_VERBS: [&str; 8] = [
    "work-request",
    "event-seq",
    "mend-watch",
    "journal",
    "rc",
    "audits",
    "ship-status",
    "writer-grants",
];

/// The prefixes each task read, as the store recorded them.
fn read_by_task(store: &LcStore) -> BTreeMap<String, Vec<String>> {
    serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json")
}

fn event(store: &LcStore, id: &str, expect: &str, version: u32, kind: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        expect,
        "--version",
        &version.to_string(),
        "--actor",
        "t",
        "--kind",
        kind,
    ]);
}

/// Live items with a kept session, a delivered member of an open round, a WORKING item, and READY
/// work blocked on it, carried by it, and claimable; returns the ids a carry names, the WORKING
/// item among them so a read of states by id reaches its claim lock.
fn seed(store: &LcStore) -> Vec<String> {
    store.claimed("sp-seed-claimed", 1);
    store.ok(&[
        "create-bead",
        "sp-seed-member",
        "--repo",
        "spira",
        "--ready",
    ]);
    let tip = "1".repeat(40);
    event(
        store,
        "sp-seed-member",
        "READY",
        0,
        r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800}}"#,
    );
    event(
        store,
        "sp-seed-member",
        "WORKING",
        1,
        &format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#),
    );
    store.ok(&[
        "cut",
        "b-seed",
        "--repo",
        "spira",
        "--head",
        "h",
        "--base",
        "b",
        "--members",
        &format!("sp-seed-member:{tip}"),
        "--actor",
        "t",
    ]);
    store.ok(&[
        "create-bead",
        "sp-seed-working",
        "--repo",
        "spira",
        "--ready",
    ]);
    event(
        store,
        "sp-seed-working",
        "READY",
        0,
        r#"{"Claim":{"holder":"dwarf-2","lease_until":4102444800,"persona":"builder"}}"#,
    );
    for (id, blocker) in [
        ("sp-seed-blocked", Some("sp-seed-working")),
        ("sp-seed-carried", None),
        ("sp-seed-free", None),
    ] {
        store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
        let mut inputs = vec!["set-claim-inputs", id, "--label", "spira"];
        inputs.extend(blocker.iter().flat_map(|b| ["--block", *b]));
        store.ok(&inputs);
    }
    for id in ["sp-seed-stays", "sp-seed-ejected"] {
        store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
        event(
            store,
            id,
            "READY",
            0,
            r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800}}"#,
        );
        event(
            store,
            id,
            "WORKING",
            1,
            &format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#),
        );
    }
    store.ok(&[
        "cut",
        "b-seed-ejected",
        "--repo",
        "spira",
        "--head",
        "h",
        "--base",
        "b",
        "--members",
        &format!("sp-seed-stays:{tip},sp-seed-ejected:{tip}"),
        "--actor",
        "t",
    ]);
    store.ok(&[
        "eject-member",
        "b-seed-ejected",
        "--bead-id",
        "sp-seed-ejected",
        "--expect",
        "OPEN",
        "--version",
        "2",
        "--actor",
        "t",
        "--reason",
        "r",
    ]);
    let shown: serde_json::Value =
        serde_json::from_str(&store.ok(&["show", "sp-seed-ejected"])).expect("show is json");
    let at: u32 = shown["bead"]["version"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .expect("a version");
    event(
        store,
        "sp-seed-ejected",
        "SUBMITTED",
        at,
        &format!(r#"{{"Reopened":{{"tip":"{tip}","cause":"t","bars_tip":false}}}}"#),
    );
    event(
        store,
        "sp-seed-ejected",
        "REWORK",
        at + 1,
        r#"{"Claim":{"holder":"dwarf-3","lease_until":4102444800,"persona":"builder"}}"#,
    );
    store.ok(&["set-carrier", "sp-seed-carried", "--by", "sp-seed-working"]);
    orphan(store, &tip);
    vec![
        "sp-seed-claimed".into(),
        "sp-seed-member".into(),
        "sp-seed-working".into(),
    ]
}

/// A member left IN_DELIVERY by a round that ended outside the cascade: no unfinished round
/// names it, so `requeue-orphans` reads its delivery.
fn orphan(store: &LcStore, tip: &str) {
    let id = "sp-seed-orphan";
    store.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    event(
        store,
        id,
        "READY",
        0,
        r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800}}"#,
    );
    event(
        store,
        id,
        "WORKING",
        1,
        &format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#),
    );
    store.ok(&[
        "cut",
        "b-seed-orphan",
        "--repo",
        "spira",
        "--head",
        "h",
        "--base",
        "b",
        "--members",
        &format!("{id}:{tip}"),
        "--actor",
        "t",
    ]);
    store.ok(&[
        "event",
        "batch",
        "b-seed-orphan",
        "--expect",
        "OPEN",
        "--version",
        "1",
        "--actor",
        "t",
        "--kind",
        r#"{"Abandon":{"reason":"r","uncharged":false}}"#,
    ]);
}

/// One read the scheduler made for a task, and what the store answered.
#[derive(Clone, Debug)]
struct Made {
    fact: String,
    verb: String,
    /// The in-process view answered it, so it never reached the store.
    held: bool,
    /// The store refuses it to `spira-runtime` whatever it holds: it reads every bead ever filed.
    whole_history: bool,
    answer: Result<(), String>,
}

/// The store's facts, with each read recorded, and an id the task's carry would name replaced by
/// one the store holds.
struct Recording {
    inner: StoreFacts,
    declared: Vec<Ask>,
    ids: Vec<String>,
    made: Mutex<Vec<Made>>,
}

impl Recording {
    fn named(&self, fact: &str, argv: &[Arg]) -> Vec<Arg> {
        let Some(Ask::Read { argv: declared, .. }) = self
            .declared
            .iter()
            .find(|a| matches!(a, Ask::Read { fact: f, .. } if f == fact))
        else {
            return argv.to_vec();
        };
        argv.iter()
            .enumerate()
            .map(
                |(i, a)| match (&declared[i], i.checked_sub(1).map(|p| &declared[p])) {
                    (Arg::Carried { .. }, Some(Arg::Text(before)))
                        if before == "--ids" || declared[0] == Arg::text("history") =>
                    {
                        Arg::text(&self.ids.join(","))
                    }
                    (Arg::Carried { .. }, None) if declared[0] == Arg::text("history") => {
                        Arg::text(&self.ids[0])
                    }
                    _ => a.clone(),
                },
            )
            .collect()
    }
}

impl FactSource for Recording {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        let mut out = Facts::default();
        for ask in asks {
            let (fact, argv, one) = match ask {
                Ask::LiveLifecycle => (
                    "live".to_string(),
                    vec![Arg::text("list"), Arg::text("--live")],
                    ask.clone(),
                ),
                Ask::Read { fact, argv } => {
                    let mut argv = self.named(fact, argv);
                    let mut none = false;
                    for a in argv.iter_mut() {
                        if let Arg::Ids(picks) = a {
                            let ids = decider::ids_of(picks, &out.reads);
                            none |= ids.is_empty();
                            *a = Arg::text(&ids.join(","));
                        }
                    }
                    if none {
                        out.reads.insert(fact.clone(), "[]".into());
                        self.made.lock().unwrap().push(Made {
                            fact: fact.clone(),
                            verb: "list".into(),
                            held: true,
                            whole_history: false,
                            answer: Ok(()),
                        });
                        continue;
                    }
                    (
                        fact.clone(),
                        argv.clone(),
                        Ask::Read {
                            fact: fact.clone(),
                            argv,
                        },
                    )
                }
                _ => continue,
            };
            let resolved: Option<Vec<&str>> = argv
                .iter()
                .map(|a| match a {
                    Arg::Text(t) => Some(t.as_str()),
                    Arg::Carried { .. } | Arg::Ids(_) => None,
                })
                .collect();
            let verb = resolved
                .as_ref()
                .and_then(|r| r.first())
                .map_or(String::new(), |v| v.to_string());
            let held = resolved
                .as_ref()
                .is_some_and(|r| store_view::held_read(r).is_some());
            let whole_history = resolved
                .as_ref()
                .is_some_and(|r| spira_store::lc_call::reads_whole_history(r));
            let got = self.inner.fetch(task, std::slice::from_ref(&one));
            self.made.lock().unwrap().push(Made {
                fact,
                verb,
                held,
                whole_history,
                answer: got.as_ref().map(|_| ()).map_err(Clone::clone),
            });
            if let Ok(f) = got {
                out.live.extend(f.live);
                out.reads.extend(f.reads);
            }
        }
        Ok(out)
    }
}

/// Whether the service runs `effect` on the store in its own process, where a read it makes is
/// the task's; a hosted program's reads carry no task.
fn runs_on_the_store(effects: &Effects, effect: &str) -> bool {
    effects.class(&EffectSpec::keyed(effect, "", "", 0)) == EffectClass::Store
        && tasks::COMPOSITION.routes().contains_key(effect)
}

/// Waits until the in-process view holds every section the store holds, woken by the view's
/// own report of the revision it reached. The rig's clock reaches a row's next publish before the
/// watch reports the last one, which the service's clock does not.
fn view_holds_the_sections(client: &LcClient, views: &runtime_host::store::Store) {
    let printed = spira_store::lc_call::as_task("", || client.answer(&["section", "snapshot"]))
        .expect("the store answers its sections");
    let snapshot: serde_json::Value = serde_json::from_str(&printed).expect("sections are json");
    let Some(written) = snapshot["sections"]
        .as_array()
        .expect("the snapshot lists sections")
        .iter()
        .map(|s| {
            s["section"]["metadata"]["resourceVersion"]
                .as_str()
                .and_then(|r| r.parse::<u64>().ok())
                .expect("a held section has a revision")
        })
        .max()
    else {
        return;
    };
    views
        .wait_for(written, FETCH_BOUND)
        .expect("the view reaches the store's sections");
}

/// What the check finds wrong with the tasks it ran, one line each naming the task and the read.
fn findings(
    covered: &[(String, Vec<Ask>)],
    made: &BTreeMap<String, Vec<Made>>,
    read: &BTreeMap<String, Vec<String>>,
    declared: impl Fn(&str) -> Option<Vec<&'static str>>,
) -> Vec<String> {
    let mut out = vec![];
    for (task, asks) in covered {
        let tried = made.get(task).cloned().unwrap_or_default();
        for ask in asks {
            let fact = match ask {
                Ask::LiveLifecycle => "live",
                Ask::Read { fact, .. } => fact,
                _ => continue,
            };
            if !tried.iter().any(|m| m.fact == fact) {
                out.push(format!("{task}: declared read {fact} was never made"));
            }
        }
        for m in &tried {
            if let Err(why) = &m.answer {
                if m.whole_history || !REFUSABLE_VERBS.contains(&m.verb.as_str()) {
                    out.push(format!("{task}: read {} was refused: {why}", m.fact));
                }
            }
        }
        let keyed = tried.iter().any(|m| {
            m.answer.is_ok()
                && !m.held
                && !REFUSABLE_VERBS.contains(&m.verb.as_str())
                && !KEYLESS_VERBS.contains(&m.verb.as_str())
        });
        if keyed && !read.contains_key(task) {
            out.push(format!("{task}: the store recorded no read"));
        }
    }
    out.extend(
        wake_audit::undeclared(read, declared)
            .into_iter()
            .map(|u| format!("{} {}", u.task, u.prefix)),
    );
    out
}

#[test_id(tm688r1)]
#[test]
fn every_store_read_a_task_declares_falls_under_a_prefix_its_row_declares() {
    let mut store = LcStore::serving("decider-reads");
    let ids = seed(&store);
    store.serve_again_at(spira_config::vtime::wall_epoch() + AFTER_A_ROUND_IS_STALE_SECS);
    let view: serde_json::Value =
        serde_json::from_str(&store.ok(&["claimable"])).expect("the claim view is json");
    let verdicts: BTreeMap<&str, &str> = view["beads"]
        .as_array()
        .expect("the claim view lists beads")
        .iter()
        .filter_map(|b| Some((b["bead_id"].as_str()?, b["verdict"].as_str()?)))
        .collect();
    for (id, verdict) in [
        ("sp-seed-blocked", "blocked"),
        ("sp-seed-carried", "carried"),
        ("sp-seed-free", "claimable"),
    ] {
        assert_eq!(verdicts.get(id), Some(&verdict), "{view}");
    }
    let run = testkit::TempDir::new("decider-reads-run");
    let config = testkit::TempDir::new("decider-reads-config");
    let toml = spira_config::process::fixture_toml(
        config.path(),
        &[
            ("SPIRA_RUN", &run.path().to_string_lossy()),
            ("SPIRA_LC_SOCKET", &store.socket().to_string_lossy()),
        ],
    );
    spira_config::scoped_stop::put_repo(
        run.path(),
        &spira_config::scoped_stop::RepoStop {
            repo: "decider-reads".into(),
            lanes: vec![],
            owner: "t".into(),
            reason: "the check holds a stop whose release names a bead".into(),
            until: format!("bead:{STOPPED_ON}=DONE"),
            since: 1,
        },
    )
    .expect("the stop is put");
    let release = testkit::TempDir::new("decider-reads-release");
    std::fs::create_dir(release.path().join("bin")).expect("the release has a bin");
    std::os::unix::fs::symlink(
        testkit::bin_exe("spira-lc"),
        release.path().join("bin/spira-lc"),
    )
    .expect("the release ships spira-lc");
    let _env = testkit::env(&[
        (spira_config::process::TOML_ENV, toml.to_str()),
        ("SPIRA_HOME", spira_config::process::fixture_home().to_str()),
        ("SPIRA_RELEASE", release.path().to_str()),
        ("SPIRA_LC_BIN", None),
    ]);
    let settings = settings::settings_over(&store, run.path());
    let effects = Arc::new(Effects {
        world: settings.world.clone(),
        units: Some(Arc::new(ScriptedUnits::new(Arc::new(VirtualClock::new(0))))),
        ..Effects::default()
    });
    let views = Arc::new(
        runtime_host::store::run(
            store_view::Projection::new(
                LcClient::socket(store.socket()),
                std::time::Duration::from_secs(3600),
                Arc::new(std::time::Instant::now),
            )
            .with_prefixes(&tasks::COMPOSITION.watched_prefixes(&settings)),
        )
        .expect("the store views install"),
    );
    let carried = Arc::new(Mutex::new(BTreeMap::new()));
    let mut covered = vec![];
    let mut made = BTreeMap::new();
    for row in tasks::all() {
        if matches!(row.reads, task_kernel::Reads::Undeclarable(_)) {
            continue;
        }
        let reg = (row.build)(&settings);
        let asks: Vec<Ask> = reg
            .facts
            .iter()
            .filter(|a| matches!(a, Ask::LiveLifecycle | Ask::Read { .. }))
            .cloned()
            .collect();
        if asks.is_empty() {
            continue;
        }
        let source = Arc::new(Recording {
            inner: StoreFacts {
                lc_socket: store.socket().to_path_buf(),
                bound: FETCH_BOUND,
            },
            declared: asks.clone(),
            ids: ids.clone(),
            made: Mutex::new(vec![]),
        });
        let (_, stream, tick) = (row.boot)();
        let task = row.name;
        let mut rig = TaskRig::new(1, reg)
            .expect("the row boots")
            .with_facts(source.clone());
        for name in row
            .effects
            .iter()
            .copied()
            .filter(|e| runs_on_the_store(&effects, e))
        {
            let (effects, carried) = (effects.clone(), carried.clone());
            let client = LcClient::socket(store.socket());
            let views = views.clone();
            rig = rig.double(name, move |input| {
                let ran = effects.run_for_task(task, "", &EffectSpec::keyed(name, "", input, 0));
                view_holds_the_sections(&client, &views);
                carried
                    .lock()
                    .unwrap()
                    .insert((task, name), ran.as_ref().err().cloned());
                ran
            });
        }
        if task == deciders::watch_mend::NAME {
            let standing = deciders::watch_mend::Standings {
                stops: vec![deciders::watch_mend::Standing {
                    repo: "decider-reads".into(),
                    bead: STOPPED_ON.into(),
                    state: "DONE".into(),
                    since: 1,
                    unreadable: None,
                }],
            };
            let body = serde_json::to_string(&standing).expect("the stops are json");
            rig = rig.double(deciders::watch_mend::OBSERVE, move |_| Ok(body.clone()));
        }
        spira_config::process::with_fresh(|| {
            rig.tick(stream, tick).expect("the tick runs");
            rig.advance(PAST_EVERY_GRACE_MS).expect("the row runs on");
        })
        .expect("the check's config resolves");
        made.insert(row.name.to_string(), source.made.lock().unwrap().clone());
        covered.push((row.name.to_string(), asks));
    }
    assert!(
        made.values().flatten().any(|m| m.held),
        "the in-process view answered no read, so the store saw reads the service never sends it"
    );
    let carried = carried.lock().unwrap().clone();
    assert_eq!(
        carried.get(&("fleet", STORE_CALL)),
        Some(&None),
        "fleet raises its unread live count past the grace, so the check carried out a store call"
    );
    let failed: Vec<&str> = carried
        .iter()
        .filter(|(_, why)| why.is_some())
        .map(|((_, effect), _)| *effect)
        .collect();
    assert!(
        failed.is_empty(),
        "each store effect the check carried out succeeded, but these failed: {carried:?}"
    );
    let read = read_by_task(&store);
    for (task, prefix) in [
        ("asks", "locks/lifecycle/"),
        ("lc-orphans", "deliveries/"),
        ("lc-orphans", "locks/lifecycle/"),
        ("lc-orphans", "locks/round/"),
    ] {
        assert!(
            read.get(task)
                .is_some_and(|p| p.iter().any(|p| p.starts_with(prefix))),
            "the store recorded no {prefix} read under {task}, so the seed did not drive it: {read:?}"
        );
    }
    assert!(
        read.get("watch.mend")
            .is_some_and(|p| p.iter().any(|p| p.starts_with("history/"))),
        "watch.mend reads the history of the bead its stop waits on: {read:?}"
    );
    let seen: BTreeSet<&str> = read
        .values()
        .flatten()
        .filter_map(|p| SEEDED_PREFIXES.iter().find(|s| p.starts_with(**s)).copied())
        .collect();
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        SEEDED_PREFIXES,
        "the store recorded each seeded kind as read, or its rows were not joined: {read:?}"
    );
    let declared = |task: &str| {
        tasks::all()
            .find(|t| t.name == task)
            .filter(|t| !matches!(t.reads, task_kernel::Reads::Undeclarable(_)))
            .map(|t| t.reads.declared())
    };
    let found = findings(&covered, &made, &read, declared);
    assert_eq!(
        found,
        Vec::<String>::new(),
        "(task prefix) read and not declared by the row"
    );
}

#[test_id(t6k2pqa)]
#[test]
fn publish_wakes_on_batches_lifecycle_planning_and_readiness_and_looks_at_deliveries() {
    let _env = testkit::env_read();
    let row = tasks::all()
        .find(|t| t.name == "publish")
        .expect("publish is a row");
    assert_eq!(
        row.reads.prefixes(),
        ["batches/", "lifecycle/", "planning/", "readiness/"]
    );
    assert!(
        row.reads.looks().contains(&"deliveries/"),
        "{:?}",
        row.reads
    );
}

#[test_id(t3m9xwd)]
#[test]
fn the_check_names_a_planted_unmade_refused_unrecorded_and_undeclared_read() {
    let _env = testkit::env_read();
    let live = Ask::LiveLifecycle;
    let covered = vec![
        ("never".to_string(), vec![live.clone()]),
        ("refused".to_string(), vec![live.clone()]),
        ("silent".to_string(), vec![live.clone()]),
        ("bare".to_string(), vec![live.clone()]),
        ("content-only".to_string(), vec![live.clone()]),
        ("held".to_string(), vec![live.clone()]),
        ("keyless".to_string(), vec![live.clone()]),
        ("whole".to_string(), vec![live.clone()]),
    ];
    let made_one = |verb: &str, held: bool, answer: Result<(), String>| {
        vec![Made {
            fact: "live".into(),
            verb: verb.into(),
            held,
            whole_history: false,
            answer,
        }]
    };
    let made = BTreeMap::from([
        (
            "refused".to_string(),
            made_one("list", false, Err("no".into())),
        ),
        ("silent".to_string(), made_one("list", false, Ok(()))),
        ("bare".to_string(), made_one("list", false, Ok(()))),
        (
            "content-only".to_string(),
            made_one("content", false, Err("no store".into())),
        ),
        ("held".to_string(), made_one("list", true, Ok(()))),
        ("keyless".to_string(), made_one("rc", false, Ok(()))),
        (
            "whole".to_string(),
            vec![Made {
                whole_history: true,
                ..made_one("content", false, Err("refused".into())).remove(0)
            }],
        ),
    ]);
    let read = BTreeMap::from([
        ("refused".to_string(), vec!["lifecycle/".to_string()]),
        ("bare".to_string(), vec!["planning/".to_string()]),
    ]);
    let found = findings(&covered, &made, &read, |t| {
        (t == "bare" || t == "refused").then(Vec::new)
    });
    assert_eq!(
        found,
        [
            "never: declared read live was never made",
            "refused: read live was refused: no",
            "silent: the store recorded no read",
            "whole: read live was refused: refused",
            "bare planning/",
            "refused lifecycle/",
        ]
    );
}

/// The revision the store holds now, as a view read afresh from it reports.
fn store_rev(store: &LcStore) -> u64 {
    let fresh = store_view::Projection::new(
        LcClient::socket(store.socket()),
        std::time::Duration::from_secs(3600),
        Arc::new(std::time::Instant::now),
    );
    fresh.load().expect("the store loads");
    fresh.loaded_rev().expect("a loaded view holds a revision")
}

fn watched(store: &LcStore) -> runtime_host::store::Store {
    let views = store_view::Projection::new(
        LcClient::socket(store.socket()),
        std::time::Duration::from_secs(3600),
        Arc::new(std::time::Instant::now),
    );
    runtime_host::store::Store::watch(Arc::new(views)).expect("the watch starts")
}

#[test_id(tkf608w)]
#[test]
fn a_wait_begun_before_the_write_ends_when_the_views_watch_reports_it() {
    let _env = testkit::env_read();
    let store = LcStore::serving("decider-reads-wait");
    let views = Arc::new(watched(&store));
    views
        .wait_for(store_rev(&store), FETCH_BOUND)
        .expect("the view loads what the store holds");
    let wanted = store_rev(&store) + 1;
    let (began, begun) = std::sync::mpsc::channel();
    let waiter = {
        let views = views.clone();
        std::thread::spawn(move || {
            began.send(()).expect("the writer listens");
            views.wait_for(wanted, FETCH_BOUND)
        })
    };
    begun.recv().expect("the waiter begins");
    store.ok(&[
        "create-bead",
        "sp-wait-written",
        "--repo",
        "spira",
        "--ready",
    ]);
    assert_eq!(waiter.join().expect("the waiter ends"), Ok(()));
}

#[test_id(tt9hrd8)]
#[test]
fn a_wait_for_a_revision_the_view_already_holds_returns_without_another_report() {
    let _env = testkit::env_read();
    let store = LcStore::serving("decider-reads-held");
    let views = watched(&store);
    let held = store_rev(&store);
    views
        .wait_for(held, FETCH_BOUND)
        .expect("the view loads what the store holds");
    assert_eq!(views.wait_for(held, std::time::Duration::ZERO), Ok(()));
}

#[test_id(t8mivla)]
#[test]
fn a_wait_for_a_revision_the_view_never_reaches_fails_naming_the_held_and_the_wanted() {
    let _env = testkit::env_read();
    let store = LcStore::serving("decider-reads-never");
    let views = watched(&store);
    let held = store_rev(&store);
    views
        .wait_for(held, FETCH_BOUND)
        .expect("the view loads what the store holds");
    let wanted = held + 1000;
    let failed = views
        .wait_for(wanted, std::time::Duration::from_millis(50))
        .expect_err("no write moves the view that far");
    assert!(
        failed.contains(&format!("revision Some({held}), not {wanted}")),
        "{failed}"
    );
}
