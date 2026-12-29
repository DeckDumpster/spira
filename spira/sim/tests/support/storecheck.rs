//! Each store read model against a real control store holding the same rows, served in process.
//! A model is asked as a task asks it, through [`WorldFacts`].

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use decider::{Arg, Ask};
use lifecycle::bead::{BeadEventKind as Ev, HoldKind};
use lifecycle::reason::{GateRedReason, HoldCause};
use runtime::facts::FactSource;
use runtime::journal::{EffectRow, Journal, MemJournal, Turn};
use runtime::ports::{CountingProc, VirtualClock};
use runtime::units::ScriptedUnits;
use serde_json::{json, Value};
use spira_config::process::fixture_toml;

use spira_sim::loopworld::{parse, tip_of, Lc, Round, World, BASE, REPO, RUNE};
use spira_sim::storefacts::WorldFacts;

const ROUND: &str = "round-1";

/// The first filing, the late writes, and the instant of the reads: over a day apart, so a window
/// keeps some writes and drops others.
const FILED: u64 = 1_000_000;
// A round left longer unbegun is one the store names abandoned; the world records no round's pass,
// phase or lease, so its `requeue-orphans` names none.
const LATE: u64 = NOW - 100;
/// When the round is cut: after every move, since the door's clock never goes back.
const CUT: u64 = NOW - 50;
const NOW: u64 = FILED + 100_000;
/// When the operator set the bias.
const BIASED: u64 = FILED + 50;

const COMPARED: &[(&str, &[&[&str]])] = &[
    (
        "audits_newest_landed",
        &[&[
            "audits",
            "--newest",
            "--to-state",
            "LANDED",
            "--window",
            "315360000",
        ]],
    ),
    ("bias_show", &[&["bias", "show"]]),
    ("claimable", &[&["claimable"]]),
    (
        "dwell",
        &[
            &["dwell"],
            &["dwell", "--window", "200000", "--landed-after", "0"],
            &["dwell", "--window", "3600", "--landed-after", "0"],
        ],
    ),
    (
        "event_seq",
        &[&["event-seq", "--head"], &["event-seq", "--since", "0"]],
    ),
    (
        "fact_list_kinds",
        &[&[
            "fact",
            "list",
            "--raw",
            "--kinds",
            "steward-verdict",
            "--since",
            "0",
        ]],
    ),
    ("gh_closeout_pending", &[&["gh-closeout", "pending"]]),
    (
        "history",
        &[&["history", "sp-unfiled", "--machine", "bead"]],
    ),
    ("incidents_list", &[&["incidents", "list"]]),
    ("journal_open_effects", &[&["journal", "open-effects"]]),
    ("list_ask_duties_owed", &[&["list-ask-duties-owed"]]),
    ("list_ask_notes_owed", &[&["list-ask-notes-owed"]]),
    (
        "list_asks_ids",
        &[&["list-asks", "--bare", "--ids", "none"]],
    ),
    ("list_asks_open", &[&["list-asks", "--state", "OPEN"]]),
    (
        "list_duties",
        &[&["list-duties", "--limit", "500", "--after", "."]],
    ),
    (
        "list",
        &[
            &["list", "--live"],
            &["list", "--live", "--bare"],
            &["list", "--state", "READY,REWORK"],
            &["list", "--ids", "sp-landed,sp-working"],
            &["list", "--live", "--repo", "spira", "--limit", "3"],
            &["list", "--live", "--hold", "poison"],
            &["list", "--live", "--express"],
            &["list", "--batches"],
            &["list", "--batches", "--batch", "none"],
            &["list", "--batches", "--batch", ROUND],
            &["list", "--batches", "--window", "3600"],
        ],
    ),
    ("mend_watch_times", &[&["mend-watch", "--times"]]),
    ("ops_refusals", &[&["ops-refusals", "86400"]]),
    (
        "rc_list",
        &[&[
            "rc",
            "list",
            "--json",
            r#"{"prefixes":["batches/"],"selector":"everything"}"#,
        ]],
    ),
    (
        "requeue_orphans",
        &[&["requeue-orphans", "--actor", "reconciler"]],
    ),
    ("rostered", &[&["rostered", RUNE], &["rostered", "nobody"]]),
    ("section_snapshot", &[&["section", "snapshot"]]),
    ("ship_status", &[&["ship-status"]]),
    (
        "work_request_list",
        &[
            &["work-request", "list", "--state", "queued"],
            &["work-request", "list", "--state", "running"],
        ],
    ),
    ("writer_grants", &[&["writer-grants"]]),
];

