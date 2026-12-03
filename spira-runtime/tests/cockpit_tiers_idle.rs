//! The cockpit tiers' store reads are answered by the watched views until a change ends them: a
//! scheduler's tiers against a counting store socket, with a projection installed on it. The
//! watch is polled by hand, so a change is applied before the next observe. One test in one
//! file: the projection installs once per process, and the rig edits the environment.

#[macro_use]
extern crate spira_test_id;

use spira_runtime::tasks::g::cockpit_tier_5s as t5;
use spira_runtime::tasks::g::cockpit_tier_600s as t600;
use spira_runtime::tasks::g::cockpit_tier_60s as t60;
use std::collections::{BTreeMap, VecDeque};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use runtime::event::EffectSpec;
use runtime::ports::cpu_charge::{charging, Charge};
use runtime::ports::{read_calls_since, thread_read_calls};
use std::os::unix::fs::MetadataExt;
use serde_json::{json, Value};
use spira_runtime::tasks::g::cockpit::{self, Carry, Snapshot, WRITE_KEY};
use spira_runtime::world::World;
use spira_runtime::Effects;
use spira_store::lc_call::LcClient;
use store_view::Projection;

#[derive(Default)]
struct Store {
    /// Every request but the watch and the views' own load.
    asked: Vec<String>,
    asks: Vec<Value>,
    /// Content items beyond [`content`]'s, as the store holds them.
    items: Vec<Value>,
    /// Beads the lifecycle store holds LANDED beyond [`rows`]'s, each since the given time.
    landed: Vec<(String, u64)>,
    /// The creation times of the filed items `plan inflow` answers over.
    filed: Vec<(String, u64)>,
    watches: VecDeque<String>,
}

impl Store {
    fn answer(&mut self, argv: &[String]) -> String {
        let word = |n: usize| argv.get(n).map(String::as_str).unwrap_or_default();
        match word(0) {
            "watch" => return self.watches.pop_front().unwrap_or_else(|| json!({ "progress_rev": 5 }).to_string()),
            "rc" => return json!({ "ok": { "items": [], "list_rev": 5 } }).to_string(),
            _ => self.asked.push(argv.join(" ")),
        }
        match (word(0), word(1)) {
            ("list", _) if !argv.iter().any(|a| a == "--batches") => rows(argv, &self.landed),
            ("content", "list" | "show") => content(&self.items),
            ("content", "memories") => "{}".to_string(),
            ("content", "gate") => "[]".to_string(),
            ("plan", "inflow") => inflow(&self.filed),
            ("list-asks", _) => Value::Array(self.asks.clone()).to_string(),
            ("claimable", _) => json!({ "rev": 5, "cannot_tell": 0, "beads": [] }).to_string(),
            ("section", "snapshot") => json!({ "sections": [], "intents": [], "knobs": {}, "pass": null, "list_rev": 5 }).to_string(),
            ("plan", "repo-labels") => json!({ "watermark": 1, "unmapped": 0, "absent": 0 }).to_string(),
            ("plan", _) => json!({ "watermark": 1, "items": [], "edges": [] }).to_string(),
            ("condition", _) => json!({ "conditions": [] }).to_string(),
            _ => "[]".to_string(),
        }
    }
}

