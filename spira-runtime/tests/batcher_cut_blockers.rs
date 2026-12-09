//! A CERTIFIED item whose blocker is finished by the claim rule is cut into a round: a DONE item
//! and a closed rowless decision release it, a CERTIFIED item outside the pool still holds it.
//! A member blocked by a change to the gate's own files waits until the running release carries it.
//! The projection is installed once per process, so each test relies on nextest's own process.

#[macro_use]
extern crate spira_test_id;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use batcher_cut::io::{self, Env, Hypervisor, Land, Repo};
use serde_json::{json, Value};
use spira_runtime::tasks::a::batcher_forge;
use spira_store::lc_call::{LcClient, Reply, Transport};
use store_view::Projection;

struct Store {
    rows: Vec<Value>,
    items: Vec<Value>,
}

impl Transport for Store {
    fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
        let ok = |out: String| {
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        };
        let named = |flag: &str| {
            argv.iter()
                .position(|a| a == flag)
                .map(|i| argv[i + 1].clone())
        };
        match argv[0].as_str() {
            "rc" => ok(json!({ "ok": { "items": [], "list_rev": 5 } }).to_string()),
            "list" if argv.iter().any(|a| a == "--batches") => ok("[]".into()),
            "list" => {
                let ids = named("--ids");
                let states = named("--state");
                let rows: Vec<&Value> = self
                    .rows
                    .iter()
                    .filter(|r| {
                        ids.as_ref().is_none_or(|ids| {
                            ids.split(',').any(|i| Some(i) == r["bead_id"].as_str())
                        })
                    })
                    .filter(|r| {
                        states
                            .as_ref()
                            .is_none_or(|s| s.split(',').any(|s| Some(s) == r["state"].as_str()))
                    })
                    .collect();
                ok(serde_json::to_string(&rows).unwrap())
            }
            "watch" => {
                let held = argv.windows(2).any(|w| w[0] == "--wait-ms" && w[1] != "0");
                if held {
                    loop {
                        std::thread::park();
                    }
                }
                ok(json!({ "progress_rev": 5 }).to_string())
            }
            "content" => ok("[]".into()),
            "plan" if argv.get(1).map(String::as_str) == Some("edges") => {
                ok(json!({ "edges": [] }).to_string())
            }
            "plan" => {
                let ids = named("--ids").unwrap_or_default();
                let items: Vec<&Value> = self
                    .items
                    .iter()
                    .filter(|i| ids.split(',').any(|id| Some(id) == i["id"].as_str()))
                    .collect();
                ok(json!({ "watermark": 1, "items": items }).to_string())
            }
            other => Err(format!("unscripted {other}")),
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn row(id: &str, state: &str, tip: &str, stack: &str) -> Value {
    json!({ "bead_id": id, "state": state, "tip": tip, "holds": "[]", "express": "0", "repo": "alpha", "stack": stack, "updated_at": 4_000_000_000_i64 })
}

fn env(dir: &Path) -> Env {
    Env {
        lc_rows: Default::default(),
        home: dir.to_path_buf(),
        run: dir.join("run"),
        queue_dir: dir.join("queue"),
        forge: "forge".into(),
        tsd_bin: None,
        round_vm: "round-vm".into(),
        queue_bin: "queue".into(),
        rebase_stale_bin: "rebase-stale".into(),
        testenv_bin: "testenv".into(),
        gate_bin: "gate".into(),
        test_registry_bin: None,
        round_slots: None,
        hypervisor: Hypervisor {
            host_mib: 0,
            round_vm_mib: 0,
            runner_mib: 0,
        },
        poll: Duration::from_secs(1),
        maxpar: 1,
        wall_secs: 1,
        stall_secs: 1,
        git_name: "t".into(),
        git_email: "t@t".into(),
        lc_bin: None,
        lc_timeout: 1,
        verdicts: dir.join("verdicts"),
        land_lock_attempts: 1,
        land_lock_wait: Duration::from_secs(1),
        orphan_redrive_after: 1,
        pause_lift_after: 1,
        round_slack: 1,
        land_unpause: None,
        bus: spira_pub::report::Bus::Off,
        results_retention: spira_config::results_retention::Retention {
            keep_days: 7,
            max: 50,
            rounds_keep: 100,
        },
        commit: Err("no release".into()),
        repo: Err("no release".into()),
    }
}

fn with_repo(mut r: Value, repo: &str) -> Value {
    r["repo"] = json!(repo);
    r
}

/// A repo whose `gate.steps` owns `owned/`: landed changes to it (one inside the release at
/// `commit`, one after it) and pool branches that do and do not touch it.
fn gamma_repo(
    dir: &Path,
) -> (
    String,
    std::collections::BTreeMap<String, String>,
    (String, String, String),
) {
    std::fs::create_dir(dir).unwrap();
    let commit = |msg: &str| {
        git(
            dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-am",
                msg,
            ],
        )
    };
    let touch = |path: &str| {
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.join(path), path).unwrap();
        git(dir, &["add", path]);
    };
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("gate.steps"), "step true\nown owned/\n").unwrap();
    git(dir, &["add", "gate.steps"]);
    commit("base");
    let land = |name: &str, path: &str| {
        git(dir, &["checkout", "-q", "-b", name, "main"]);
        touch(path);
        commit(name);
        let tip = git(dir, &["rev-parse", "HEAD"]);
        git(dir, &["checkout", "-q", "main"]);
        git(
            dir,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "merge",
                "-q",
                "--no-ff",
                "-m",
                name,
                name,
            ],
        );
        tip
    };
    let inside = land("l-in", "owned/in");
    let release = git(dir, &["rev-parse", "HEAD"]);
    let outside = land("l-out", "owned/out");
    touch("owned/ff");
    commit("l-ff");
    let fast_forwarded = git(dir, &["rev-parse", "HEAD"]);
    let mut tips = std::collections::BTreeMap::new();
    for (id, path) in [
        ("b-own", Some("owned/b")),
        ("b-free", Some("free/b")),
        ("a-own", None),
        ("a-free", None),
        ("a-lo", None),
        ("a-li", None),
        ("a-ff", None),
        ("a-bt", None),
        ("a-t0", None),
        ("a-dn", None),
        ("c-one", Some("free/c1")),
        ("c-two", Some("free/c2")),
        ("c-three", Some("free/c3")),
    ] {
        git(
            dir,
            &["checkout", "-q", "-b", &format!("spira/{id}"), "main"],
        );
        if let Some(path) = path {
            touch(path);
            commit(id);
        }
        tips.insert(id.to_string(), git(dir, &["rev-parse", "HEAD"]));
    }
    git(dir, &["checkout", "-q", "main"]);
    (release, tips, (outside, inside, fast_forwarded))
}

