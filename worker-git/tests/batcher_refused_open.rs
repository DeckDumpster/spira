//! A forge batch refused for one member's commits: the open names that member, its send-back
//! leaves it in REWORK, and a refusal naming none reaches the Concierge's mail.

#[macro_use]
extern crate spira_test_id;

use std::path::Path;
use std::sync::Arc;

use deciders::batcher_local::Leg;
use runtime::ports::VirtualClock;
use testkit::lc_store::LcStore;
use worker_git::batcher_forge as forge;

fn git(dir: &Path, args: &[&str]) -> String {
    let o = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// A CERTIFIED bead `id` whose branch holds one commit of each of `subjects` on main.
fn member(store: &LcStore, repo: &Path, id: &str, subjects: &[&str]) -> (String, String) {
    git(
        repo,
        &["checkout", "-q", "-b", &format!("spira/{id}"), "main"],
    );
    for (n, subject) in subjects.iter().enumerate() {
        let file = format!("{id}-{n}");
        std::fs::write(repo.join(&file), subject).unwrap();
        git(repo, &["add", &file]);
        git(repo, &["commit", "-q", "-m", subject]);
    }
    let tip = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    store.ok(&[
        "create-bead",
        id,
        "--repo",
        "spira",
        "--submitted-tip",
        &tip,
    ]);
    let row: serde_json::Value = serde_json::from_str(&store.ok(&["show", id])).unwrap();
    let version = row["bead"]["version"].as_str().unwrap().to_string();
    let pass = format!(r#"{{"GatePass":{{"tip":"{tip}","gate_key":"g1"}}}}"#);
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "SUBMITTED",
        "--version",
        &version,
        "--actor",
        "gate",
        "--kind",
        &pass,
    ]);
    (id.to_string(), tip)
}

#[test_id(tq8v3hd)]
#[test]
fn a_member_carrying_a_non_members_commits_is_named_and_sent_back_to_rework() {
    let dir = testkit::TempDir::new("refused-open");
    let repo_path = dir.join("checkout");
    std::fs::create_dir_all(&repo_path).unwrap();
    git(&repo_path, &["init", "-q", "-b", "main"]);
    git(&repo_path, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = git(&repo_path, &["rev-parse", "HEAD"]);
    std::fs::create_dir_all(dir.join("release/bin")).unwrap();
    let built = |tool: &str| match tool {
        "tsd-write" => testkit::built_beside(
            &testkit::manifest_dir().join("../tsd"),
            &std::env::current_exe().unwrap(),
            tool,
        ),
        _ => testkit::bin_exe(tool),
    };
    for tool in [
        "queue",
        "rebase-stale",
        "testenv",
        "gate",
        "tsd-write",
        "spira-lc",
        "round-vm",
    ] {
        std::os::unix::fs::symlink(built(tool), dir.join("release/bin").join(tool)).unwrap();
    }
    let path = |name: &str| dir.join(name).display().to_string();
    let kinds = testkit::manifest_dir().join("../spira/mail/kinds");
    let store = LcStore::serving_with(
        "refused-open-store",
        &[
            ("SPIRA_QUEUE_DIR", &path("queue")),
            ("SPIRA_HOME_REPO", "spira"),
            ("SPIRA_MAIL", &path("mail")),
            ("SPIRA_MAIL_KINDS", &kinds.display().to_string()),
        ],
    );
    let members = vec![
        member(&store, &repo_path, "sp-aaa", &["sp-aaa: one"]),
        member(&store, &repo_path, "sp-bbb", &["sp-bbb: two"]),
        member(
            &store,
            &repo_path,
            "sp-ccc",
            &["sp-stray: not ours", "sp-ccc: three"],
        ),
    ];
    git(&repo_path, &["checkout", "-q", "-b", "round", "main"]);
    for (id, tip) in &members {
        git(
            &repo_path,
            &["merge", "-q", "--no-ff", "-m", &format!("merge {id}"), tip],
        );
    }

    let _guard = testkit::env(&[
        ("SPIRA_TOML", store.toml().to_str()),
        ("SPIRA_RELEASE", dir.join("release").to_str()),
    ]);
    let env = worker_git::Env::pinned(Arc::new(VirtualClock::new(0)), None).unwrap();
    let ports = env.batcher();
    let mut io = (ports.env)().unwrap();
    let repo = batcher_cut::io::Repo {
        name: "spira".into(),
        path: repo_path.clone(),
        base: "main".into(),
        forge: dir.join("no-forge"),
        land: batcher_cut::io::Land::Local,
    };
    let leg = Leg {
        members: members.clone(),
        base,
        wt: repo_path.display().to_string(),
        ..Leg::on("spira")
    };
    let refused = forge::open_pr(&io, &repo, &leg).unwrap().refused.unwrap();
    assert!(refused.why.contains("sp-stray"), "{}", refused.why);
    assert_eq!(refused.carriers.keys().collect::<Vec<_>>(), ["sp-ccc"]);
    assert!(refused.carriers["sp-ccc"].contains("sp-stray"));

    assert_eq!(batcher_cut::io::OPEN_REFUSED_EXIT, queue::ops::OPEN_REFUSED);
    for (code, recurs) in [(queue::ops::OPEN_REFUSED, true), (queue::ops::FAIL, false)] {
        io.queue_bin = dir.join(format!("queue-{code}"));
        testkit::write_exe(&io.queue_bin, &format!("#!/bin/sh\nexit {code}\n"));
        let failed = batcher_cut::io::batch_open(&io, &repo, &members, "h", "").unwrap_err();
        assert_eq!(failed.recurs, recurs, "exit {code}");
    }

    let back = Leg {
        bead: "sp-ccc".into(),
        why: refused.carriers["sp-ccc"].clone(),
        members: vec![members[2].clone()],
        ..Leg::on("spira")
    };
    forge::withdraw(&ports, &serde_json::to_string(&back).unwrap()).unwrap();
    let row: serde_json::Value = serde_json::from_str(&store.ok(&["show", "sp-ccc"])).unwrap();
    assert_eq!(row["bead"]["state"], "REWORK", "{row}");
    let facts = store.ok(&["fact", "list", "sp-ccc"]);
    assert!(facts.contains("sp-stray"), "{facts}");

    let told = Leg {
        members,
        why: refused.why,
        ..Leg::on("spira")
    };
    let mail = mail::env::Env::load().unwrap().for_concierge();
    let delivered = forge::tell(&mail, &serde_json::to_string(&told).unwrap()).unwrap();
    let said = std::fs::read_to_string(delivered).unwrap();
    assert!(
        said.contains("sp-stray") && said.contains("sp-aaa"),
        "{said}"
    );

    let held = |why: &str| Leg {
        why: why.into(),
        ..Leg::on("spira")
    };
    let raised = || {
        store.ok(&[
            "condition",
            "list",
            "--owner",
            "batcher",
            "--status",
            "True",
        ])
    };
    let failed = serde_json::to_string(&held("fetch: Unable to create 'x.lock'")).unwrap();
    forge::condition(&ports, &failed).unwrap();
    assert!(raised().contains("x.lock"), "{}", raised());
    let opened = serde_json::to_string(&held("")).unwrap();
    forge::condition(&ports, &opened).unwrap();
    assert!(!raised().contains("x.lock"), "{}", raised());
}