struct Rig {
    _dir: testkit::TempDir,
    env: Option<testkit::EnvGuard>,
    /// The environment `env` holds.
    edits: Vec<(&'static str, Option<String>)>,
    store: Arc<Mutex<Store>>,
    views: Arc<Projection>,
    pub run: PathBuf,
    fx: Effects,
}

fn rig(name: &str) -> Rig {
    let dir = testkit::TempDir::new(name);
    let (run, mail) = (dir.join("run"), dir.join("mail"));
    for d in [&run, &mail.join("concierge/new"), &dir.join("spira")] {
        std::fs::create_dir_all(d).unwrap();
    }
    // The configured client names the release's `spira-lc` even on the socket route; none is run.
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::os::unix::fs::symlink(std::env::current_exe().unwrap(), dir.join("bin/spira-lc")).unwrap();
    // Run, unlike `spira-lc`: the unit manifest has no seam for the watcher names but the
    // release's `watchd`, and without them `SP_UNIT_DRIFT` is `?` whatever directory it reads.
    testkit::write_exe(dir.join("bin/watchd"), "#!/bin/sh\n");
    // What the probes read outside the run directory. The checkout, the wiki and prod hold no `.git`
    // until a later phase runs git in them.
    let (checkout, home_dir) = (dir.join("checkout"), dir.join("home"));
    let (wiki, projects, prod) = (dir.join("wiki"), dir.join("projects"), dir.join("prod/spira"));
    for d in [&checkout, &home_dir.join(".config/systemd/user"), &wiki, &projects, &prod] {
        std::fs::create_dir_all(d).unwrap();
    }
    let socket = dir.join("lc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let store = Arc::new(Mutex::new(Store::default()));
    let served = store.clone();
    std::thread::spawn(move || runtime::socket::answer(&listener, &|argv| Ok(served.lock().unwrap().answer(argv))));

    let map = spira_config::process::fixture_repo_map(dir.path(), &["spira"]);
    let text = |p: &std::path::Path| p.display().to_string();
    // The status files are touched once per 60 s tier interval: an hour keeps that touch out of
    // the idle passes however slow the box.
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[("SPIRA_RUN", &text(&run)), ("SPIRA_REPO_MAP", &text(&map)), ("SPIRA_HOME_REPO", "spira"), ("SPIRA_WORKSPACES", &text(dir.path())), ("SPIRA_LC_SOCKET", &text(&socket)), ("SPIRA_CTRL", &text(&dir.join("ctrl.json"))), ("SPIRA_MAIL", &text(&mail)), ("SPIRA_WIKI", &text(&wiki)), ("SPIRA_TOKEN_PROJECTS", &text(&projects)), ("SPIRA_PROD", &text(&prod)), ("SPIRA_LOCAL_UNITS", &text(&dir.join("local-units.toml"))), ("SPIRA_VICTORIALOGS_URL", ""), ("SPIRA_TOKEN_WINDOW_H", "5"), ("SPIRA_RUNTIME_COCKPIT_TIER_60S_SECS", "3600")],
    );
    let home = spira_config::process::fixture_home();
    let set = |v: &std::path::Path| Some(text(v));
    let account = dir.path().join("accounts/acct-a");
    let personas = dir.path().join("personas.toml");
    std::fs::write(&personas, format!("[persona.builder]\nclaude_config_dir = [{:?}]\n", account)).unwrap();
    let spec = Some(format!("{}:{}", toml.display(), personas.display()));
    let edits = vec![("SPIRA_TOML", spec), ("SPIRA_HOME", set(&home)), ("SPIRA_RUN", set(&run)), ("SPIRA_RELEASE", set(dir.path())), ("SPIRA_LC_BIN", None), ("SPIRA_REPO_MAP", None), ("SPIRA_HOME_REPO", None), ("SPIRA_BDJSON_FIXTURE", None), ("SPIRA_NOW", None), ("SPIRA_REPO", set(&checkout)), ("HOME", set(&home_dir))];
    let env = Some(hold(&edits));

    let frozen = Instant::now();
    let views = Projection::new(LcClient::socket(&socket), Duration::from_secs(600), Arc::new(move || frozen)).with_prefixes(&spira_runtime::tasks::watched_prefixes());
    let views = Arc::new(views);
    assert!(Arc::ptr_eq(&store_view::install(views.clone()), &views), "the first install stands");
    views.load().unwrap();

    let units = Arc::new(runtime::units::ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0))));
    let state = dir.join("vm");
    std::fs::create_dir_all(&state).unwrap();
    let pool = round_vm::pool::Pool { state_dir: state, retry_interval: Duration::ZERO, max_retries: 1, wait_poll: Duration::from_millis(10), acquire_deadline: Duration::ZERO };
    let world = World { run_dir: run.clone(), lc_socket: socket, cockpit_view_dir: dir.join("runtime/spira-cockpit"), ctx_status_dir: dir.join("runtime/ctx"), ..World::default() };
    let fx = Effects { world, units: Some(units), vm_pool: Some(Arc::new(pool)), ..Effects::default() };
    Rig { _dir: dir, env, edits, store, views, run, fx }
}

fn hold(edits: &[(&str, Option<String>)]) -> testkit::EnvGuard {
    testkit::env(&edits.iter().map(|(k, v)| (*k, v.as_deref())).collect::<Vec<_>>())
}

impl Rig {
    /// Sets the probes' and the store's clock. The environment guard does not nest, so it is
    /// taken again with the clock among its edits.
    fn set_clock(&mut self, at: u64) {
        self.edits.retain(|(k, _)| *k != spira_config::vtime::VAR);
        self.edits.push((spira_config::vtime::VAR, Some(at.to_string())));
        self.env = None;
        self.env = Some(hold(&self.edits));
    }

    fn client(&self) -> LcClient {
        LcClient::socket(&self.fx.world.lc_socket)
    }

    /// One observe of a tier, every probe given a minute.
    fn observe(&self, probes: &[(&str, u64)]) -> Snapshot {
        self.observe_as("observe", probes)
    }