fn item(id: &str, issue_type: &str, status: &str, blocker: Option<&str>) -> Value {
    let deps: Vec<Value> = blocker
        .iter()
        .map(|b| json!({ "depends_on_id": b, "type": "blocks" }))
        .collect();
    json!({ "id": id, "title": "t", "priority": 2, "description": "d", "notes": "", "issue_type": issue_type, "status": status, "dependencies": deps })
}

/// Installs `store` as the process's projection and waits for its watch to start.
fn install(store: Store) -> impl Sized {
    let frozen = Arc::new(Mutex::new(std::time::Instant::now()));
    let views = Projection::new(
        LcClient::over(Arc::new(store), true),
        Duration::from_secs(30),
        Arc::new(move || *frozen.lock().unwrap()),
    );
    let watch = spira_runtime::store::run(views).expect("the first install stands");
    let installed = store_view::shared().unwrap();
    // clock-safe: a cap on the wait for the watch thread to start
    for _ in 0..6000 {
        if installed.watching() {
            break;
        }
        // clock-safe: a poll interval under that cap
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(installed.watching());
    watch
}

#[test_id(tvhh0mz)]
#[test]
fn a_certified_item_blocked_by_a_finished_item_is_cut_and_one_blocked_by_a_certified_item_outside_the_pool_is_left_out(
) {
    let dir = testkit::TempDir::new("batcher-cut-blockers");
    let repo_dir = dir.path().join("alpha");
    std::fs::create_dir(&repo_dir).unwrap();
    git(&repo_dir, &["init", "-q", "-b", "main"]);
    git(
        &repo_dir,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let tip = git(&repo_dir, &["rev-parse", "HEAD"]);
    for id in ["sp-done", "sp-dec", "sp-live", "sp-weird"] {
        git(&repo_dir, &["branch", &format!("spira/sp-on-{id}")]);
    }
    let other = row("sp-other", "CERTIFIED", "t9", "{}");
    let other = Value::Object(
        other
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    if k == "repo" {
                        json!("beta")
                    } else {
                        v.clone()
                    },
                )
            })
            .collect(),
    );
    let gamma = dir.path().join("gamma");
    let (gamma_commit, gamma_tips, landed) = gamma_repo(&gamma);
    let mut gamma_rows: Vec<Value> = [
        "b-own", "a-own", "b-free", "a-free", "a-lo", "a-li", "a-ff", "a-bt", "a-t0", "a-dn",
        "c-one", "c-two", "c-three",
    ]
    .iter()
    .map(|id| with_repo(row(id, "CERTIFIED", &gamma_tips[*id], "{}"), "gamma"))
    .collect();
    for (id, sha) in [
        ("l-out", &landed.0),
        ("l-in", &landed.1),
        ("l-ff", &landed.2),
    ] {
        let mut r = with_repo(row(id, "LANDED", sha, "{}"), "gamma");
        r["reason"] = json!(format!("merge-tree:{sha}"));
        gamma_rows.push(r);
    }
    gamma_rows.push(with_repo(
        row("l-beta", "LANDED", &"b".repeat(40), "{}"),
        "beta",
    ));
    gamma_rows.push(with_repo(row("l-t0", "LANDED", "t0", "{}"), "gamma"));
    gamma_rows.push(with_repo(row("d-done", "DONE", "t0", "{}"), "gamma"));
    let gamma_items = vec![
        item("b-own", "task", "open", None),
        item("b-free", "task", "open", None),
        item("a-own", "task", "open", Some("b-own")),
        item("a-free", "task", "open", Some("b-free")),
        item("a-lo", "task", "open", Some("l-out")),
        item("a-li", "task", "open", Some("l-in")),
        item("a-ff", "task", "open", Some("l-ff")),
        item("a-bt", "task", "open", Some("l-beta")),
        item("a-t0", "task", "open", Some("l-t0")),
        item("a-dn", "task", "open", Some("d-done")),
        item("c-one", "task", "open", None),
        item("c-two", "task", "open", Some("c-one")),
        item("c-three", "task", "open", Some("c-two")),
    ];
    let mut store = Store {
        rows: vec![
            row(
                "sp-on-sp-done",
                "CERTIFIED",
                &tip,
                "{\"sp-done\":\"t0\",\"sp-dec\":\"t0\"}",
            ),
            row("sp-on-sp-weird", "CERTIFIED", &tip, "{}"),
            row("sp-weird", "UNHEARD-OF", "t0", "{}"),
            row("sp-on-sp-dec", "CERTIFIED", &tip, "{}"),
            row("sp-on-sp-live", "CERTIFIED", &tip, "{}"),
            row("sp-done", "DONE", "t0", "{}"),
            other,
        ],
        items: vec![
            item("sp-on-sp-done", "task", "open", Some("sp-done")),
            item("sp-on-sp-dec", "task", "open", Some("sp-dec")),
            item("sp-on-sp-live", "task", "open", Some("sp-other")),
            item("sp-on-sp-weird", "task", "open", Some("sp-weird")),
            item("sp-dec", "decision", "closed", None),
        ],
    };
    let delta_dir = repo_dir.clone();
    let delta = |id: &str| with_repo(row(id, "SUBMITTED", &tip, "{}"), "delta");
    let mut marked = delta("sp-marked");
    marked["reason"] = json!("gate-certifies-nothing");
    git(&delta_dir, &["branch", "spira/sp-marked"]);
    store.rows.extend([marked, delta("sp-unmarked")]);
    store.items.push(item("sp-marked", "task", "open", None));
    store.rows.extend(gamma_rows);
    store.items.extend(gamma_items);
    let _watch = install(store);

    let env = env(dir.path());
    let repo = Repo {
        name: "alpha".into(),
        path: repo_dir,
        base: "main".into(),
        forge: "forge".into(),
        land: Land::Local,
    };
    let (pool, left) = io::certified_pool_left_out(&env, &repo).expect("the pool reads");
    let (cut, refusals) = batcher::core::refuse_blocked(pool);
    let tips = cut.iter().map(|m| (m.id.clone(), m.tip.clone())).collect();
    let left = io::cut_left_out(left, &tips, &refusals);

    let mut cut_ids: Vec<&str> = cut.iter().map(|m| m.id.as_str()).collect();
    cut_ids.sort();
    assert_eq!(
        cut_ids,
        ["sp-on-sp-dec", "sp-on-sp-done"],
        "a DONE blocker and a closed rowless decision release their dependents"
    );
    assert!(
        cut.iter().all(|m| m.stack.is_empty()),
        "finished prerequisites sequence nothing: {cut:?}"
    );
    let mut refused: Vec<(&str, &str)> = refusals
        .iter()
        .map(|r| (r.id.as_str(), r.blocker.as_str()))
        .collect();
    refused.sort();
    assert_eq!(
        refused,
        [
            ("sp-on-sp-live", "sp-other"),
            ("sp-on-sp-weird", "sp-weird")
        ],
        "a state the machine does not know stays live"
    );
    assert!(
        left.iter().any(|l| l.id == "sp-on-sp-live"
            && l.cause
                == io::Cause::Blocked {
                    dep: "sp-other".into()
                }),
        "{left:?}"
    );

    let forge = Repo {
        name: "delta".into(),
        path: delta_dir,
        base: "main".into(),
        forge: "forge".into(),
        land: Land::Forge,
    };
    let read = batcher_forge::edge::pool_snapshot(&env, &forge).expect("the forge pool reads");
    assert_eq!(
        read.pool
            .iter()
            .map(|m| (m.id.as_str(), m.state.as_str()))
            .collect::<Vec<_>>(),
        [("sp-marked", "SUBMITTED")]
    );
    assert_eq!(
        read.left_out
            .iter()
            .map(|l| (l.id.as_str(), l.cause.clone()))
            .collect::<Vec<_>>(),
        [("sp-unmarked", io::Cause::Uncertified)]
    );

    let mut env = env;
    env.commit = Ok(gamma_commit);
    env.repo = Ok("gamma".into());
    let repo = Repo {
        name: "gamma".into(),
        path: gamma,
        base: "main".into(),
        forge: "forge".into(),
        land: Land::Local,
    };
    let (pool, left) = io::certified_pool_left_out(&env, &repo).expect("the pool reads");
    let mut pooled: Vec<&str> = pool.iter().map(|m| m.id.as_str()).collect();
    pooled.sort();
    assert_eq!(
        pooled,
        ["a-bt", "a-dn", "a-free", "a-li", "b-free", "b-own", "c-one", "c-three", "c-two"],
        "a blocker touching no owned path rides with its dependant, a change the release carries is in force; the rest wait: {left:?}"
    );
    for (id, dep) in [("a-own", "b-own"), ("a-lo", "l-out"), ("a-ff", "l-ff")] {
        assert!(
            left.iter()
                .any(|l| l.id == id && l.cause == io::Cause::NotInForce { dep: dep.into() }),
            "{id}: {left:?}"
        );
    }
    assert_eq!(
        left.iter().find(|l| l.id == "a-own").unwrap().tag(),
        "blocked-not-in-force"
    );
    let unread = left
        .iter()
        .find(|l| l.id == "a-t0")
        .expect("a tip that is no sha is unread");
    assert!(
        matches!(&unread.cause, io::Cause::BlockerUnjudged { dep, .. } if dep == "l-t0"),
        "{unread:?}"
    );
    assert_eq!(unread.tag(), "in-force-unread");
    assert!(
        unread.line("gamma").contains("no full-sha tip"),
        "{}",
        unread.line("gamma")
    );

    env.repo = Ok("elsewhere".into());
    let (pool, _) = io::certified_pool_left_out(&env, &repo).expect("the pool reads");
    assert!(
        pool.iter().any(|m| m.id == "a-own"),
        "a release of another repo says nothing about this one's own files"
    );
    env.repo = Err("unreadable".into());
    let (_, left) = io::certified_pool_left_out(&env, &repo).expect("the pool reads");
    let own = left
        .iter()
        .find(|l| l.id == "a-own")
        .expect("an unreadable release leaves the dependent out");
    assert!(
        matches!(&own.cause, io::Cause::InForceUnread { dep, error } if dep == "b-own" && error.contains("unreadable")),
        "{own:?}"
    );
}