/// Compared models whose rows the world cannot hold, so only an empty answer is compared.
const EMPTY_ONLY: &[(&str, &str)] = &[
    ("fact_list_kinds", "facts of the kinds asked"),
    ("gh_closeout_pending", "forge issues"),
    ("history", "history of a bead it files"),
    ("incidents_list", "incidents"),
    ("list_ask_duties_owed", "asks"),
    ("list_ask_notes_owed", "asks"),
    ("list_asks_ids", "asks"),
    ("list_asks_open", "asks"),
    ("list_duties", "duties"),
    ("mend_watch_times", "mends"),
    ("ops_refusals", "refused events"),
    ("section_snapshot", "sections"),
    ("work_request_list", "work requests"),
];

const CONTENT: &str = "content read: its source is Dolt";
const PLAN: &str = "plan read: production answers it from the content store (spira-lc/src/plan.rs)";

const LEFT_OUT: &[(&str, &str)] = &[
    ("content_list", CONTENT),
    ("content_list_every_bead", CONTENT),
    ("content_list_label", CONTENT),
    ("content_list_one", CONTENT),
    ("content_list_parent", CONTENT),
    ("content_list_status", CONTENT),
    ("plan_edges", PLAN),
    ("plan_items", PLAN),
    ("plan_items_asks_open", PLAN),
    ("plan_items_epic_open", PLAN),
];

/// Fields whose values are not the rows', each with why: they are not compared.
const NOT_COMPARED: &[(&str, &str, &str)] = &[
    (
        "claimable",
        ".content_error",
        "filled from the content store",
    ),
    ("claimable", ".rev", REVISION),
    ("dwell", ".rev", REVISION),
    ("event_seq", ".seq", REVISION),
    ("rc_list", ".ok.list_rev", REVISION),
    ("rc_list", ".create_rev.main", REVISION),
    ("rc_list", ".create_rev.sub", REVISION),
    ("rc_list", ".mod_rev.main", REVISION),
    ("rc_list", ".mod_rev.sub", REVISION),
    ("section_snapshot", ".list_rev", REVISION),
    ("ship_status", ".head", REVISION),
];

/// Fields only the store can answer, each with why: excused only while the model leaves them out.
const STORE_ONLY: &[(&str, &str, &str)] = &[(
    "claimable",
    ".republish",
    "the world holds no published readiness",
)];

const REVISION: &str = "the store's count of its own writes";

const SCENARIO: &str = r#"driver = "loop"
until = 1
[[bias]]
at = BIASED_MS
rules = ["label:spira"]
[[bead]]
id = "sp-ready"
labels = ["spira"]
[[bead]]
id = "sp-rework"
labels = ["spira"]
[[bead]]
id = "sp-working"
labels = ["spira"]
[[bead]]
id = "sp-submitted"
labels = ["spira"]
[[bead]]
id = "sp-certified"
labels = ["spira"]
[[bead]]
id = "sp-landed"
labels = ["spira"]
[[bead]]
id = "sp-delivering"
labels = ["spira"]
[[bead]]
id = "sp-blocked"
labels = ["spira"]
blocks = ["sp-ready"]
[[bead]]
id = "sp-stacked"
labels = ["spira"]
blocks = ["sp-certified"]
"#;