    /// [`Rig::observe`] under the effect name a tier asks by, which names whose files it looks for.
    fn observe_as(&self, effect: &str, probes: &[(&str, u64)]) -> Snapshot {
        let probes: Vec<(&str, u64)> = probes.iter().map(|(n, _)| (*n, 60_000)).collect();
        let cfg: BTreeMap<String, String> = [(WRITE_KEY.to_string(), "1".to_string())].into();
        let spec = EffectSpec::probe(effect, cockpit::probe_input(&probes, &cfg), 60_000);
        serde_json::from_str(&cockpit::run_observe(&self.fx, "", &spec).unwrap()).unwrap()
    }

    /// The requests since the last call.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.store.lock().unwrap().asked)
    }

    fn watch(&self) -> store_view::Watching<'_> {
        self.views.hold_watching()
    }

    fn open_ask(&self, id: &str) {
        self.store.lock().unwrap().asks.push(json!({ "ask_id": id, "state": "OPEN", "work_bead": null, "opened_at": "100", "version": "1", "title": "decide" }));
    }

    /// Delivers a change of `key` and returns once the views have applied it.
    fn changed(&self, key: &str) {
        let event = json!({ "key": key, "rev": { "main": 9, "sub": 0 }, "value": null });
        self.store.lock().unwrap().watches.push_back(json!({ "events": [event], "through": 9, "rows": [] }).to_string());
        self.views.poll().unwrap();
    }

    /// Publishes `tier`'s snapshot and answers `run/cockpit.env`.
    fn publish(&self, effect: &str, input: &str) -> String {
        cockpit::run_publish(&self.fx, "", &EffectSpec::keyed(effect, "k", input, 1_000)).unwrap();
        std::fs::read_to_string(self.run.join("cockpit.env")).unwrap()
    }
}

/// `env`'s lines but the keys that say when the pass or a probe's last status move was.
fn but_clock(env: &str) -> Vec<&str> {
    env.lines().filter(|l| l.split_once('=').is_none_or(|(k, _)| k != "SP_AT" && !k.starts_with("_PROBE_AT_"))).collect()
}

/// `snap` as a pass `secs` later reads it: every probe's read time and the pass's own time moved
/// on. The passes of this test run within a second of each other, which would hide a write
/// that only a newer read time causes.
fn later(mut snap: Snapshot, secs: u64) -> Snapshot {
    for f in snap.fragments.values_mut() {
        f.at += secs;
        if let Some(at) = f.kv.get_mut("SP_AT") {
            *at = (at.parse::<u64>().unwrap() + secs).to_string();
        }
    }
    snap
}

/// A first publish of both tiers, then two more passes as the scheduler runs them: the carry
/// decides, and only what it asks for is published. Neither pass may write the tier files or
/// the merged snapshot.
fn two_idle_passes_write_nothing(r: &Rig, tiers: [Tier; 2]) {
    let observe = |t: Tier| r.observe_as(t.observe, t.probes);
    let mut carried: Vec<Carry> = Vec::new();
    for t in tiers {
        let (next, acts) = (t.decide)(&Carry::default(), &observe(t)).unwrap();
        r.publish(t.publish, &acts.iter().find(|a| a.name == t.publish).expect("a first snapshot is published").input);
        carried.push(next);
    }
    let files = [r.run.join("cockpit.env"), r.run.join("cockpit.tiers").join("cockpit-tier-5s.env"), r.run.join("cockpit.tiers").join("cockpit-tier-60s.env"), r.run.join("cockpit-history.csv"), r.run.join("tsd").join("slots.jsonl")];
    let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
    let status = r.fx.world.ctx_status_dir.join("status").join("s1.json");
    std::fs::create_dir_all(status.parent().unwrap()).unwrap();
    ctx_meter::status::put_status(&status, &Default::default());
    for f in &files {
        std::fs::File::open(f).unwrap().set_modified(long_ago).unwrap();
    }
    observe(tiers[0]);
    std::fs::File::open(&status).unwrap().set_modified(long_ago).unwrap();
    for minutes in 1..=2 {
        for (t, carry) in tiers.into_iter().zip(carried.iter_mut()) {
            let (next, acts) = (t.decide)(carry, &later(observe(t), minutes * 60)).unwrap();
            for publish in acts.iter().filter(|a| a.name == t.publish) {
                r.publish(t.publish, &publish.input);
            }
            *carry = next;
        }
    }
    for f in &files {
        assert_eq!(std::fs::metadata(f).unwrap().modified().unwrap(), long_ago, "an idle pass wrote {}: {}", f.display(), std::fs::read_to_string(f).unwrap());
    }

    // The pass that publishes nothing still touches the status line files.
    let status = r.fx.world.ctx_status_dir.join("status").join("s1.json");
    assert!(std::fs::metadata(&status).unwrap().modified().unwrap() > long_ago, "an unchanged 5 s pass left the status file to age out");

    // A published file that is gone is published again by the next pass, though no value moved.
    for gone in &files[..2] {
        std::fs::remove_file(gone).unwrap();
        let (_, acts) = (tiers[0].decide)(&carried[0], &observe(tiers[0])).unwrap();
        let publish = acts.iter().find(|a| a.name == tiers[0].publish).unwrap_or_else(|| panic!("{} is gone and no publish was asked", gone.display()));
        r.publish(tiers[0].publish, &publish.input);
        assert!(gone.is_file());
    }
}

