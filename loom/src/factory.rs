//! `GET /api/factory`: the factory floor as one JSON object. Belts are the states of the bead,
//! batch, ask and mending machines and edges are those machines' own legal moves, so a state
//! added to a machine is a belt here with no change to loom. The tables below hold words only;
//! every number is read.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use cockpit_ops::biasview::BiasRead;
use cockpit_ops::lcview::{self, ClaimView, Kind};
use serde_json::{json, Value};
use spira_store::lc_call::LcClient;
use store_view::Projection;

use crate::waits;

use crate::stuck::num;

pub const MACHINES: [&str; 4] = ["bead", "batch", "ask", "mending"];
const TRANSITION_MACHINES: [&str; 2] = ["bead", "batch"];
const DAY: i64 = 86_400;
/// How far back the retire station's feeders are looked for.
const SEEN_WINDOW: i64 = DAY;

/// The registered config keys a component's queue reads its configured limit from.
pub const LIMIT_KEYS: [&str; 11] = [
    "SPIRA_MAX_LIVE_DWARVES",
    "SPIRA_MAX_DWARVES",
    "SPIRA_STACK_MAX_DEPTH",
    "SPIRA_COLD_PAR",
    "SPIRA_TEST_PAR",
    "SPIRA_CERTIFY_PAR",
    "SPIRA_QUEUE_ROUNDS_MAX",
    "SPIRA_QUEUE_LOCK_WAIT",
    "SPIRA_ROUND_CERTIFY_WALL_SECS",
    "SPIRA_BATCHER_WALL_SECS",
    "SPIRA_BATCHER_STALL_SECS",
];

/// Where each `spira-lc stats` verb is drawn; a verb not named here sits on the control bus.
const VERB_STATIONS: &[(&str, &[&str])] =
    &[("claimable", &["bead.claim"]), ("work", &["bead.build"])];
/// The tsd families read, and where each is drawn; the second is the field that holds the wait.
const TSD_SENSORS: &[(&str, &str, &[&str])] = &[
    ("admission", "waited_secs", &["bead.build"]),
    (
        "cert-pass",
        "capacity_wait_s",
        &["batch.pass", "batch.CI_RUNNING"],
    ),
];
const BUS: &str = "*";
const RELEASE_FEED: &str = "batch.LANDED";
const NO_BATCH_WATCH: &str = "no wait sensor on the batch machine";
/// What the model names that nothing measures: id, where, short, reading.
const BLIND_SPOTS: &[(&str, &[&str], &str, &str)] = &[
    ("miss.birth", &["bead.file"], "arrival rate", "filing writes no event, so the arrival rate into READY cannot be measured"),
    ("miss.session", &["bead.build"], "wait vs work", "cold-slot wait, warm pick and jitter sit inside phase session; nothing separates waiting from working"),
    ("miss.pool", &["bead.cut"], "why not cut", "the pool filter is silent: why a SUBMITTED bead is not in a round is not recorded"),
    ("miss.release", &["bead.unclaim"], "why released", "Release carries no evidence, so why a session ended unsubmitted is not on the row"),
    ("miss.attr", &["batch.eject"], "attribution", "no batch event records attribution; per-member attribution is invisible on the batch machine"),
    ("miss.ctrl", &["batch.pass", "bead.cut"], "controller", "batcher.local controller state (Assembling…Done) lives in a runtime stream with no CLI reader"),
];

#[derive(Clone, Copy)]
struct StationDef {
    id: &'static str,
    lane: &'static str,
    label: &'static str,
    machine: &'static str,
    /// `machine.Event`, or `machine.Event@FROM` for the moves out of one state only.
    events: &'static [&'static str],
    components: &'static [&'static str],
    live: bool,
    creates: Option<&'static str>,
    back: &'static [&'static str],
    signals: &'static [(&'static str, &'static str)],
    /// Draw an input edge only from belts that sent this station an item in the last day.
    seen_only: bool,
}

const fn station(
    id: &'static str,
    lane: &'static str,
    label: &'static str,
    machine: &'static str,
    events: &'static [&'static str],
) -> StationDef {
    StationDef {
        id,
        lane,
        label,
        machine,
        events,
        components: &[],
        live: true,
        creates: None,
        back: &[],
        signals: &[],
        seen_only: false,
    }
}

const STATIONS: &[StationDef] = &[
    StationDef {
        creates: Some("bead.READY"),
        components: &["intent"],
        ..station(
            "bead.file",
            "bead",
            "file",
            "bead.sh · intake.* · concierge",
            &[],
        )
    },
    station(
        "bead.promote",
        "bead",
        "promote",
        "bead.sh",
        &["bead.Promote"],
    ),
    StationDef {
        components: &["dwarf-session", "stack-proposal"],
        ..station(
            "bead.claim",
            "bead",
            "claim",
            "dwarf → spira-lc CAS",
            &["bead.Claim"],
        )
    },
    StationDef {
        components: &[
            "worktree",
            "build-dir",
            "model-session",
            "checks",
            "submit-proof",
        ],
        signals: &[("ask.OPEN", "asks")],
        ..station(
            "bead.build",
            "bead",
            "build + submit",
            "dwarf + work submit broker",
            &[
                "bead.Phase",
                "bead.Renew",
                "bead.Disposition",
                "bead.Submit",
            ],
        )
    },
    StationDef {
        back: &["bead.READY", "bead.REWORK"],
        ..station(
            "bead.unclaim",
            "bead",
            "unclaim / reap",
            "dwarf · dead-holder-reclaim",
            &["bead.Release", "bead.HolderDead"],
        )
    },
    station(
        "bead.finish",
        "bead",
        "persona finish",
        "lane dwarf",
        &["bead.Done"],
    ),
    StationDef {
        components: &["gate-verdict"],
        back: &["bead.REWORK"],
        ..station(
            "bead.gate",
            "bead",
            "tip gate",
            "gate.worker ← landing-start",
            &["bead.GatePass", "bead.GateInfra", "bead.GateNothing"],
        )
    },
    StationDef {
        components: &["base-fetch"],
        ..station(
            "bead.sift",
            "bead",
            "sift",
            "task:sift · 60 s",
            &["bead.Sifted"],
        )
    },
    StationDef {
        back: &["bead.REWORK"],
        ..station(
            "bead.sendback",
            "bead",
            "send back",
            "queue eject --red · concierge",
            &["bead.GateRed", "bead.Reopened"],
        )
    },
    StationDef {
        components: &["round-tree", "base", "queue-lock"],
        creates: Some("batch.OPEN"),
        ..station(
            "bead.cut",
            "bead",
            "round open",
            "queue round open ← batcher.local",
            &["bead.Deliver", "batch.MemberAdded"],
        )
    },
    StationDef {
        back: &["bead.SUBMITTED", "bead.CERTIFIED", "bead.REWORK"],
        ..station(
            "bead.release",
            "bead",
            "release from round",
            "batch cascade · reconciler",
            &["bead.Requeued", "bead.Returned"],
        )
    },
    StationDef {
        components: &["land-lock"],
        ..station(
            "bead.land",
            "bead",
            "land",
            "queue round land ← batcher.local",
            &["bead.Delivered", "batch.FastForward@GREEN"],
        )
    },
    StationDef {
        seen_only: true,
        ..station(
            "bead.retire",
            "bead",
            "retire",
            "concierge · reconciler",
            &[
                "bead.Drop",
                "bead.Supersede",
                "bead.ContentOnBase",
                "bead.Unlanded",
            ],
        )
    },
    StationDef {
        components: &["round-vm", "pass-run"],
        signals: &[("mending.WAITING", "Failed")],
        ..station(
            "batch.pass",
            "batch",
            "pass",
            "round-vm run ← CERTIFY leg",
            &[
                "batch.CiStarted",
                "batch.PassStarted",
                "batch.SuitesStarted",
                "batch.Failed",
            ],
        )
    },
    StationDef {
        signals: &[("bead.release", "members")],
        ..station(
            "batch.abandon",
            "batch",
            "abandon",
            "batcher-cut · reconciler",
            &["batch.Abandon"],
        )
    },
    StationDef {
        components: &["pass-verdict"],
        ..station(
            "batch.verdict",
            "batch",
            "verdict",
            "queue round pass-verdict",
            &["batch.PassGreen", "batch.PassRed", "batch.PassIncomplete"],
        )
    },
    StationDef {
        components: &["attribution"],
        back: &["batch.OPEN"],
        ..station(
            "batch.eject",
            "batch",
            "eject / rebuild",
            "queue round eject ← EJECT",
            &["batch.Eject", "batch.PassRebuilt"],
        )
    },
    station(
        "ask.close",
        "side",
        "answer ask",
        "concierge · close-ask",
        &["ask.Answer", "ask.TakeDefault", "ask.Withdraw"],
    ),
    station(
        "mending.pickup",
        "side",
        "mend pickup",
        "mender dwarf",
        &["mending.Pickup"],
    ),
    station(
        "mending.settle",
        "side",
        "mend settle",
        "queue round mended|return",
        &[
            "mending.Mended",
            "mending.Environment",
            "mending.Flaky",
            "mending.Unsure",
            "mending.Unreached",
            "mending.Return",
            "mending.Expire",
        ],
    ),
    StationDef {
        creates: Some("batch.STAGED"),
        ..station(
            "batch.stage",
            "batch",
            "stage / promote",
            "queue round stage|promote|discard",
            &["batch.Promote", "batch.Discard"],
        )
    },
];