#[test_id(tnjfw1b)]
#[test]
fn a_member_whose_landed_blocker_has_no_tip_is_cut_or_left_out_by_what_its_landing_proof_names() {
    let dir = testkit::TempDir::new("batcher-cut-proofs");
    let gamma = dir.path().join("gamma");
    let (release, tips, (outside, inside, _)) = gamma_repo(&gamma);
    let members = [("a-li", "u-in"), ("a-lo", "u-out"), ("a-ff", "u-none")];
    let mut rows: Vec<Value> = members
        .iter()
        .map(|(id, _)| with_repo(row(id, "CERTIFIED", &tips[*id], "{}"), "gamma"))
        .collect();
    for (id, reason) in [
        ("u-in", format!("merge-tree:{inside}")),
        ("u-out", format!("ancestry:{outside}")),
        ("u-none", "ungated:someone".to_string()),
    ] {
        let mut r = with_repo(row(id, "LANDED", "", "{}"), "gamma");
        r["reason"] = json!(reason);
        rows.push(r);
    }
    rows.push(with_repo(row("u-gone", "REWORK", "", "{}"), "gamma"));
    rows.push(with_repo(row("u-two", "LANDED", "", "{}"), "gamma"));
    let mut items: Vec<Value> = members
        .iter()
        .map(|(id, dep)| item(id, "task", "open", Some(dep)))
        .collect();
    items[2]["dependencies"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "depends_on_id": "u-two", "type": "blocks" }));
    let _watch = install(Store { rows, items });

    let broker = testkit::broker::Broker::up();
    let mut sub = testkit::broker::Subscriber::to(broker.socket(), &["watch/#"]);
    std::fs::write(dir.path().join("bead.sh"), "exit 0\n").unwrap();
    let mut env = env(dir.path());
    env.commit = Ok(release);
    env.repo = Ok("gamma".into());
    env.bus = spira_pub::report::Bus::At(broker.socket().to_path_buf());
    let retain = |topic: &str, value: Option<&Value>| {
        spira_pub::report::Reporter {
            bus: env.bus.clone(),
            name: "fixture".into(),
        }
        .retain(topic, value)
        .map_err(|e| e.to_string())
    };
    spira_pub::unjudged::raise(&retain, &env.run, "gamma", "u-gone", 1).unwrap();
    assert_eq!(sub.recv().topic, "watch/in-force/u-gone");

    let repo = Repo {
        name: "gamma".into(),
        path: gamma,
        base: "main".into(),
        forge: "forge".into(),
        land: Land::Local,
    };
    let (pool, left) = io::certified_pool_left_out(&env, &repo).expect("the pool reads");
    assert_eq!(
        pool.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["a-li"],
        "the release contains the proof commit: {left:?}"
    );
    let line = |id: &str| left.iter().find(|l| l.id == id).unwrap().line("gamma");
    let tag = |id: &str| left.iter().find(|l| l.id == id).unwrap().tag();
    assert_eq!(tag("a-lo"), "blocked-not-in-force");
    assert!(
        line("a-lo").contains(&format!(
            "a release containing {outside} becoming active readmits it"
        )),
        "{}",
        line("a-lo")
    );
    assert_eq!(tag("a-ff"), "in-force-unread");
    for dep in ["u-none", "u-two"] {
        assert!(
            line("a-ff").contains(&format!("--carried {dep} --evidence <text>")),
            "{}",
            line("a-ff")
        );
    }

    retain("watch/fixture/read", Some(&json!(1))).unwrap();
    assert_eq!(
        sub.recv().topic,
        "watch/fixture/read",
        "reading the pool writes nothing: a probe runs where no effect may"
    );
    assert_eq!(io::conditions_over(&env, &repo), ["u-gone"]);

    assert_eq!(io::announce_left_out(&env, &repo, &left), 0);
    let cleared = sub.recv();
    assert_eq!(
        (cleared.topic.as_str(), cleared.payload.len()),
        ("watch/in-force/u-gone", 0),
        "a blocker that left LANDED has its condition cleared"
    );
    assert_eq!(sub.recv().topic, "watch/in-force/u-none");
    assert_eq!(sub.recv().topic, "watch/in-force/u-two");
    assert_eq!(io::announce_left_out(&env, &repo, &left), 0);
    retain("watch/fixture/marker", Some(&json!(1))).unwrap();
    assert_eq!(
        sub.recv().topic,
        "watch/fixture/marker",
        "a second cut raises nothing new"
    );
}