/// Four beads, one of them landed, and a content list that also names one with no row at all.
fn rows(argv: &[String], landed: &[(String, u64)]) -> String {
    let named = |flag: &str| argv.iter().position(|a| a == flag).map(|i| argv[i + 1].as_str());
    let row = |id: &str, state: &str, holds: &str| {
        let view = matches!(state, "READY" | "REWORK").then(|| json!({ "verdict": "claimable", "blocker": null, "runes": ["builder"] }));
        json!({ "bead_id": id, "state": state, "holds": holds, "express": "0", "repo": "spira", "title": id, "priority": 1, "updated_at": 100, "since": 100, "claim_view": view })
    };
    let mut all = vec![row("sp-a", "READY", "[]"), row("sp-b", "WORKING", "[]"), row("sp-c", "CERTIFIED", "[\"poison\"]"), row("sp-d", "LANDED", "[]")];
    all.extend(landed.iter().map(|(id, since)| {
        let mut r = row(id, "LANDED", "[]");
        r["since"] = json!(since);
        r
    }));
    let kept: Vec<&Value> = all
        .iter()
        .filter(|r| named("--ids").is_none_or(|ids| ids.split(',').any(|i| r["bead_id"] == i)))
        .filter(|r| named("--state").is_none_or(|states| states.split(',').any(|s| r["state"] == s)))
        .filter(|r| named("--hold").is_none_or(|h| r["holds"].as_str().is_some_and(|held| held.contains(h))))
        .filter(|r| !argv.iter().any(|a| a == "--live") || r["state"] != "LANDED")
        .filter(|r| !argv.iter().any(|a| a == "--express") || r["express"] == "1")
        .collect();
    serde_json::to_string(&kept).unwrap()
}

/// `plan inflow` as the store answers it: the newest rows, and counts over the last hour of its own clock.
fn inflow(filed: &[(String, u64)]) -> String {
    let now = spira_config::vtime::now_epoch();
    let n = filed.iter().filter(|(_, at)| *at + 3_600 >= now).count();
    let rows: Vec<Value> = filed.iter().map(|(id, at)| json!({ "id": id, "title": id, "priority": 1, "issue_type": "task", "labels": ["repo:spira"], "created_at": tsd::iso_utc(*at) })).collect();
    let kinds = if n == 0 { json!([]) } else { json!([["task", n]]) };
    json!({ "n": n, "defect": 0, "kinds": kinds, "rows": rows }).to_string()
}

fn content(extra: &[Value]) -> String {
    let item = |id: &str| json!({ "id": id, "title": format!("title of {id}"), "priority": 1, "issue_type": "task", "status": "open", "labels": ["plan", "spira", "repo:spira"], "dependencies": [], "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z" });
    let mut all = ["sp-a", "sp-b", "sp-c", "sp-d", "sp-epic"].map(item).to_vec();
    all.extend_from_slice(extra);
    Value::Array(all).to_string()
}

/// `decide`'s first publish of `snap`, as `run/cockpit.env` then reads.
fn published(r: &Rig, snap: &Snapshot, t: Tier) -> String {
    let (_, acts) = (t.decide)(&Carry::default(), snap).unwrap();
    let publish = acts.iter().find(|a| a.name == t.publish).expect("a first snapshot is published");
    r.publish(t.publish, &publish.input)
}

type Decide = fn(&Carry, &Snapshot) -> Result<(Carry, Vec<EffectSpec>), String>;

#[derive(Clone, Copy)]
struct Tier {
    probes: &'static [(&'static str, u64)],
    decide: Decide,
    publish: &'static str,
    observe: &'static str,
}

const MINUTE: Tier = Tier { probes: t60::PROBES, decide: t60::decide, publish: t60::PUBLISH, observe: t60::OBSERVE };
const TEN_MINUTES: Tier = Tier { probes: t600::PROBES, decide: t600::decide, publish: t600::PUBLISH, observe: t600::OBSERVE };
const FIVE: Tier = Tier { probes: t5::PROBES, decide: t5::decide, publish: t5::PUBLISH, observe: t5::OBSERVE };