struct QueueDef {
    label: &'static str,
    key: Option<&'static str>,
}

const fn q(label: &'static str) -> QueueDef {
    QueueDef { label, key: None }
}

const fn qk(label: &'static str, key: &'static str) -> QueueDef {
    QueueDef {
        label,
        key: Some(key),
    }
}

struct ComponentDef {
    id: &'static str,
    label: &'static str,
    tag: Option<&'static str>,
    steps: &'static [&'static str],
    queues: &'static [QueueDef],
}

const fn component(
    id: &'static str,
    label: &'static str,
    tag: Option<&'static str>,
    steps: &'static [&'static str],
    queues: &'static [QueueDef],
) -> ComponentDef {
    ComponentDef {
        id,
        label,
        tag,
        steps,
        queues,
    }
}

const COMPONENTS: &[ComponentDef] = &[
    component(
        "intent",
        "intent",
        None,
        &["concierge", "intake.gh", "intake.filings"],
        &[],
    ),
    component(
        "dwarf-session",
        "dwarf session",
        Some("dwf"),
        &[
            "sentinel-call",
            "unit.start",
            "dwarf start",
            "rune-ready → rank",
        ],
        &[
            qk("fleet ceiling", "SPIRA_MAX_LIVE_DWARVES"),
            qk("build-disk limit", "SPIRA_MAX_DWARVES"),
            q("call cadence"),
        ],
    ),
    component(
        "stack-proposal",
        "stack proposal",
        Some("stk"),
        &["spira-claim stack"],
        &[qk("stack_max_depth", "SPIRA_STACK_MAX_DEPTH")],
    ),
    component(
        "worktree",
        "worktree + base",
        Some("wt"),
        &["fetch land ref", "worktree", "fixture + brief"],
        &[],
    ),
    component(
        "build-dir",
        "build directory",
        Some("cold"),
        &[
            "warm pick",
            "cold judge",
            "cold-build slot",
            "jitter",
            "sccache",
        ],
        &[qk("cold-build slot", "SPIRA_COLD_PAR"), q("warm slots")],
    ),
    component(
        "model-session",
        "model session",
        Some("llm"),
        &["claude code, rune model"],
        &[],
    ),
    component(
        "checks",
        "checks verdict",
        Some("chk"),
        &["work checks (clippy, spira-lint)", "work review"],
        &[q("checks budget")],
    ),
    component(
        "submit-proof",
        "submit proof",
        Some("prf"),
        &["broker refusals", "testenv lint", "owed", "proof tiers"],
        &[q("unit pool"), qk("test pool", "SPIRA_TEST_PAR")],
    ),
    component(
        "gate-verdict",
        "gate verdict",
        Some("gate"),
        &["landing-pass enqueue", "gate.worker → gate.sh"],
        &[qk("certify_par", "SPIRA_CERTIFY_PAR")],
    ),
    component(
        "base-fetch",
        "base fetch",
        Some("base"),
        &["task:sift fetch"],
        &[],
    ),
    component(
        "round-tree",
        "round tree",
        Some("tree"),
        &["observe", "select", "fetch base", "assemble"],
        &[
            qk("rounds per repo", "SPIRA_QUEUE_ROUNDS_MAX"),
            q("pool filter"),
        ],
    ),
    component("base", "base commit", Some("sha"), &["land ref"], &[]),
    component(
        "queue-lock",
        "queue lock",
        Some("lck"),
        &["flock, non-blocking"],
        &[qk("queue_lock_wait", "SPIRA_QUEUE_LOCK_WAIT")],
    ),
    component(
        "land-lock",
        "land lock",
        Some("lck"),
        &["queue lock", "lock.activate"],
        &[q("activate lock")],
    ),
    component(
        "round-vm",
        "round VM",
        Some("vm"),
        &["VM acquire", "boot"],
        &[q("VM capacity")],
    ),
    component(
        "pass-run",
        "pass run",
        Some("run"),
        &[
            "release build",
            "lint + fences",
            "tiers",
            "suites",
            "salvage",
        ],
        &[
            qk("round_certify_wall_secs", "SPIRA_ROUND_CERTIFY_WALL_SECS"),
            qk("batcher_wall_secs", "SPIRA_BATCHER_WALL_SECS"),
        ],
    ),
    component(
        "pass-verdict",
        "pass verdict",
        Some("res"),
        &["suite results"],
        &[],
    ),
    component(
        "attribution",
        "attribution verdict",
        Some("attr"),
        &["batcher attribute on a further VM"],
        &[qk("batcher_stall_secs", "SPIRA_BATCHER_STALL_SECS")],
    ),
    component(
        "release-chain",
        "release machine",
        Some("rel"),
        &["build", "cut → accepted", "activate"],
        &[q("lock.activate")],
    ),
    component(
        "publish-pr",
        "publish PR",
        Some("pr"),
        &["queue.step", "publish", "queue verdict"],
        &[q("publish cadence")],
    ),
];

pub type Read = Result<Value, String>;