fn claim(holder: &str) -> Ev {
    Ev::Claim {
        holder: holder.into(),
        lease_until: FILED as i64 + 600,
        stack: Default::default(),
        stack_depth: 0,
        stack_max_depth: 0,
        persona: None,
        directed: None,
        account: None,
        launch: None,
    }
}

/// The moves that take each filed bead to its state, the same for the world and the store.
fn moves() -> Vec<(&'static str, Ev)> {
    let submit = |id: &str| Ev::Submit { tip: tip_of(id, 0) };
    let pass = |id: &str| Ev::GatePass {
        tip: tip_of(id, 0),
        gate_key: format!("gate:{id}"),
    };
    let mut all = vec![("sp-working", claim("w"))];
    for id in [
        "sp-rework",
        "sp-submitted",
        "sp-certified",
        "sp-landed",
        "sp-delivering",
    ] {
        all.extend([(id, claim("d")), (id, submit(id))]);
    }
    all.push((
        "sp-rework",
        Ev::GateRed {
            tip: tip_of("sp-rework", 0),
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: None,
            run_started: None,
        },
    ));
    all.extend([
        ("sp-certified", pass("sp-certified")),
        ("sp-delivering", pass("sp-delivering")),
        ("sp-landed", pass("sp-landed")),
        ("sp-landed", Ev::Deliver),
        (
            "sp-landed",
            Ev::Delivered {
                merge_sha: tip_of("main", 1),
                proof: "landed".into(),
            },
        ),
    ]);
    all.extend([
        (
            "sp-ready",
            Ev::Hold {
                kind: HoldKind::Poison,
                cause: HoldCause::AttemptsExhausted,
                detail: None,
            },
        ),
        ("sp-stacked", Ev::Express),
    ]);
    all
}

/// When the `n`th of `count` moves is written: each at its own instant, the last three late.
fn moved_at(n: usize, count: usize) -> u64 {
    if n + 3 < count {
        FILED + 100 + 10 * n as u64
    } else {
        LATE + n as u64
    }
}

/// When the `n`th bead is filed.
fn filed_at(n: usize) -> u64 {
    FILED + n as u64
}

fn effect() -> EffectRow {
    serde_json::from_value(json!({
        "task": "sentinel", "ekey": "start:sp-ready", "request_id": "r1", "stream": "s",
        "spec": { "name": "unit.start", "input": "{}", "deadline_ms": 1000, "key": "start:sp-ready" },
        "requested_at": NOW * 1000, "deadline_at": NOW * 1000 + 1000,
    }))
    .expect("an effect row")
}

fn world() -> (Arc<World>, Arc<dyn Journal>) {
    let script =
        parse(&SCENARIO.replace("BIASED_MS", &(BIASED * 1000).to_string())).expect("a scenario");
    let clock = VirtualClock::new(NOW * 1000);
    let mut lc = Lc::default();
    for (n, b) in script.beads.iter().enumerate() {
        lc.file(filed_at(n) * 1000, &b.id);
    }
    let count = moves().len();
    for (n, (id, kind)) in moves().into_iter().enumerate() {
        lc.apply(moved_at(n, count) * 1000, id, "sim", kind)
            .expect("a move");
    }
    // The round the batcher cut: the store's `cut` makes the delivery move itself.
    lc.apply(CUT * 1000, "sp-delivering", "batcher", Ev::Deliver)
        .expect("a cut");
    lc.rounds_log.push(Round {
        id: ROUND.into(),
        repo: REPO.into(),
        members: vec![("sp-delivering".into(), tip_of("sp-delivering", 0))],
        opened_ms: CUT * 1000,
        state: "OPEN",
        head: BASE.into(),
        forge: false,
        pr: None,
    });
    lc.bias = Some(vec!["label:spira".into()]);
    let journal: Arc<dyn Journal> = MemJournal::new();
    journal
        .commit(&Turn {
            effects: vec![effect()],
            ..Default::default()
        })
        .expect("a turn");
    let world = World {
        units: Arc::new(ScriptedUnits::new(Arc::new(clock.clone()))),
        clock,
        lc: Mutex::new(lc),
        script,
        proc: CountingProc::refusing(),
        weather: Arc::new(sim::weather::Weather::calm()),
        pass_scopes: Mutex::default(),
    };
    (Arc::new(world), journal)
}