/// An unwatched observe reads each of `verbs`; two watched ones publish the same, the second
/// asking the store nothing.
fn quiet_after_one_read(r: &Rig, t: Tier, verbs: &[&str]) {
    let unheld = published(r, &r.observe(t.probes), t);
    let reads = r.asked();
    for verb in verbs {
        assert!(reads.iter().any(|a| a == verb || a.starts_with(&format!("{verb} "))), "an unwatched observe reads {verb}: {reads:?}");
    }
    let _watching = r.watch();
    let first = published(r, &r.observe(t.probes), t);
    r.asked();
    let second = published(r, &r.observe(t.probes), t);
    assert_eq!(r.asked(), Vec::<String>::new(), "nothing changed since the reads were answered");
    assert_eq!(but_clock(&first), but_clock(&unheld), "a held read publishes what the store's read did");
    assert_eq!(but_clock(&second), but_clock(&unheld));
}

#[test_id(t0k5v28)]
#[test]
fn a_second_observe_of_an_unchanged_store_sends_it_nothing_and_an_ask_change_rereads_the_asks() {
    let mut r = rig("cockpit-tiers-idle");

    quiet_after_one_read(&r, FIVE, &["list-asks", "mending list --live", "ops-view ops_recent"]);
    quiet_after_one_read(&r, MINUTE, &["list", "claimable", "list-asks", "ops-graph", "ops-view ops_dwell", "ops-view ops_edges", "plan repo-labels", "section snapshot", "content list"]);

    quiet_after_one_read(&r, TEN_MINUTES, &["list --live", "content list", "content memories", "content gate list", "plan inflow"]);
    let env = std::fs::read_to_string(r.run.join("cockpit.env")).unwrap();
    for line in ["SP_CHECKOUT_DRIFT='?'", "SP_UNIT_DRIFT='OK'"] {
        assert!(env.lines().any(|l| l == line), "the drift probe reads the rig's checkout and unit directory, wanted {line}: {env}");
    }
    {
        let _watching = r.watch();
        r.changed("planning/watermark");
        r.observe(TEN_MINUTES.probes);
        let reads = r.asked();
        for verb in ["content list", "content memories", "content gate list", "plan inflow"] {
            assert!(reads.iter().any(|a| a.starts_with(verb)), "a planning write ends {verb}: {reads:?}");
        }
    }

    let _watching = r.watch();
    let actor = spira_claim::store::Store { lc: r.client(), lc_bin: String::new(), timeout: Duration::from_secs(5), views: store_view::shared(), readiness_alert: Default::default() };
    actor.claim_view().unwrap();
    actor.claim_view().unwrap();
    assert_eq!(r.asked(), ["claimable", "claimable"], "a claim reader that acts is never answered from the held view");
    r.observe(MINUTE.probes);
    r.observe(FIVE.probes);
    r.asked();
    let before = published(&r, &r.observe(MINUTE.probes), MINUTE);
    assert!(before.lines().any(|l| l == "SP_WAITING='0'"), "{before}");

    r.open_ask("sp-ask");
    r.changed("asks/sp-ask");
    r.observe(FIVE.probes);
    assert_eq!(r.asked(), ["list-asks"], "the 5 s tier re-reads the changed asks once, and nothing else");
    r.open_ask("sp-other");
    r.changed("asks/sp-other");
    let after = published(&r, &r.observe(MINUTE.probes), MINUTE);
    assert_eq!(r.asked(), ["list-asks"], "and so does the minute tier");
    assert!(after.lines().any(|l| l == "SP_WAITING='2'"), "{after}");

    two_idle_passes_write_nothing(&r, [FIVE, MINUTE]);

    an_idle_collection_does_nothing(&r);

    drop(_watching);
    only_an_input_moves_a_windowed_value(&mut r);

    each_gated_probe_reads_again_when_its_input_moves(&r);
}

/// A probe's key as the observe takes it.
fn key(name: &str) -> u64 {
    cockpit::view::key_of(name).unwrap_or_else(|| panic!("{name} is never held")).digest
}

/// Appends a line to `path`, made with its directories if absent.
fn append(path: &std::path::Path) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap().write_all(b"x\n").unwrap();
}

fn every_probe() -> Vec<&'static str> {
    [FIVE, MINUTE, TEN_MINUTES].iter().flat_map(|t| t.probes).map(|(n, _)| n.strip_prefix("cockpit.").unwrap()).collect()
}