/// Everything one page needs, read once. A failed read stays an `Err` so `build` can name it.
#[derive(Clone, Debug)]
pub struct Reads {
    pub graphs: BTreeMap<&'static str, Read>,
    pub moves: BTreeMap<&'static str, Read>,
    pub live: Read,
    pub batches: Read,
    pub asks: Read,
    pub mending: Read,
    pub releases: Result<Vec<release::machine::Release>, String>,
    pub limits: BTreeMap<String, String>,
    /// The wait bounds and the snapshot judged against them; the refusal when the bounds are refused.
    pub transitions: Result<(waits::Config, waits::Snapshot), String>,
    pub stats: Read,
    /// The operator's bias with the content its groups are read from; `None` with no bias set.
    pub bias: Result<Option<BiasRead>, String>,
    /// The last 24 h of transitions counted in VictoriaLogs, per (machine, event, from, to).
    pub counts: Result<Vec<Tally>, String>,
    pub tsd: BTreeMap<&'static str, Result<Vec<Value>, String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tally {
    pub machine: String,
    pub event: String,
    pub from: String,
    pub to: String,
    pub n: i64,
}

fn read_counts(url: &str) -> Result<Vec<Tally>, String> {
    let logs = spira_otel::vlogs::Logs::new(url).map_err(|e| e.to_string())?;
    let groups = logs
        .count_groups(
            &spira_otel::vlogs::transitions_window(DAY as u64),
            &["machine", "event", "from", "to"],
        )
        .map_err(|e| e.to_string())?;
    Ok(groups
        .into_iter()
        .map(|(k, n)| Tally {
            machine: k["machine"].clone(),
            event: k["event"].clone(),
            from: k["from"].clone(),
            to: k["to"].clone(),
            n: n as i64,
        })
        .collect())
}

/// What the sensors are read with.
pub struct Sensing {
    pub victorialogs_url: String,
    pub transitions: Result<waits::Config, String>,
    pub tsd_endpoint: Option<String>,
    pub now: i64,
}

async fn read(client: &LcClient, args: &[&str], budget: Duration) -> Read {
    crate::lc_answer_json(client.clone(), args, budget).await
}

/// `args` from the held views when they answer it (a stale view is the read's error, never a
/// fall back to the store), else from the store.
async fn read_held(
    views: Option<&Projection>,
    client: &LcClient,
    args: &[&str],
    budget: Duration,
) -> Read {
    match views.and_then(|v| v.list_answer(args)) {
        Some(held) => held
            .map_err(|e| format!("spira-lc {}: {e}", args.join(" ")))
            .and_then(|t| {
                serde_json::from_str(&t).map_err(|e| format!("spira-lc {}: {e}", args.join(" ")))
            }),
        None => read(client, args, budget).await,
    }
}

async fn read_bias(client: &LcClient, budget: Duration) -> Result<Option<BiasRead>, String> {
    if !read(client, &["bias", "show"], budget).await?.is_object() {
        return Ok(None);
    }
    let answer = read(client, &["claimable"], budget).await?;
    BiasRead::from_claimable(
        &answer.to_string(),
        &cockpit_ops::biasview::RepairLabels::default(),
    )
}

/// Every read the floor is built from, all at once; the lifecycle and round lists come from
/// `views` when the process keeps them.
pub async fn gather(
    client: LcClient,
    views: Option<&Projection>,
    budget: Duration,
    run: &str,
    sensing: &Sensing,
) -> Reads {
    let c = &client;
    let release_dir = std::path::Path::new(run).join("release");
    let releases = async move {
        tokio::task::spawn_blocking(move || release::machine::all(&release_dir))
            .await
            .map_err(|e| format!("release records: {e}"))?
    };
    let observed = async {
        let cfg = sensing.transitions.clone()?;
        let (lc, run, window, releases, cfg_repo, repo_map) = (
            client.at_most(budget),
            std::path::PathBuf::from(run),
            cfg.window_s(),
            cfg.releases.clone(),
            cfg.release_repo.clone(),
            cfg.repo_map.clone(),
        );
        let snap = tokio::task::spawn_blocking(move || {
            let ask = |window: u64, after: u64| -> Result<Value, String> {
                let (window, after) = (window.to_string(), after.to_string());
                let r = lc
                    .call(&["dwell", "--window", &window, "--landed-after", &after])
                    .map_err(|e| e.to_string())?;
                if r.code != 0 {
                    return Err(format!(
                        "exited {}: {}",
                        r.code,
                        r.why().chars().take(300).collect::<String>()
                    ));
                }
                serde_json::from_str(&r.out).map_err(|e| e.to_string())
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            waits::observe(
                &waits::RunFacts::read(&run, &releases),
                &cfg_repo,
                &ask,
                &waits::repo_ancestor(&repo_map, &cfg_repo),
                window,
                spira_config::ticked::status().ok().as_deref(),
                now,
            )
        })
        .await
        .map_err(|e| format!("wait observe: {e}"))?;
        Ok((cfg, snap))
    };
    let counts = {
        let url = sensing.victorialogs_url.clone();
        async move {
            tokio::task::spawn_blocking(move || read_counts(&url))
                .await
                .map_err(|e| format!("victorialogs counts: {e}"))
                .and_then(|r| r)
        }
    };
    let tsd_rows = |family: &'static str| {
        let endpoint = sensing.tsd_endpoint.clone();
        let (from, to) = ((sensing.now - DAY).max(0) as u64, sensing.now.max(0) as u64);
        async move {
            let read = tokio::task::spawn_blocking(move || {
                tsd::store::Reader::new(endpoint.as_deref())
                    .and_then(|r| r.rows_between(family, from, to))
                    .map_err(|e| e.to_string())
            });
            read.await.map_err(|e| e.to_string()).and_then(|r| r)
        }
    };
    let (
        g_bead,
        g_batch,
        g_ask,
        g_mending,
        t_bead,
        t_batch,
        live,
        batches,
        asks,
        mending,
        releases,
        transitions,
        stats,
        counts,
        admission,
        cert_pass,
        bias,
    ) = tokio::join!(
        read(c, &["ops-graph", "--machine", "bead"], budget),
        read(c, &["ops-graph", "--machine", "batch"], budget),
        read(c, &["ops-graph", "--machine", "ask"], budget),
        read(c, &["ops-graph", "--machine", "mending"], budget),
        read(c, &["ops-transitions", "--machine", "bead"], budget),
        read(c, &["ops-transitions", "--machine", "batch"], budget),
        read_held(views, c, &["list", "--live"], budget),
        read_held(views, c, &["list", "--batches"], budget),
        read(c, &["list-asks"], budget),
        read(c, &["mending", "list", "--live"], budget),
        releases,
        observed,
        read(c, &["stats"], budget),
        counts,
        tsd_rows("admission"),
        tsd_rows("cert-pass"),
        read_bias(c, budget),
    );
    Reads {
        graphs: BTreeMap::from([
            ("bead", g_bead),
            ("batch", g_batch),
            ("ask", g_ask),
            ("mending", g_mending),
        ]),
        moves: BTreeMap::from([("bead", t_bead), ("batch", t_batch)]),
        live,
        batches,
        asks,
        mending,
        releases,
        limits: BTreeMap::new(),
        transitions,
        stats,
        bias,
        counts,
        tsd: BTreeMap::from([("admission", admission), ("cert-pass", cert_pass)]),
    }
}

struct Edge {
    machine: &'static str,
    from: String,
    event: String,
    to: String,
}

struct Move {
    machine: &'static str,
    event: String,
    from: String,
    at: i64,
}

struct EventRef<'a> {
    machine: &'a str,
    event: &'a str,
    from: Option<&'a str>,
}

fn event_ref(spec: &str) -> EventRef<'_> {
    let (machine, rest) = spec.split_once('.').unwrap_or(("", spec));
    let (event, from) = match rest.split_once('@') {
        Some((e, f)) => (e, Some(f)),
        None => (rest, None),
    };
    EventRef {
        machine,
        event,
        from,
    }
}