fn call(sock: &Path, argv: &[&str]) -> Result<String, String> {
    runtime::socket::lc_call(sock, argv).map_err(|e| e.to_string())
}

fn set_clock(sock: &Path, secs: u64) {
    call(sock, &["clock", &(secs * 1000).to_string()]).expect("the door's clock");
}

fn load(sock: &Path, world: &World) {
    let at = |now: u64, argv: &[&str]| {
        set_clock(sock, now);
        call(sock, argv).unwrap_or_else(|e| panic!("{argv:?}: {e}"))
    };
    for (n, b) in world.script.beads.iter().enumerate() {
        at(
            filed_at(n),
            &["create-bead", &b.id, "--repo", REPO, "--ready"],
        );
        let mut argv = vec!["set-claim-inputs", b.id.as_str(), "--label", "spira"];
        argv.extend(b.blocks.iter().flat_map(|x| ["--block", x.as_str()]));
        at(filed_at(n), &argv);
    }
    at(
        BIASED,
        &["bias", "set", "label:spira", "--actor", "operator"],
    );
    let count = moves().len();
    for (n, (id, kind)) in moves().into_iter().enumerate() {
        let now = moved_at(n, count);
        let shown: Value = serde_json::from_str(&at(now, &["show", id])).expect("a row");
        let (state, version) = (&shown["bead"]["state"], &shown["bead"]["version"]);
        at(
            now,
            &[
                "event",
                "bead",
                id,
                "--expect",
                state.as_str().expect("a state"),
                "--version",
                version.as_str().expect("a version"),
                "--actor",
                "sim",
                "--kind",
                &serde_json::to_string(&kind).expect("an event"),
            ],
        );
    }
    let member = format!("sp-delivering:{}", tip_of("sp-delivering", 0));
    let round = json!({
        "version": "1", "owner": "batcher", "opened": CUT.to_string(), "head": BASE,
        "members": member.clone(),
    })
    .to_string();
    at(
        CUT,
        &[
            "cut",
            ROUND,
            "--repo",
            REPO,
            "--head",
            BASE,
            "--base",
            BASE,
            "--members",
            &member,
            "--actor",
            "batcher",
            "--round",
            &round,
        ],
    );
    // What the dispatcher publishes of each bead's blockers; the store lists those still unfinished.
    let entries: Vec<Value> = world
        .script
        .beads
        .iter()
        .filter(|b| !b.blocks.is_empty())
        .map(|b| json!({ "id": b.id, "blocked_by": b.blocks }))
        .collect();
    let pass = json!({ "computed_at": NOW.to_string(), "entries": entries }).to_string();
    at(CUT, &["publish-readiness", "--json", &pass]);
    // A kind the compared read does not name: the store holds it and must not answer it.
    at(
        CUT,
        &[
            "fact",
            "add",
            "sp-ready",
            "--kind",
            "reclaimed",
            "--actor",
            "sim",
        ],
    );
    let turn = serde_json::to_string(&Turn {
        effects: vec![effect()],
        ..Default::default()
    })
    .expect("a turn");
    at(CUT, &["journal", "turn", &turn]);
}

const IDS: &[&str] = &["bead_id", "id", "ekey", "batch_id", "ask_id", "key"];

fn name_of(v: &Value) -> Option<&str> {
    IDS.iter().find_map(|k| v.get(k)?.as_str())
}

/// A path, and what each side holds there.
type Difference = (String, Option<Value>, Option<Value>);