/// Every probe of every tier is gated: its key stands while nothing moves, moves with the file it
/// reads, with a store change and, for the probes that read unit states, with a unit's end. Then a
/// moved input is published by the same pass.
fn each_gated_probe_reads_again_when_its_input_moves(r: &Rig) {
    let _watching = r.watch();
    pass(r, &mut Default::default());
    let all = || every_probe().into_iter().map(|n| (n, key(n))).collect::<BTreeMap<_, _>>();
    let moved = |was: &BTreeMap<&'static str, u64>| all().into_iter().filter(|(n, k)| was[n] != *k).map(|(n, _)| n).collect::<Vec<_>>();

    let still = all();
    append(&r.run.join("lc-latency.log"));
    assert_eq!(moved(&still), Vec::<&str>::new(), "a log no probe follows is no probe's input");

    let cfg = cockpit_collect::probes::Cfg::pinned().unwrap();
    let dir = r._dir.path();
    let inputs: Vec<(&str, PathBuf)> = vec![
        ("now", r.run.join("world.halted")),
        ("round", r.run.join("scoped-stops/repo-spira.json")),
        ("inflight", r.run.join("world.draining")),
        ("view", r.run.join("concierge-session")),
        ("slots", r.run.join("capacity-pause")),
        ("admission", r.run.join("test-admission/waiter")),
        ("reachable", PathBuf::from(&cfg.ctrl)),
        ("tsd", tsd::query::stage_checkpoint(&r.run)),
        ("ratelim", spira_config::claude_usage::reading_path(&r.run, &r._dir.path().join("accounts/acct-a"))),
        ("strands", r.run.join("strands.json")),
        ("repo_labels", PathBuf::from(&cfg.repo_map)),
        ("queue", PathBuf::from(&cfg.repo_map)),
        ("mail", PathBuf::from(&cfg.mail).join("concierge/new/m1")),
        ("livelock", r.run.join("invalid-closed.allow")),
        ("drift", dir.join("home/.config/systemd/user/x.service")),
        ("core_detail", r.run.join("dwarf-ledger.log")),
        ("sops", r.run.join("sop/applied.jsonl")),
        ("unsent", r.run.join("landing.status")),
        ("hel", r.run.join("reap.log")),
    ];
    for (name, input) in &inputs {
        let was = all();
        // The repo map is read by others too, and must stay one the registry reads.
        if input == std::path::Path::new(&cfg.repo_map) {
            let mut map = std::fs::read_to_string(input).unwrap();
            map.push_str("# moved\n");
            std::fs::write(input, map).unwrap();
        } else {
            std::fs::create_dir_all(input.parent().unwrap()).unwrap_or_else(|e| panic!("{name}: {}: {e}", input.display()));
            append(input);
        }
        assert!(moved(&was).contains(name), "{name} reads {} and its key stood", input.display());
    }
    let was = all();
    testkit::git(std::path::Path::new(&cfg.wiki), &["init", "-q", "-b", "main"]);
    testkit::settle_git_refs(std::path::Path::new(&cfg.wiki));
    assert!(moved(&was).contains(&"statute"), "the wiki's refs");

    let was = all();
    cockpit_collect::probes::inputs::units_moved();
    assert_eq!(moved(&was), ["admission", "inflight", "now", "slots", "tsd", "view"], "a unit's end moves only the readers of unit states");

    let was = all();
    r.changed("planning/watermark");
    let mut unmoved: Vec<&str> = every_probe();
    let stored = moved(&was);
    unmoved.retain(|n| !stored.contains(n));
    unmoved.sort();
    assert_eq!(unmoved, ["admission", "drift", "hel", "mail", "ratelim", "strands", "tsd"], "a store change moves only the keys of the store's readers");

    // The checkouts `queue`, `unsent` and the rest read refs of.
    let prod = PathBuf::from(cfg.prod.trim_end_matches("/spira")); // not a path: suffix of a repo path
    std::fs::create_dir_all(&prod).unwrap();
    let was = all();
    testkit::git(&prod, &["init", "-q", "-b", "main"]);
    testkit::settle_git_refs(&prod);
    assert!(moved(&was).contains(&"unsent"), "the refs ACCEPTANCE reads");

    let mut carried: [Carry; 3] = Default::default();
    pass(r, &mut carried);
    std::fs::write(r.run.join("strands.json"), r#"{"a:ghost:b":{}}"#).unwrap();
    assert!(pass(r, &mut carried).contains(&t60::PUBLISH), "a moved input republishes in the same pass");
    let env = std::fs::read_to_string(r.run.join("cockpit.env")).unwrap();
    assert!(env.lines().any(|l| l == "SP_STRAND_GHOST='1'"), "{env}");
}

/// Every file under `dirs`, with what a write, a touch or a replacement would move.
fn stamps(dirs: &[PathBuf]) -> BTreeMap<PathBuf, (u64, u64, std::time::SystemTime)> {
    let mut found = BTreeMap::new();
    let mut left = dirs.to_vec();
    while let Some(dir) = left.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let m = e.metadata().unwrap();
            if m.is_dir() {
                left.push(e.path());
            } else {
                found.insert(e.path(), (m.len(), m.ino(), m.modified().unwrap()));
            }
        }
    }
    found
}