impl EventRef<'_> {
    fn takes(&self, machine: &str, event: &str, from: &str) -> bool {
        self.machine == machine && self.event == event && self.from.is_none_or(|f| f == from)
    }
}

#[derive(Clone)]
struct Item {
    id: String,
    at: String,
    kind: &'static str,
    p: Option<i64>,
    express: bool,
    since: Option<i64>,
    holds: Vec<String>,
    blocked: Option<String>,
    phase: Option<String>,
    repo: Option<String>,
    title: Option<String>,
    verdict: Option<ClaimView>,
    /// Under a bias, the place of the item's group in it and the group's name.
    group: Option<(i64, String)>,
}

impl Item {
    fn parked(&self) -> bool {
        !self.holds.is_empty() || self.blocked.is_some()
    }

    fn json(&self) -> Value {
        let mut item = json!({"id": self.id, "at": self.at, "kind": self.kind, "p": self.p, "express": self.express, "since": self.since,
               "holds": self.holds, "blocked": self.blocked, "phase": self.phase, "repo": self.repo, "title": self.title});
        if let Some((at, name)) = &self.group {
            item["group_at"] = json!(at);
            item["group"] = json!(name);
        }
        item
    }
}

fn text(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

fn rows(v: &Value) -> Vec<&Value> {
    v.as_array().map(|a| a.iter().collect()).unwrap_or_default()
}

fn holds_of(v: &Value) -> Vec<String> {
    let list: Vec<Value> = match v {
        Value::Array(a) => a.clone(),
        Value::String(s) => serde_json::from_str(s).unwrap_or_default(),
        _ => Vec::new(),
    };
    list.iter().filter_map(text).collect()
}

fn bead_items(v: &Value) -> Result<Vec<Item>, String> {
    let mut out = Vec::new();
    for r in rows(v) {
        let (Some(state), Some(id)) = (text(&r["state"]), text(&r["bead_id"])) else {
            continue;
        };
        let verdict = lcview::claim_view(r)?;
        out.push({
            Item {
                id,
                at: format!("bead.{state}"),
                kind: "bead",
                p: num(&r["priority"]),
                express: num(&r["express"]).is_some_and(|e| e != 0)
                    || r["express"].as_bool() == Some(true),
                since: num(&r["since"]),
                holds: holds_of(&r["holds"]),
                blocked: verdict.as_ref().and_then(|c| c.blocker.clone()),
                phase: text(&r["dwarf_phase"]),
                repo: text(&r["repo"]),
                title: text(&r["title"]),
                verdict,
                group: None,
            }
        });
    }
    Ok(out)
}

fn side_item(
    id: String,
    machine: &str,
    state: &str,
    kind: &'static str,
    since: Option<i64>,
    repo: Option<String>,
    title: Option<String>,
) -> Item {
    Item {
        id,
        at: format!("{machine}.{state}"),
        kind,
        p: None,
        express: false,
        since,
        holds: Vec::new(),
        blocked: None,
        phase: None,
        repo,
        title,
        verdict: None,
        group: None,
    }
}

fn batch_items(v: &Value) -> Vec<Item> {
    rows(v)
        .into_iter()
        .filter_map(|r| {
            let members = r["members"].as_array().map_or(0, Vec::len);
            let repo = text(&r["repo"]);
            let title = format!(
                "{} round · pass {} · {members} members",
                repo.as_deref().unwrap_or("?"),
                num(&r["pass"]).unwrap_or(0)
            );
            Some(side_item(
                text(&r["batch_id"])?,
                "batch",
                &text(&r["state"])?,
                "batch",
                num(&r["phase_since"]).or_else(|| num(&r["opened_at"])),
                repo,
                Some(title),
            ))
        })
        .collect()
}

fn ask_items(v: &Value) -> Vec<Item> {
    rows(v)
        .into_iter()
        .filter_map(|r| {
            let title = text(&r["title"]).or_else(|| text(&r["work_bead"]));
            Some(side_item(
                text(&r["ask_id"])?,
                "ask",
                &text(&r["state"])?,
                "ask",
                num(&r["opened_at"]),
                None,
                title,
            ))
        })
        .collect()
}

fn mending_items(v: &Value) -> Vec<Item> {
    rows(v)
        .into_iter()
        .filter_map(|r| {
            let (batch, suite) = (text(&r["batch_id"])?, text(&r["suite"])?);
            let id = format!("{batch}#{}#{suite}", num(&r["pass"]).unwrap_or(0));
            Some(side_item(
                id,
                "mending",
                &text(&r["state"])?,
                "mending",
                num(&r["failed_at"]),
                None,
                Some(suite),
            ))
        })
        .collect()
}

/// Claim order: express, then REWORK, then the group's place in the bias, then priority (unknown last), then oldest first; parked last.
fn claim_order(items: &mut [Item]) {
    items.sort_by(|a, b| {
        let key = |i: &Item| {
            (
                i.parked(),
                !i.express,
                i.at != "bead.REWORK",
                i.group.as_ref().map_or(0, |g| g.0),
                i.p.unwrap_or(i64::MAX),
                i.since.unwrap_or(i64::MAX),
            )
        };
        key(a).cmp(&key(b)).then_with(|| a.id.cmp(&b.id))
    });
}

fn moves(machine: &'static str, v: &Value) -> Vec<Move> {
    rows(&v["events"])
        .into_iter()
        .filter_map(|r| {
            Some(Move {
                machine,
                event: text(&r["event"])?,
                from: text(&r["from_state"])?,
                at: num(&r["at"])?,
            })
        })
        .collect()
}

fn label_of(machine: &str, state: &str) -> String {
    match machine {
        "ask" => format!("ASK {state}"),
        "mending" => format!("MEND {state}"),
        _ => state.to_string(),
    }
}

fn lane_of(machine: &str) -> &'static str {
    match machine {
        "bead" => "bead",
        "batch" => "batch",
        _ => "side",
    }
}

struct Built {
    id: String,
    lane: String,
    label: String,
    machine: String,
    events: Vec<String>,
    components: Vec<String>,
    live: bool,
    creates: Option<String>,
    back: Vec<String>,
    signals: Vec<(String, String)>,
    seen_only: bool,
    legal: Vec<usize>,
}

fn named(def: &StationDef) -> Built {
    Built {
        id: def.id.into(),
        lane: def.lane.into(),
        label: def.label.into(),
        machine: def.machine.into(),
        events: def.events.iter().map(|e| e.to_string()).collect(),
        components: def.components.iter().map(|c| c.to_string()).collect(),
        live: def.live,
        creates: def.creates.map(str::to_string),
        back: def.back.iter().map(|b| b.to_string()).collect(),
        signals: def
            .signals
            .iter()
            .map(|(t, l)| (t.to_string(), l.to_string()))
            .collect(),
        seen_only: def.seen_only,
        legal: Vec::new(),
    }
}

/// Builds the floor from `reads` as of `now`. A failed `ops-graph` is the one read the floor
/// cannot be drawn without; every other failed read is named in `meta.errors` and its numbers are null.
pub fn build(reads: &Reads, now: i64) -> Result<Value, String> {
    build_over(STATIONS, reads, now)
}