/// One entry per place `model` and `store` differ, `path` naming the row or the JSON path.
fn differences(path: &str, model: &Value, store: &Value, out: &mut Vec<Difference>) {
    if model == store {
        return;
    }
    let mut both = |path: String, m: Option<&Value>, s: Option<&Value>| match (m, s) {
        (Some(m), Some(s)) => differences(&path, m, s, out),
        _ => out.push((path, m.cloned(), s.cloned())),
    };
    match (model, store) {
        (Value::Object(m), Value::Object(s)) => {
            let keys: std::collections::BTreeSet<&String> = m.keys().chain(s.keys()).collect();
            for k in keys {
                both(format!("{path}.{k}"), m.get(k), s.get(k));
            }
        }
        (Value::Array(m), Value::Array(s)) => {
            let by_name = |a: &[Value]| -> Option<BTreeMap<String, Value>> {
                let named: BTreeMap<String, Value> = a
                    .iter()
                    .map(|v| Some((name_of(v)?.to_string(), v.clone())))
                    .collect::<Option<_>>()?;
                (named.len() == a.len()).then_some(named)
            };
            match (by_name(m), by_name(s)) {
                (Some(m_of), Some(s_of)) => {
                    let names: std::collections::BTreeSet<&String> =
                        m_of.keys().chain(s_of.keys()).collect();
                    for n in names {
                        both(format!("{path}[{n}]"), m_of.get(n), s_of.get(n));
                    }
                    if m.iter().map(name_of).ne(s.iter().map(name_of)) && m.len() == s.len() {
                        let order = |a: &[Value]| json!(a.iter().map(name_of).collect::<Vec<_>>());
                        out.push((format!("{path} (order)"), Some(order(m)), Some(order(s))));
                    }
                }
                _ => {
                    for i in 0..m.len().max(s.len()) {
                        both(format!("{path}[{i}]"), m.get(i), s.get(i));
                    }
                }
            }
        }
        _ => out.push((path.to_string(), Some(model.clone()), Some(store.clone()))),
    }
}

/// Every model file under `src/calls/`, by stem.
fn model_files() -> Vec<String> {
    let dir = testkit::manifest_dir().join("src/calls");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.expect("a model file").path())
        .filter(|p| p.extension().is_some_and(|x| x == "rs"))
        .filter_map(|p| Some(p.file_stem()?.to_str()?.to_string()))
        .collect();
    names.sort();
    names
}

/// The argument under which the test program is the comparison itself, on the door's socket.
pub const CHILD: &str = "--store-check";