/// Twenty passes of all three tiers over an unchanged world, after a warm-up: the store is
/// asked nothing, no read call is made for an observe, nothing under the run or runtime
/// directory is written or touched, and no publish is asked.
fn an_idle_collection_does_nothing(r: &Rig) {
    let mut carried: [Carry; 3] = Default::default();
    // Charged, so what earlier uncharged observes left to bill goes to the warm pass. The view
    // is observed before the pass publishes `cockpit.env`, its input, so the warm-up reads that too.
    charging(Charge::default(), || {
        pass(r, &mut carried);
        pass(r, &mut carried);
    });
    let dirs = [r.run.clone(), r._dir.path().join("runtime")];
    let before = stamps(&dirs);
    assert!(before.keys().any(|f| f.ends_with("spira-cockpit/snapshot.json")), "the ops document is among the files watched: {before:?}");
    r.asked();
    let charge = Charge::default();
    let mut own = 0;
    let mut published = Vec::new();
    for _ in 0..20 {
        for (t, carry) in [FIVE, MINUTE, TEN_MINUTES].into_iter().zip(carried.iter_mut()) {
            let from = thread_read_calls().unwrap();
            let snap = charging(charge.clone(), || r.observe_as(t.observe, t.probes));
            own += read_calls_since(from).unwrap();
            let (next, acts) = (t.decide)(carry, &snap).unwrap();
            for publish in acts.iter().filter(|a| a.name == t.publish) {
                r.publish(t.publish, &publish.input);
                published.push(t.publish);
            }
            *carry = next;
        }
    }
    let after = stamps(&dirs);
    let moved: Vec<&PathBuf> = before.keys().chain(after.keys()).filter(|f| before.get(*f) != after.get(*f)).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    let probes = charge.take_read_calls();
    assert_eq!((r.asked(), published, moved, probes, own), (Vec::<String>::new(), Vec::<&str>::new(), Vec::<&PathBuf>::new(), 0, 0), "(store requests, publishes, files moved, probe threads' read calls, observing thread's read calls) over 20 idle passes");
}

const TEN_MIN: u64 = 600;

fn turn(id: &str, at: u64) -> String {
    format!("{}\n", json!({ "type": "assistant", "timestamp": tsd::iso_utc(at), "message": { "id": id, "usage": { "input_tokens": 1, "cache_creation_input_tokens": 2, "cache_read_input_tokens": 3, "output_tokens": 4 } } }))
}

/// One pass of each tier as the scheduler runs it; answers the publishes the carries asked for.
fn pass(r: &Rig, carried: &mut [Carry; 3]) -> Vec<&'static str> {
    let mut published = Vec::new();
    for (t, carry) in [FIVE, MINUTE, TEN_MINUTES].into_iter().zip(carried.iter_mut()) {
        let (next, acts) = (t.decide)(carry, &r.observe_as(t.observe, t.probes)).unwrap();
        for publish in acts.iter().filter(|a| a.name == t.publish) {
            r.publish(t.publish, &publish.input);
            published.push(t.publish);
        }
        *carry = next;
    }
    published
}