fn build_over(table: &[StationDef], reads: &Reads, now: i64) -> Result<Value, String> {
    let mut errors: Vec<String> = Vec::new();

    let mut edges: Vec<Edge> = Vec::new();
    for machine in MACHINES {
        let graph = reads
            .graphs
            .get(machine)
            .ok_or_else(|| format!("ops-graph --machine {machine}: not read"))?;
        let graph = graph
            .as_ref()
            .map_err(|e| format!("ops-graph --machine {machine}: {e}"))?;
        for e in rows(graph) {
            if let (Some(from), Some(event), Some(to)) =
                (text(&e["from"]), text(&e["event"]), text(&e["to"]))
            {
                edges.push(Edge {
                    machine,
                    from,
                    event,
                    to,
                });
            }
        }
    }

    fn note(errors: &mut Vec<String>, what: &str, r: &Read) {
        if let Err(e) = r {
            errors.push(format!("{what}: {e}"));
        }
    }
    note(&mut errors, "list --live", &reads.live);
    let live_items = reads
        .live
        .as_ref()
        .map_err(String::clone)
        .and_then(bead_items);
    if let (Err(e), Ok(_)) = (&live_items, &reads.live) {
        errors.push(format!("list --live: {e}"));
    }
    note(&mut errors, "list --batches", &reads.batches);
    note(&mut errors, "list-asks", &reads.asks);
    note(&mut errors, "mending list --live", &reads.mending);
    for m in TRANSITION_MACHINES {
        match reads.moves.get(m) {
            Some(r) => note(&mut errors, &format!("ops-transitions --machine {m}"), r),
            None => errors.push(format!("ops-transitions --machine {m}: not read")),
        }
    }
    if let Err(e) = &reads.releases {
        errors.push(format!("release records: {e}"));
    }
    if let Err(e) = &reads.counts {
        errors.push(format!("24 h counts: {e}"));
    }
    let tallies: &[Tally] = reads.counts.as_deref().unwrap_or(&[]);
    let counted_24h = reads.counts.is_ok();

    let transitions_ok = |m: &str| reads.moves.get(m).is_some_and(Result::is_ok);
    let mut all_moves: Vec<Move> = Vec::new();
    for m in TRANSITION_MACHINES {
        if let Some(Ok(v)) = reads.moves.get(m) {
            all_moves.extend(moves(m, v));
        }
    }

    // Stations: the table, then one for every event no station names.
    let mut stations: Vec<Built> = table.iter().map(named).collect();
    let named_events: BTreeSet<String> = table
        .iter()
        .flat_map(|s| {
            s.events
                .iter()
                .map(|e| format!("{}.{}", event_ref(e).machine, event_ref(e).event))
        })
        .collect();
    let mut derived: BTreeSet<String> = BTreeSet::new();
    for e in &edges {
        let qualified = format!("{}.{}", e.machine, e.event);
        if !named_events.contains(&qualified) && derived.insert(qualified.clone()) {
            stations.push(Built {
                id: qualified.clone(),
                lane: lane_of(e.machine).into(),
                label: e.event.clone(),
                machine: format!("{} machine", e.machine),
                events: vec![qualified],
                components: Vec::new(),
                live: true,
                creates: None,
                back: Vec::new(),
                signals: Vec::new(),
                seen_only: false,
                legal: Vec::new(),
            });
        }
    }
    for st in &mut stations {
        let refs: Vec<EventRef> = st.events.iter().map(|e| event_ref(e)).collect();
        st.legal = edges
            .iter()
            .enumerate()
            .filter(|(_, e)| refs.iter().any(|r| r.takes(e.machine, &e.event, &e.from)))
            .map(|(i, _)| i)
            .collect();
    }

    let belt_id = |machine: &str, state: &str| format!("{machine}.{state}");
    let mut states: Vec<(&'static str, String)> = Vec::new();
    for e in &edges {
        for s in [&e.from, &e.to] {
            if !states.iter().any(|(m, x)| *m == e.machine && x == s) {
                states.push((e.machine, s.clone()));
            }
        }
    }
    let belt_exists = |id: &str| states.iter().any(|(m, s)| belt_id(m, s) == id);

    let ins = |st: &Built| -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for &i in &st.legal {
            let id = belt_id(edges[i].machine, &edges[i].from);
            if !v.contains(&id) {
                v.push(id);
            }
        }
        v
    };
    let outs = |st: &Built| -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for &i in &st.legal {
            let id = belt_id(edges[i].machine, &edges[i].to);
            if !v.contains(&id) {
                v.push(id);
            }
        }
        if let Some(c) = &st.creates {
            if !v.contains(c) {
                v.push(c.clone());
            }
        }
        v
    };

    // Belts: sources have nothing into them, sinks nothing out, unreachable ones only dead stations in.
    let mut belts: Vec<(String, &'static str, String, String, &'static str)> = Vec::new();
    let mut belts_into_live: BTreeSet<String> = BTreeSet::new();
    let mut belts_into_any: BTreeSet<String> = BTreeSet::new();
    for st in &stations {
        for o in outs(st) {
            belts_into_any.insert(o.clone());
            if st.live {
                belts_into_live.insert(o);
            }
        }
    }
    let with_exit: BTreeSet<String> = edges.iter().map(|e| belt_id(e.machine, &e.from)).collect();
    for (machine, state) in &states {
        let id = belt_id(machine, state);
        let kind = if belts_into_any.contains(&id) && !belts_into_live.contains(&id) {
            "unreachable"
        } else if !belts_into_any.contains(&id) {
            "source"
        } else if !with_exit.contains(&id) {
            "sink"
        } else {
            "belt"
        };
        let lane = if kind == "unreachable" {
            "dead"
        } else {
            lane_of(machine)
        };
        belts.push((id, lane, label_of(machine, state), state.clone(), kind));
    }
    let kind_of = |id: &str| belts.iter().find(|b| b.0 == id).map(|b| b.4);

    // Items, in claim order.
    let mut items: Vec<Item> = Vec::new();
    if let Ok(live) = &live_items {
        items.extend(live.iter().cloned());
    }
    if let Ok(v) = &reads.batches {
        items.extend(batch_items(v));
    }
    if let Ok(v) = &reads.asks {
        items.extend(ask_items(v));
    }
    if let Ok(v) = &reads.mending {
        items.extend(mending_items(v));
    }
    items.retain(|i| kind_of(&i.at) != Some("sink"));
    let bias = reads.bias.as_ref().ok().and_then(Option::as_ref);
    if let Some(b) = bias {
        for i in items.iter_mut().filter(|i| i.kind == "bead") {
            i.group = Some((b.order(&i.id), b.group(&i.id)));
        }
    }
    if let Err(e) = &reads.bias {
        errors.push(format!("bias: {e}"));
    }
    claim_order(&mut items);
    let machine_read_ok = |m: &str| match m {
        "bead" => live_items.is_ok(),
        "batch" => reads.batches.is_ok(),
        "ask" => reads.asks.is_ok(),
        _ => reads.mending.is_ok(),
    };

    // Rounds in flight, as the batch machine's own edges say: those of the watched repo not yet at a terminal belt.
    let open_rounds = reads.transitions.as_ref().ok().map(|_| {
        let mut by: BTreeMap<String, u64> = BTreeMap::new();
        for repo in items
            .iter()
            .filter(|i| i.kind == "batch")
            .filter_map(|i| i.repo.clone())
        {
            *by.entry(repo).or_default() += 1;
        }
        by
    });

    // Belts as JSON.
    let in24h_releases = reads.releases.as_ref().ok().map(|rs| {
        rs.iter()
            .flat_map(|r| r.events.iter())
            .filter(|e| {
                e.to == release::machine::ReleaseState::Activated
                    && e.at as i64 >= now - release::machine::RECENT_S as i64
            })
            .count() as i64
    });
    let mut belts_json: Vec<Value> = Vec::new();
    for (id, lane, label, state, kind) in &belts {
        let machine = id.split_once('.').map_or("", |(m, _)| m);
        let here: Vec<&Item> = items.iter().filter(|i| &i.at == id).collect();
        let counted = *kind != "sink" && machine_read_ok(machine);
        let in24h = (*kind == "sink" && counted_24h).then(|| {
            tallies
                .iter()
                .filter(|t| t.machine == machine && &t.to == state)
                .map(|t| t.n)
                .sum::<i64>()
        });
        let parts = (id == "bead.READY" && counted).then(|| {
            let held = here.iter().filter(|i| !i.holds.is_empty()).count();
            let blocked = here.iter().filter(|i| i.holds.is_empty() && (i.blocked.is_some() || i.verdict.as_ref().is_some_and(|v| v.verdict == Kind::Blocked))).count();
            let claimable = here.iter().filter(|i| i.verdict.as_ref().is_some_and(lcview::claimable)).count();
            let cannot_tell = here.iter().filter(|i| i.verdict.as_ref().is_some_and(|v| v.verdict == Kind::CannotTell)).count();
            json!({"claimable": claimable, "held": held, "blocked": blocked, "cannot_tell": cannot_tell})
        });
        belts_json.push(json!({
            "id": id, "lane": lane, "kind": kind, "label": label, "machine": machine, "state": state,
            "now": counted.then_some(here.len()),
            "oldest_s": counted.then(|| here.iter().filter_map(|i| i.since).min().map(|s| now - s)).flatten(),
            "in24h": in24h, "parts": parts,
        }));
    }
    if belt_exists(RELEASE_FEED) {
        belts_json.push(json!({"id": "rel.ACTIVATED", "lane": "batch", "kind": "offmachine", "label": "RELEASE LIVE", "machine": "release", "state": "ACTIVATED",
            "now": null, "oldest_s": null, "in24h": in24h_releases, "parts": null}));
        belts_json.push(json!({"id": "pub.MERGED", "lane": "batch", "kind": "offmachine", "label": "ON ORIGIN", "machine": "publish", "state": "MERGED",
            "now": null, "oldest_s": null, "in24h": null, "parts": null}));
    }

    // Stations and edges.
    let tally = |refs: &[EventRef], pick: &dyn Fn(&Tally) -> bool| -> Option<i64> {
        counted_24h.then(|| {
            tallies
                .iter()
                .filter(|t| refs.iter().any(|r| r.takes(&t.machine, &t.event, &t.from)) && pick(t))
                .map(|t| t.n)
                .sum()
        })
    };
    let mut stations_json: Vec<Value> = Vec::new();
    let mut edges_json: Vec<Value> = Vec::new();
    let seen_cutoff = now - SEEN_WINDOW;
    for st in &stations {
        let refs: Vec<EventRef> = st.events.iter().map(|e| event_ref(e)).collect();
        let mut inputs = ins(st);
        if st.seen_only && refs.iter().all(|r| transitions_ok(r.machine)) {
            inputs.retain(|b| {
                let (m, s) = b.split_once('.').unwrap_or(("", ""));
                all_moves.iter().any(|mv| {
                    mv.machine == m
                        && mv.from == s
                        && mv.at >= seen_cutoff
                        && refs
                            .iter()
                            .any(|r| r.takes(mv.machine, &mv.event, &mv.from))
                })
            });
        }
        let outputs = outs(st);
        let matched: Vec<&Move> = all_moves
            .iter()
            .filter(|m| refs.iter().any(|r| r.takes(m.machine, &m.event, &m.from)))
            .collect();
        let readable = !refs.is_empty() && refs.iter().any(|r| transitions_ok(r.machine));
        let per24h = if refs.is_empty() {
            None
        } else {
            tally(&refs, &|_| true)
        };
        let last_s = readable
            .then(|| matched.iter().map(|m| m.at).max().map(|at| now - at))
            .flatten();

        let flow_inputs_readable = !inputs.is_empty()
            && inputs
                .iter()
                .all(|b| machine_read_ok(b.split_once('.').map_or("", |(m, _)| m)));
        let wait_s = flow_inputs_readable.then(|| {
            let oldest = items
                .iter()
                .filter(|i| !i.parked() && inputs.contains(&i.at))
                .filter_map(|i| i.since)
                .min();
            oldest.map_or(0, |s| now - s)
        });

        stations_json.push(json!({
            "id": st.id, "lane": st.lane, "label": st.label, "machine": st.machine, "events": st.events,
            "per24h": per24h, "wait_s": wait_s, "last_s": last_s, "live": st.live, "components": st.components,
            "creates": st.creates, "inputs": inputs, "outputs": outputs,
        }));

        let live_kind = |k: &'static str| if st.live { k } else { "dead" };
        for b in &inputs {
            let (m, s) = b.split_once('.').unwrap_or(("", ""));
            let n = tally(&refs, &|t| t.machine == m && t.from == s);
            edges_json.push(
                json!({"from": b, "to": st.id, "n": n, "kind": live_kind("flow"), "label": null}),
            );
        }
        for o in &outputs {
            let (m, s) = o.split_once('.').unwrap_or(("", ""));
            let created = st.creates.as_deref() == Some(o.as_str())
                && !st
                    .legal
                    .iter()
                    .any(|&i| belt_id(edges[i].machine, &edges[i].to) == *o);
            let n = if created {
                None
            } else {
                tally(&refs, &|t| t.machine == m && t.to == s)
            };
            let kind = if st.back.contains(o) {
                live_kind("back")
            } else {
                live_kind("flow")
            };
            edges_json.push(json!({"from": st.id, "to": o, "n": n, "kind": kind, "label": null}));
        }
        for (to, label) in &st.signals {
            edges_json.push(json!({"from": st.id, "to": to, "n": null, "kind": live_kind("signal"), "label": label}));
        }
    }
    if belt_exists(RELEASE_FEED) {
        edges_json.push(json!({"from": RELEASE_FEED, "to": "rel.ACTIVATED", "n": in24h_releases, "kind": "flow", "label": "release"}));
        edges_json.push(json!({"from": RELEASE_FEED, "to": "pub.MERGED", "n": null, "kind": "flow", "label": "publish PR"}));
    }

    let lanes = json!([
        {"id": "bead", "label": "Bead line"},
        {"id": "batch", "label": "Batch line"},
        {"id": "side", "label": "Side loops"},
        {"id": "dead", "label": "Designed, never built"},
    ]);
    let components: Vec<Value> = COMPONENTS
        .iter()
        .map(|c| {
            let queues: Vec<Value> = c
                .queues
                .iter()
                .map(|qd| {
                    let configured = qd
                        .key
                        .and_then(|k| reads.limits.get(k))
                        .map(|v| v.parse::<i64>().map_or_else(|_| json!(v), |n| json!(n)));
                    json!({"label": qd.label, "key": qd.key, "config": configured})
                })
                .collect();
            json!({"id": c.id, "label": c.label, "tag": c.tag, "steps": c.steps, "queues": queues})
        })
        .collect();

    let mut floor = json!({
        "meta": {"now": now, "window_s": DAY, "errors": errors},
        "lanes": lanes,
        "belts": belts_json,
        "stations": stations_json,
        "edges": edges_json,
        "items": items.iter().map(Item::json).collect::<Vec<_>>(),
        "components": components,
        "sensors": sensors(reads, now, open_rounds, &stations, &edges, &|id| belt_exists(id), &|st| outs(st)),
    });
    if let Some(b) = bias {
        floor["bias"] = json!({"line": b.line(now), "caption": b.caption()});
    }
    Ok(floor)
}