/// Spawns [`compare`] in an environment holding only what the store and the world read.
pub fn every_store_read_model_answers_as_the_control_store_does() -> Result<(), String> {
    let dir = testkit::TempDir::new("storecheck");
    let sock = dir.path().join("lc.sock");
    let toml = fixture_toml(
        &dir,
        &[
            ("SPIRA_LC_SOCKET", sock.to_str().expect("a path")),
            ("SPIRA_RUNES", r#"["builder"]"#),
            ("SPIRA_SCOPE_LABEL", ""),
        ],
    );
    // The world's roster is its one rune, which takes what the scenario labels.
    let runes = dir.path().join("runes");
    std::fs::create_dir_all(&runes).expect("the runes");
    std::fs::write(runes.join(format!("{RUNE}.rune")), "RUNE_LABELS=spira\n").expect("a rune");
    let out = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .env_clear()
        .env("CARGO_MANIFEST_DIR", testkit::manifest_dir())
        .env("TMPDIR", dir.path())
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_HOME", testkit::manifest_dir().join(".."))
        .env("SPIRA_RUNES_DIR", &runes)
        .arg(CHILD)
        .arg(&sock)
        .output()
        .map_err(|e| e.to_string())?;
    print!("{}", String::from_utf8_lossy(&out.stdout));
    out.status
        .success()
        .then_some(())
        .ok_or_else(|| String::from_utf8_lossy(&out.stderr).into_owned())
}

pub fn compare(sock: &Path) -> Result<(), String> {
    let began = Instant::now();
    let (world, journal) = world();
    let world_ms = began.elapsed().as_millis();

    let began = Instant::now();
    let _door = spira_lc::door::MemoryDoor::serve(sock).expect("the door");
    load(sock, &world);
    set_clock(sock, NOW);
    let store_ms = began.elapsed().as_millis();
    println!("stand-up: world {world_ms} ms, store {store_ms} ms");

    let facts = WorldFacts::new(world.clone(), journal);
    let files = model_files();
    let mut failures = vec![];
    for (name, shapes) in COMPARED {
        match EMPTY_ONLY.iter().find(|(n, _)| n == name) {
            Some((_, rows)) => println!("compared, empty only: {name}: the world holds no {rows}"),
            None => println!("compared: {name}"),
        }
        if !files.iter().any(|f| f == name) {
            failures.push(format!("{name}: no such model file"));
            continue;
        }
        for argv in *shapes {
            let ask = Ask::read("answer", argv.iter().map(|a| Arg::text(a)).collect());
            let model = facts
                .fetch("storecheck", &[ask])
                .map(|f| f.read("answer").expect("a fetched fact").to_string());
            let (model, store) = match (model, call(sock, argv)) {
                (Ok(m), Ok(s)) => (m, s),
                (m, s) => {
                    failures.push(format!("{name} {argv:?}: model {m:?}, store {s:?}"));
                    continue;
                }
            };
            let read = |t: &str| {
                serde_json::from_str::<Value>(t).unwrap_or_else(|_| Value::String(t.into()))
            };
            let mut found = vec![];
            differences("", &read(&model), &read(&store), &mut found);
            for (path, m, s) in found {
                let excused = m.is_some()
                    && s.is_some()
                    && NOT_COMPARED
                        .iter()
                        .any(|(n, field, _)| n == name && path.ends_with(field));
                let unheld = m.is_none()
                    && STORE_ONLY
                        .iter()
                        .any(|(n, field, _)| n == name && path.ends_with(field));
                if !excused && !unheld {
                    let shown = |v: Option<Value>| v.map_or("nothing".into(), |v| v.to_string());
                    let (m, s) = (shown(m), shown(s));
                    failures.push(format!(
                        "{name}.rs {argv:?} at {path}: model {m}, store {s}"
                    ));
                }
            }
        }
    }
    let seq = |argv: &[&str]| -> Result<(Value, Value), String> {
        let ask = Ask::read("answer", argv.iter().map(|a| Arg::text(a)).collect());
        let model = facts.fetch("storecheck", &[ask])?;
        let model = model.read("answer").expect("a fetched fact").to_string();
        let store = call(sock, argv)?;
        let of = |t: &str| {
            let v: Value = serde_json::from_str(t).map_err(|e| format!("{t}: {e}"))?;
            Ok::<_, String>(v["seq"].clone())
        };
        Ok((of(&model)?, of(&store)?))
    };
    let (head, read) = (
        seq(&["event-seq", "--head"])?,
        seq(&["event-seq", "--since", "0"])?,
    );
    if head != read {
        failures.push(format!(
            "event_seq.rs at .seq: --head and --since 0 disagree, (model, store) {head:?} and {read:?}"
        ));
    }
    for (name, path, why) in NOT_COMPARED {
        println!("field not compared: {name} {path}: {why}");
    }
    for (name, path, why) in STORE_ONLY {
        println!("field the model cannot give: {name} {path}: {why}");
    }
    for (name, why) in LEFT_OUT {
        println!("left out: {name}: {why}");
    }
    for file in &files {
        let compared = COMPARED.iter().filter(|(n, _)| n == file).count();
        let left = LEFT_OUT.iter().filter(|(n, _)| n == file).count();
        if compared + left != 1 {
            failures.push(format!(
                "{file}.rs is neither compared nor left out, or is both"
            ));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}