/// All three tiers with an entry in each trailing window that ages out between one pass and the
/// next: ten idle minutes at a time write nothing, and one new turn publishes once and appends
/// one history row.
fn only_an_input_moves_a_windowed_value(r: &mut Rig) {
    // Past every read cache the phases above filled.
    let start = spira_config::vtime::wall_epoch() + 3_600;
    r.set_clock(start);
    // Each leaves its window between the first publish and the first idle pass.
    let (leaves_5h, leaves_day, leaves_hour) = (start - 5 * 3_600 + 300, start - 86_400 + 300, start - 3_600 + 300);
    let transcript = r._dir.path().join("projects/-p/s.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(&transcript, turn("m-leaving", leaves_5h) + &turn("m-later", leaves_5h + TEN_MIN) + &turn("m-staying", start - 60)).unwrap();
    let windows = spira_config::claude_usage::event_windows(json!({ "type": "rate_limit_event", "rate_limit_info": { "unifiedWindows": { "five_hour": { "utilization": 0.5, "resetsAt": start + 86_400 }, "seven_day": { "utilization": 0.2, "resetsAt": start + 7 * 86_400 } } } }).to_string().as_bytes()).unwrap();
    spira_config::claude_usage::record(&r.run, &r._dir.path().join("accounts/acct-a"), &windows, start as i64).unwrap();
    std::fs::create_dir_all(r.run.join("sop")).unwrap();
    std::fs::write(r.run.join("sop/applied.jsonl"), format!("{}\n", json!({ "sop": "sop-x", "ts": tsd::iso_utc(leaves_day), "epoch": leaves_day, "check": "pass", "held": "no" }))).unwrap();
    std::fs::create_dir_all(r.run.join("gate-yield")).unwrap();
    std::fs::write(r.run.join("gate-yield/red"), format!("at={leaves_day}\nsuite=s\nverdict=DEFECT\n")).unwrap();
    std::fs::write(r.run.join("reap.log"), format!("{} FAILED sp-gone branch b survived deletion\n", tsd::iso_utc(leaves_day))).unwrap();
    std::fs::write(r.run.join("dwarf-ledger.log"), format!("{} born builder sp-gone\n", tsd::iso_utc(leaves_day))).unwrap();
    // A bead finished and landed in the home repository: the funnel's one entry.
    let home = r._dir.path().join("checkout");
    testkit::git(&home, &["init", "-q", "-b", "local/main"]);
    testkit::git(&home, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "spira: land sp-funnel"]);
    testkit::settle_git_refs(&home);
    std::fs::write(r.run.join("sp-funnel.log"), "").unwrap();
    {
        let mut store = r.store.lock().unwrap();
        store.landed = vec![("sp-funnel".into(), leaves_day)];
        store.filed = vec![("sp-filed".into(), leaves_hour)];
        let day_old = |id: &str, status: &str| json!({ "id": id, "title": "t", "priority": 1, "issue_type": "task", "status": status, "labels": ["plan", "spira", "repo:spira"], "dependencies": [], "created_at": tsd::iso_utc(leaves_day), "updated_at": tsd::iso_utc(leaves_day) });
        let mut finished = day_old("sp-funnel", "closed");
        finished["closed_at"] = json!(tsd::iso_utc(leaves_day));
        store.items = vec![day_old("sp-opened", "open"), finished];
    }

    let mut carried: [Carry; 3] = Default::default();
    pass(r, &mut carried);
    let env = std::fs::read_to_string(r.run.join("cockpit.env")).unwrap();
    for line in ["SP_TOK_SESS_TURNS='3'", "SP_INFLOW_N='1'", "SP_OPENED_24H='2'", "SP_CLOSED='1'", "SP_LANDED='1'", "SP_SOP_RECURRED='1'", "SP_YIELD_REDS='1'", "SP_DWARF_BORN='1'", "SP_RATELIM_5H='0.500'"] {
        assert!(env.lines().any(|l| l == line), "the rig puts an entry in each window, wanted {line}: {env}");
    }

    let tiers = [FIVE, MINUTE, TEN_MINUTES].map(|t| r.run.join("cockpit.tiers").join(format!("{}.env", t.publish.trim_end_matches(".publish"))));
    let mut files = vec![r.run.join("cockpit.env"), r.run.join("cockpit-history.csv"), r.run.join("tsd").join("slots.jsonl")];
    files.extend(tiers);
    let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
    for f in &files {
        std::fs::File::open(f).unwrap().set_modified(long_ago).unwrap();
    }
    let before: Vec<String> = files.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect();
    for idle in 1..=2 {
        r.set_clock(start + idle * TEN_MIN);
        let published = pass(r, &mut carried);
        for (f, was) in files.iter().zip(&before) {
            let now = std::fs::read_to_string(f).unwrap();
            let moved: Vec<&str> = now.lines().filter(|l| !was.lines().any(|w| w == *l)).collect();
            assert_eq!(std::fs::metadata(f).unwrap().modified().unwrap(), long_ago, "idle pass {idle} wrote {} (published {published:?}): {moved:?}", f.display());
        }
        assert_eq!(published, Vec::<&str>::new(), "idle pass {idle}");
    }

    let history = r.run.join("cockpit-history.csv");
    let rows = || std::fs::read_to_string(&history).unwrap().lines().count();
    let had = rows();
    let at = start + 3 * TEN_MIN;
    r.set_clock(at);
    use std::io::Write;
    std::fs::File::options().append(true).open(&transcript).unwrap().write_all(turn("m-new", at - 5).as_bytes()).unwrap();
    assert_eq!(pass(r, &mut carried), [t600::PUBLISH], "one new turn");
    assert_eq!(rows(), had + 1, "one new turn is one history row");
    r.set_clock(at + TEN_MIN);
    assert_eq!(pass(r, &mut carried), Vec::<&str>::new(), "the pass after the change is idle again");
    assert_eq!(rows(), had + 1);
}