struct Sensor {
    id: String,
    kind: &'static str,
    at: Vec<String>,
    status: &'static str,
    short: String,
    reading: String,
    src: &'static str,
    repo: Option<String>,
}

impl Sensor {
    fn new(
        id: impl Into<String>,
        kind: &'static str,
        at: Vec<String>,
        status: &'static str,
        src: &'static str,
    ) -> Sensor {
        Sensor {
            id: id.into(),
            kind,
            at,
            status,
            short: String::new(),
            reading: String::new(),
            src,
            repo: None,
        }
    }

    fn says(mut self, short: impl Into<String>, reading: impl Into<String>) -> Sensor {
        self.short = short.into();
        self.reading = reading.into();
        self
    }

    fn json(&self) -> Value {
        json!({"id": self.id, "kind": self.kind, "at": self.at, "status": self.status, "short": self.short, "reading": self.reading, "src": self.src, "repo": self.repo})
    }
}

fn strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

fn secs(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|x| *x >= 0.0)
}

/// A mean in ms that keeps its fraction under 10, so a fast verb never reads as zero.
fn mean_ms(total: i64, n: i64) -> String {
    let m = total as f64 / n as f64;
    if m >= 10.0 {
        format!("{}", m.round())
    } else {
        format!("{m:.1}")
    }
}

fn tsd_reading(rows: &[Value], wait_field: &str) -> Result<(String, String), String> {
    if rows.is_empty() {
        return Err("no row in the last 24 h".into());
    }
    let waits: Vec<f64> = rows.iter().filter_map(|r| secs(&r[wait_field])).collect();
    if waits.is_empty() {
        return Err(format!(
            "{} rows in the last 24 h, none carrying {wait_field}",
            rows.len()
        ));
    }
    let waited = waits.iter().filter(|w| **w > 0.0).count();
    let at = |p: f64| tsd::query::quantile(&waits, p).map_or(0, |q| q.round() as u64);
    Ok((
        format!("{} in 24 h", rows.len()),
        format!(
            "{} in 24 h · {waited} waited · {wait_field} p50 {} s · p90 {} s",
            rows.len(),
            at(0.5),
            at(0.9)
        ),
    ))
}

/// Every sensor of the floor. Nothing here is a zero that was not read: what cannot be read is
/// BLIND and says why, what is not measured at all is MISSING.
fn sensors(
    reads: &Reads,
    now: i64,
    open_rounds: Option<BTreeMap<String, u64>>,
    stations: &[Built],
    edges: &[Edge],
    belt_exists: &dyn Fn(&str) -> bool,
    outs: &dyn Fn(&Built) -> Vec<String>,
) -> Vec<Value> {
    let mut out: Vec<Sensor> = Vec::new();
    let anywhere = |ids: Vec<String>| {
        if ids.is_empty() {
            vec![BUS.to_string()]
        } else {
            ids
        }
    };
    let at_edge = |machine: &str, from: &str, to: &str| -> Vec<String> {
        anywhere(
            stations
                .iter()
                .filter(|st| {
                    st.legal.iter().any(|&i| {
                        edges[i].machine == machine && edges[i].from == from && edges[i].to == to
                    })
                })
                .map(|st| st.id.clone())
                .collect(),
        )
    };
    let feeders = || {
        anywhere(
            stations
                .iter()
                .filter(|st| st.live && outs(st).iter().any(|o| o == RELEASE_FEED))
                .map(|st| st.id.clone())
                .collect(),
        )
    };

    let row_at = |name: &str| {
        let belt = if name == "ASK" {
            "ask.OPEN".to_string()
        } else {
            format!("bead.{name}")
        };
        if belt_exists(&belt) {
            belt
        } else {
            BUS.to_string()
        }
    };
    let edge_at = |edge: &str| match edge {
        "LANDED→ACTIVATED" => feeders(),
        "ASK→ANSWERED" => at_edge("ask", "OPEN", "ANSWERED"),
        _ => edge.split_once('→').map_or_else(
            || vec![BUS.to_string()],
            |(from, to)| at_edge("bead", from, to),
        ),
    };
    let blind_why = match &reads.transitions {
        Err(e) => Some(e.clone()),
        Ok((_, snap)) if !snap.readable => Some(snap.why.clone()),
        Ok(_) => None,
    };
    if let Some(why) = &blind_why {
        for name in waits::ROWS {
            out.push(
                Sensor::new(
                    format!("wt.{name}"),
                    "transitions",
                    vec![row_at(name)],
                    "BLIND",
                    "waits",
                )
                .says("BLIND", format!("BLIND {name}: {why}")),
            );
        }
        for edge in waits::EDGES {
            out.push(
                Sensor::new(
                    format!("wt.{edge}"),
                    "transitions",
                    edge_at(edge),
                    "BLIND",
                    "waits",
                )
                .says("BLIND", format!("BLIND {edge}: {why}")),
            );
        }
    } else if let Ok((cfg, snap)) = &reads.transitions {
        let now = now.max(0) as u64;
        let mut snap = snap.clone();
        snap.open_rounds = open_rounds.filter(|_| reads.batches.is_ok());
        let snap = &snap;
        let table = waits::table(snap, waits::ALL, now);
        let undated = waits::undated(snap)
            .into_values()
            .collect::<Vec<_>>()
            .join("; ");
        for name in waits::ROWS {
            if name == "ASK" && !undated.is_empty() {
                out.push(
                    Sensor::new(
                        "wt.ASK",
                        "transitions",
                        vec![row_at(name)],
                        "BLIND",
                        "waits",
                    )
                    .says("BLIND", format!("BLIND ASK: {undated}")),
                );
                continue;
            }
            let reading = waits::row_text(name, &table[name]);
            out.push(
                Sensor::new(
                    format!("wt.{name}"),
                    "transitions",
                    vec![row_at(name)],
                    "WAIT",
                    "waits",
                )
                .says(reading.clone(), reading),
            );
        }
        let stalled = waits::stalls(snap, now, cfg);
        for edge in waits::EDGES {
            let at = edge_at(edge);
            let found: Vec<&waits::Stall> = stalled.iter().filter(|s| s.edge == edge).collect();
            if edge == waits::ASK_EDGE && !undated.is_empty() {
                out.push(
                    Sensor::new(
                        format!("wt.{edge}"),
                        "transitions",
                        at.clone(),
                        "BLIND",
                        "waits",
                    )
                    .says("BLIND", format!("BLIND {edge}: {undated}")),
                );
            } else if found.is_empty() {
                out.push(
                    Sensor::new(
                        format!("wt.{edge}"),
                        "transitions",
                        at.clone(),
                        "WAIT",
                        "waits",
                    )
                    .says("WAIT", format!("WAIT {edge}: inside its bound")),
                );
            }
            for s in found {
                let mut sensor = Sensor::new(
                    format!("wt.{edge}:{}", s.scope),
                    "transitions",
                    at.clone(),
                    "STALL",
                    "waits",
                )
                .says(
                    format!("STALL {}", s.scope),
                    format!("STALL {edge} ({}): {}", s.scope, s.evidence),
                );
                sensor.repo = Some(s.scope.clone());
                out.push(sensor);
            }
        }
    }

    match &reads.stats {
        Err(e) => out.push(
            Sensor::new(
                "perf.stats",
                "perf",
                vec![BUS.into()],
                "BLIND",
                "spira-lc stats",
            )
            .says("BLIND", format!("BLIND: {e}")),
        ),
        Ok(stats) => {
            let verbs = stats["verbs"].as_object();
            let mut named = BTreeSet::new();
            for (verb, at) in VERB_STATIONS {
                named.insert(*verb);
                let id = format!("perf.{verb}");
                match verbs
                    .and_then(|v| v.get(*verb))
                    .and_then(|v| Some((num(&v["count"])?, num(&v["total_ms"])?)))
                    .filter(|(n, _)| *n > 0)
                {
                    Some((n, ms)) => out.push(
                        Sensor::new(id, "perf", strings(at), "OK", "spira-lc stats").says(
                            format!("mean {} ms", mean_ms(ms, n)),
                            format!("{n} calls · mean {} ms", mean_ms(ms, n)),
                        ),
                    ),
                    None => out.push(
                        Sensor::new(id, "perf", strings(at), "BLIND", "spira-lc stats").says(
                            "no calls",
                            format!("BLIND: no {verb} call counted since lc-serve started"),
                        ),
                    ),
                }
            }
            for (verb, v) in verbs
                .into_iter()
                .flatten()
                .filter(|(k, _)| !named.contains(k.as_str()))
            {
                if let (Some(n), Some(ms)) =
                    (num(&v["count"]).filter(|n| *n > 0), num(&v["total_ms"]))
                {
                    out.push(
                        Sensor::new(
                            format!("perf.{verb}"),
                            "perf",
                            vec![BUS.into()],
                            "OK",
                            "spira-lc stats",
                        )
                        .says(
                            format!("mean {} ms", mean_ms(ms, n)),
                            format!("{verb}: {n} calls · mean {} ms", mean_ms(ms, n)),
                        ),
                    );
                }
            }
            let writes = &stats["writes"];
            match (
                num(&writes["writes"]),
                num(&writes["commits"]),
                num(&writes["groups"]),
            ) {
                (Some(w), Some(c), Some(g)) => out.push(
                    Sensor::new(
                        "perf.writes",
                        "perf",
                        vec![BUS.into()],
                        "OK",
                        "spira-lc stats",
                    )
                    .says(
                        format!("{w} writes"),
                        format!("{w} writes · {c} commits · {g} groups since lc-serve started"),
                    ),
                ),
                _ => out.push(
                    Sensor::new(
                        "perf.writes",
                        "perf",
                        vec![BUS.into()],
                        "BLIND",
                        "spira-lc stats",
                    )
                    .says("BLIND", "BLIND: stats answered no write counters"),
                ),
            }
        }
    }

    for (family, wait_field, at) in TSD_SENSORS {
        let sensor = Sensor::new(format!("tsd.{family}"), "tsd", strings(at), "OK", "tsd");
        let read = reads
            .tsd
            .get(family)
            .ok_or_else(|| "not read".to_string())
            .and_then(|r| r.clone())
            .and_then(|rows| tsd_reading(&rows, wait_field));
        out.push(match read {
            Ok((short, reading)) => sensor.says(short, format!("{family}: {reading}")),
            Err(e) => Sensor {
                status: "BLIND",
                ..sensor.says("BLIND", format!("BLIND {family}: {e}"))
            },
        });
    }

    let non_terminal: BTreeSet<&str> = edges
        .iter()
        .filter(|e| e.machine == "batch")
        .map(|e| e.from.as_str())
        .collect();
    for state in non_terminal {
        let id = format!("batch.{state}");
        out.push(
            Sensor::new(
                format!("miss.{id}"),
                "missing",
                vec![id],
                "MISSING",
                "(none)",
            )
            .says("no sensor", NO_BATCH_WATCH),
        );
    }
    for (id, at, short, reading) in BLIND_SPOTS {
        out.push(
            Sensor::new(*id, "missing", strings(at), "MISSING", "(none)").says(*short, *reading),
        );
    }
    out.iter().map(Sensor::json).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reads(bias: Result<Option<BiasRead>, String>) -> Reads {
        let empty = || Ok(json!([]));
        let bead = |id: &str, p: i64, since: i64| json!({"bead_id": id, "state": "READY", "priority": p, "since": since, "holds": "[]", "claim_view": {"verdict": "claimable", "runes": ["builder"]}});
        Reads {
            graphs: BTreeMap::from(["bead", "batch", "ask", "mending"].map(|m| (m, empty()))),
            moves: BTreeMap::from(["bead", "batch"].map(|m| (m, empty()))),
            live: Ok(json!([
                bead("sp-rest", 1, 10),
                bead("sp-b", 2, 20),
                bead("sp-a", 3, 30)
            ])),
            batches: empty(),
            asks: empty(),
            mending: empty(),
            releases: Ok(Vec::new()),
            limits: BTreeMap::new(),
            transitions: Err("unread".into()),
            stats: Ok(json!({})),
            bias,
            counts: Err("unread".into()),
            tsd: BTreeMap::new(),
        }
    }

    fn bias() -> BiasRead {
        let content = |id: &str, label: &str| json!({"content": {"id": id, "labels": [label]}});
        let answer = json!({
            "bias": {"rules": ["label:a", "label:b"], "set_by": "ryan", "set_at": 90},
            "beads": [content("sp-rest", "x"), content("sp-b", "b"), content("sp-a", "a")],
        });
        BiasRead::from_claimable(
            &answer.to_string(),
            &cockpit_ops::biasview::RepairLabels::answering(|| Ok(vec![])),
        )
        .unwrap()
        .unwrap()
    }

    fn ids(floor: &Value) -> Vec<&str> {
        floor["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|i| i["id"].as_str())
            .collect()
    }

    #[test_id(th7oete)]
    #[test]
    fn a_bias_orders_the_stations_items_by_group_and_the_page_names_it() {
        let floor = build(&reads(Ok(Some(bias()))), 100).unwrap();
        assert_eq!(ids(&floor), ["sp-a", "sp-b", "sp-rest"]);
        assert_eq!(floor["items"][1]["group"], "label:b");
        assert!(floor["bias"]["line"]
            .as_str()
            .unwrap()
            .starts_with("bias: label:a › label:b › rest"));
        assert!(floor["bias"]["caption"]
            .as_str()
            .unwrap()
            .contains("then group (label:a › label:b › rest)"));
    }

    #[test_id(tmsuo9u)]
    #[test]
    fn an_unread_bias_is_named_in_the_errors_and_leaves_the_floor_as_it_was() {
        let floor = build(&reads(Err("claimable: content unreadable".into())), 100).unwrap();
        let errors = floor["meta"]["errors"].to_string();
        assert!(
            errors.contains("bias: claimable: content unreadable"),
            "{errors}"
        );
        assert!(floor.get("bias").is_none());
        assert_eq!(ids(&floor), ["sp-rest", "sp-b", "sp-a"]);
    }

    #[test_id(tyyfk0w)]
    #[test]
    fn with_no_bias_the_floor_orders_by_priority_and_carries_no_bias_or_group() {
        let floor = build(&reads(Ok(None)), 100).unwrap();
        assert_eq!(ids(&floor), ["sp-rest", "sp-b", "sp-a"]);
        assert!(floor.get("bias").is_none());
        assert!(floor["items"][0].get("group").is_none());
    }
}
