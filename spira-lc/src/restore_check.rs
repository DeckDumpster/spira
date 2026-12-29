//! `admin-restore check [--apply]`: every live item's recorded tip looked up in its repository.
//! Without `--apply` it reads every repository and changes nothing. With it, only what a restore
//! left to look up: an item whose commit is missing, and every item built on one, starts again.
//! It runs in the caller's process, never lc-serve: it needs git.

use std::collections::{BTreeMap, BTreeSet};

use lifecycle::batch::BatchState;
use lifecycle::bead::{BeadEventKind, BeadState};
use serde_json::{json, Value};

use crate::callers::Machine;
use crate::{CANNOT_TELL, REFUSED};

const USAGE: &str = "usage: spira-lc admin-restore check [--apply]";
const ACTOR: &str = "restore-check";

/// What the check reads and tells outside the machine.
pub trait Ground {
    fn home_repo(&self) -> Result<String, String>;
    /// Those of `tips` that `repo` does not hold; `Err` when the repository cannot be read.
    fn missing(&self, repo: &str, tips: &[&str]) -> Result<BTreeSet<String>, String>;
    fn tell(&mut self, subject: &str, body: &str) -> Result<(), String>;
}

struct Item {
    id: String,
    state: BeadState,
    tip: Option<String>,
    repo: String,
    stack: BTreeSet<String>,
    depth: u64,
}

fn call(m: &mut dyn Machine, args: &[&str]) -> Result<String, String> {
    let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    match m.call(&argv) {
        (0, out) => Ok(out),
        (code, out) => Err(format!(
            "`{}` exited {code}: {out}",
            args[..2.min(args.len())].join(" ")
        )),
    }
}

fn read(m: &mut dyn Machine, args: &[&str]) -> Result<Value, String> {
    serde_json::from_str(&call(m, args)?).map_err(|e| format!("{}: {e}", args[0]))
}

fn live_items(m: &mut dyn Machine, home: &str) -> Result<Vec<Item>, String> {
    let rows = crate::list_pages(&["--live", "--bare"], |a| m.call(a))?;
    rows.iter()
        .map(|r| {
            let text = |k: &str| r[k].as_str().filter(|s| !s.is_empty()).map(String::from);
            let id = text("bead_id").ok_or("list: a row with no bead_id")?;
            let state = text("state")
                .and_then(|s| BeadState::from_str(&s))
                .ok_or_else(|| format!("{id}: a row with no known state"))?;
            let stack: BTreeMap<String, String> =
                serde_json::from_str(r["stack"].as_str().unwrap_or("{}"))
                    .map_err(|e| format!("{id}: stack: {e}"))?;
            Ok(Item {
                state,
                tip: text("tip"),
                repo: text("repo").unwrap_or_else(|| home.to_string()),
                stack: stack.into_keys().collect(),
                depth: text("stack_depth")
                    .and_then(|d| d.parse().ok())
                    .unwrap_or(0),
                id,
            })
        })
        .collect()
}

/// Why an item starts again.
enum Why {
    Missing(String),
    /// The item it was built on, and the missing commit at the bottom of that chain.
    BuiltOn(String, String),
}

struct Found<'a> {
    again: Vec<(&'a Item, Why)>,
    unreadable: BTreeMap<String, String>,
}

impl Found<'_> {
    fn lines(&self) -> Vec<String> {
        self.again
            .iter()
            .map(|(i, why)| match why {
                Why::Missing(tip) => format!("{} ({}): commit {tip} is missing", i.id, i.repo),
                Why::BuiltOn(base, tip) => format!(
                    "{} ({}): built on {base}; the missing commit is {tip}",
                    i.id, i.repo
                ),
            })
            .collect()
    }

    fn unreadable_lines(&self) -> Vec<String> {
        self.unreadable
            .iter()
            .map(|(r, e)| format!("{r}: cannot be read, nothing on it is changed: {e}"))
            .collect()
    }
}

/// `scope` names the repositories to look up; an item built on one that starts again does too,
/// wherever its own commit is, unless its repository cannot be read.
fn examine<'a>(items: &'a [Item], scope: &BTreeSet<String>, g: &dyn Ground) -> Found<'a> {
    let mut unreadable = BTreeMap::new();
    let mut again: Vec<(&Item, Why)> = Vec::new();
    for repo in scope {
        let tipped: Vec<(&Item, &str)> = items
            .iter()
            .filter(|i| &i.repo == repo && i.state != BeadState::Open)
            .filter_map(|i| i.tip.as_deref().map(|t| (i, t)))
            .collect();
        let tips: Vec<&str> = tipped.iter().map(|(_, t)| *t).collect();
        match g.missing(repo, &tips) {
            Ok(gone) => again.extend(
                tipped
                    .into_iter()
                    .filter(|(_, t)| gone.contains(*t))
                    .map(|(i, t)| (i, Why::Missing(t.to_string()))),
            ),
            Err(e) => {
                unreadable.insert(repo.clone(), e);
            }
        }
    }
    let mut at = 0;
    while at < again.len() {
        let (base, tip) = match &again[at] {
            (i, Why::Missing(t) | Why::BuiltOn(_, t)) => (i.id.clone(), t.clone()),
        };
        for i in items {
            if i.stack.contains(&base)
                && i.state != BeadState::Open
                && !unreadable.contains_key(&i.repo)
                && !again.iter().any(|(a, _)| a.id == i.id)
            {
                again.push((i, Why::BuiltOn(base.clone(), tip.clone())));
            }
        }
        at += 1;
    }
    Found { again, unreadable }
}

/// A round holding a member that starts again was built from work that is gone.
fn abandon_rounds(m: &mut dyn Machine, id: &str) -> Result<(), String> {
    let rounds = read(m, &["batches-of", id])?;
    for r in rounds.as_array().into_iter().flatten() {
        let (Some(batch), Some(state), Some(version)) = (
            r["batch_id"].as_str(),
            r["state"].as_str(),
            r["version"].as_str(),
        ) else {
            return Err(format!("batches-of {id}: {r}"));
        };
        if BatchState::from_str(state).is_some_and(BatchState::is_terminal) {
            continue;
        }
        call(
            m,
            &[
                "abandon-batch",
                batch,
                "--expect",
                state,
                "--version",
                version,
                "--actor",
                ACTOR,
                "--reason",
                "a member's commit is missing after a restore",
                "--uncharged",
            ],
        )?;
    }
    Ok(())
}

/// Items built on others first, so a run cut short still finds the rest from the missing commit.
fn start_again(m: &mut dyn Machine, again: &[(&Item, Why)]) -> Result<(), String> {
    for (i, _) in again {
        abandon_rounds(m, &i.id)?;
    }
    let mut order: Vec<&(&Item, Why)> = again.iter().collect();
    order.sort_by_key(|(i, _)| std::cmp::Reverse(i.depth));
    for (i, why) in order {
        let row = read(m, &["show", &i.id])?;
        let (Some(state), Some(version)) = (
            row["bead"]["state"].as_str(),
            row["bead"]["version"].as_str(),
        ) else {
            return Err(format!("show {}: no state or version", i.id));
        };
        let why = match why {
            Why::Missing(tip) => format!("started again: commit {tip} is missing"),
            Why::BuiltOn(base, _) => format!("started again: built on {base}"),
        };
        let kind =
            serde_json::to_string(&BeadEventKind::StartOver { why }).map_err(|e| e.to_string())?;
        call(
            m,
            &[
                "event",
                "bead",
                &i.id,
                "--expect",
                state,
                "--version",
                version,
                "--actor",
                ACTOR,
                "--kind",
                &kind,
            ],
        )?;
    }
    Ok(())
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

fn keep(
    m: &mut dyn Machine,
    pending: &[String],
    told: &[String],
    owed: &[String],
) -> Result<(), String> {
    let kind = json!({ "pending": pending, "told": told, "owed": owed }).to_string();
    call(m, &["event", "restore", "--kind", &kind]).map(drop)
}

fn report(m: &mut dyn Machine, g: &dyn Ground) -> Result<(i32, String), String> {
    let home = g.home_repo()?;
    let items = live_items(m, &home)?;
    let scope = items.iter().map(|i| i.repo.clone()).collect();
    let found = examine(&items, &scope, g);
    let mut lines = found.lines();
    let code = if lines.is_empty() && found.unreadable.is_empty() {
        lines.push("every live item's commit is in its repository".into());
        0
    } else {
        lines.insert(0, format!("{} item(s) would start again", lines.len()));
        lines.extend(found.unreadable_lines());
        REFUSED
    };
    Ok((code, lines.join("\n")))
}

fn apply(m: &mut dyn Machine, g: &mut dyn Ground) -> Result<(i32, String), String> {
    let left = read(m, &["list", "--unexamined"])?;
    let (recorded, mut owed) = (strings(&left["pending"]), strings(&left["owed"]));
    let told = strings(&left["told"]);
    if recorded.is_empty() && owed.is_empty() {
        return Ok((0, String::new()));
    }
    let home = g.home_repo()?;
    let items = live_items(m, &home)?;
    let scope: BTreeSet<String> = recorded
        .iter()
        .map(|r| {
            if r.is_empty() {
                home.clone()
            } else {
                r.clone()
            }
        })
        .collect();
    let found = examine(&items, &scope, g);
    for line in found.lines() {
        if !owed.contains(&line) {
            owed.push(line);
        }
    }
    keep(m, &recorded, &told, &owed)?;
    start_again(m, &found.again)?;
    let pending: Vec<String> = found.unreadable.keys().cloned().collect();
    keep(m, &pending, &told, &owed)?;

    let mut body = owed.clone();
    body.extend(found.unreadable_lines());
    // Said once: a repository still unreadable is no news at the next start.
    if !owed.is_empty() || pending.iter().any(|r| !told.contains(r)) {
        let subject = format!(
            "Restore: {} item(s) started again, {} repository(ies) unreadable",
            owed.len(),
            pending.len()
        );
        g.tell(&subject, &format!("## Note\n\n{}", body.join("\n")))?;
        keep(m, &pending, &pending, &[])?;
    }
    let code = if pending.is_empty() { 0 } else { REFUSED };
    if body.is_empty() {
        body.push("every live item's commit is in its repository".into());
    }
    Ok((code, body.join("\n")))
}

pub fn run(args: &[String], m: &mut dyn Machine, g: &mut dyn Ground) -> (i32, String) {
    let answer = match args {
        [] => report(m, g),
        [a] if a == "--apply" => apply(m, g),
        _ => return (CANNOT_TELL, USAGE.into()),
    };
    answer.unwrap_or_else(|e| (CANNOT_TELL, format!("admin-restore check: {e}")))
}

/// The registered checkouts, git, and the Concierge's mailbox.
pub struct Live;

fn git_status(root: &std::path::Path, args: &[&str]) -> Result<i32, String> {
    let mut c = crate::git_evidence::git_in(root).map_err(|e| e.to_string())?;
    // A partial clone must not answer by fetching.
    c.env("GIT_NO_LAZY_FETCH", "1").args(args);
    let out = c.output().map_err(|e| e.to_string())?;
    match out.status.code() {
        Some(code @ (0 | 1)) => Ok(code),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

impl Ground for Live {
    fn home_repo(&self) -> Result<String, String> {
        crate::repo_config::home_repo()
    }

    fn missing(&self, repo: &str, tips: &[&str]) -> Result<BTreeSet<String>, String> {
        let root = crate::repo_config::registered_root(repo)?;
        if git_status(&root, &["rev-parse", "--git-dir"])? != 0 {
            return Err(format!("{} is not a repository", root.display()));
        }
        let mut gone = BTreeSet::new();
        for tip in tips {
            let commit = format!("{tip}^{{commit}}");
            if git_status(&root, &["rev-parse", "--verify", "--quiet", &commit])? != 0 {
                gone.insert(tip.to_string());
            }
        }
        Ok(gone)
    }

    fn tell(&mut self, subject: &str, body: &str) -> Result<(), String> {
        crate::bd::note_concierge("Restore <restore@spira>", subject, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::served::Host;
    use crate::control::store::Store;
    use crate::durability::tests::{s, PUT_DEADLINE};
    use runtime::ports::VirtualClock;
    use state_store::conformance as suite;
    use state_store_sqlite::durability::put::{Dest, Put, Uploader};
    use state_store_sqlite::durability::ship::{ShipConfig, Shipper};
    use state_store_sqlite::{Options, SqliteBackend};
    use std::sync::Arc;
    use testkit::TempDir;

    struct OnHost(Host);
    impl Machine for OnHost {
        fn call(&mut self, args: &[String]) -> (i32, String) {
            crate::dispatch_with(&self.0, args)
        }
    }

    /// The real lookup; the mail is kept.
    #[derive(Default)]
    struct Told(Vec<(String, String)>);
    impl Ground for Told {
        fn home_repo(&self) -> Result<String, String> {
            Live.home_repo()
        }
        fn missing(&self, repo: &str, tips: &[&str]) -> Result<BTreeSet<String>, String> {
            Live.missing(repo, tips)
        }
        fn tell(&mut self, subject: &str, body: &str) -> Result<(), String> {
            let kinds = testkit::manifest_dir().join("../spira/mail/kinds");
            mail::lint::lint_check(
                &mail::lint::LintInput {
                    from: "Restore <restore@spira>",
                    subject,
                    kind: "note",
                    default: "",
                    urgent: false,
                    body,
                    digest: false,
                },
                &kinds,
                "sp",
            )?;
            self.0.push((subject.into(), body.into()));
            Ok(())
        }
    }

    fn ok(m: &mut OnHost, args: &[&str]) -> String {
        call(m, args).unwrap()
    }

    fn row(m: &mut OnHost, id: &str) -> Value {
        read(m, &["show", id]).unwrap()["bead"].take()
    }

    fn event(m: &mut OnHost, id: &str, kind: &BeadEventKind) -> (i32, String) {
        let at = row(m, id);
        let kind = serde_json::to_string(kind).unwrap();
        m.call(&s(&[
            "event",
            "bead",
            id,
            "--expect",
            at["state"].as_str().unwrap(),
            "--version",
            at["version"].as_str().unwrap(),
            "--actor",
            "t",
            "--kind",
            &kind,
        ]))
    }

    fn applied(m: &mut OnHost, id: &str, kind: BeadEventKind) {
        let (code, out) = event(m, id, &kind);
        assert_eq!(code, 0, "{id}: {out}");
    }

    fn claim() -> BeadEventKind {
        serde_json::from_value(json!({ "Claim": { "holder": "d", "lease_until": 2_000_000_000 } }))
            .unwrap()
    }

    #[test_id(t7rk2md)]
    #[test]
    fn a_restored_store_starts_again_only_what_stands_on_a_missing_commit() {
        let dir = TempDir::new("lc-restore-check");
        let map = spira_config::process::fixture_repo_map(&dir, &["spira", "dumpstar"]);
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_REPO_MAP", &map.display().to_string()),
                ("SPIRA_HOME_REPO", "spira"),
                ("SPIRA_LC_SOCKET", ""),
            ],
        );
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
        let repo = dir.join("spira");
        std::fs::create_dir_all(&repo).unwrap();
        testkit::git(&repo, &["init", "-q"]);
        testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "here"]);
        let here = testkit::git(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let gone = "1".repeat(40);

        // The old machine's store, shipped off it.
        let clock = VirtualClock::new(1_000_000);
        let open = |b: SqliteBackend| {
            Host::on(
                Arc::new(Store::new(suite::open(b, &clock), 1_000)),
                Arc::new(clock.clone()),
            )
        };
        let b = SqliteBackend::open(
            &dir.join("live.db"),
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let mut old = OnHost(open(b.clone()));
        for (id, repo, tip) in [
            ("sp-held", "spira", &gone),
            ("sp-reserved", "spira", &gone),
            ("sp-round", "spira", &gone),
            ("sp-built", "spira", &here),
            ("sp-there", "spira", &here),
            ("sp-away", "dumpstar", &gone),
        ] {
            ok(
                &mut old,
                &["create-bead", id, "--repo", repo, "--submitted-tip", tip],
            );
        }
        ok(
            &mut old,
            &["create-bead", "sp-new", "--repo", "spira", "--ready"],
        );
        applied(
            &mut old,
            "sp-held",
            serde_json::from_value(
                json!({ "Hold": { "kind": "Manual", "cause": "manual-hold", "detail": "kept by hand" } }),
            )
            .unwrap(),
        );
        applied(
            &mut old,
            "sp-built",
            BeadEventKind::Restack {
                tip: here.clone(),
                stack: [("sp-held".to_string(), gone.clone())].into(),
                stack_depth: 1,
            },
        );
        applied(
            &mut old,
            "sp-reserved",
            serde_json::from_value(json!({ "GateRed": { "tip": gone, "reason": "timeout" } }))
                .unwrap(),
        );
        applied(
            &mut old,
            "sp-reserved",
            BeadEventKind::Takeover {
                by: "concierge".into(),
                owner: "c1".into(),
            },
        );
        let members = format!("sp-round:{gone}");
        ok(
            &mut old,
            &[
                "cut",
                "r1",
                "--repo",
                "spira",
                "--head",
                &here,
                "--base",
                &here,
                "--members",
                &members,
                "--actor",
                "t",
            ],
        );

        let put: Arc<dyn Put> = Arc::new(Uploader {
            dest: Dest::File(dir.join("off")),
            creds: None,
            deadline: PUT_DEADLINE,
        });
        let cfg = ShipConfig {
            dir: dir.join("lc-ship"),
            max_mains: 100,
            snapshot_every_ms: 1,
            stage_every_ms: 0,
        };
        let mut shipper = Shipper::open(b, cfg, put, Arc::new(clock.clone())).unwrap();
        clock.advance(1);
        assert!(shipper.snapshotter().step().unwrap().is_some());
        shipper.tick().unwrap();

        let out = dir.join("restored.db");
        let (rc, msg) = crate::restore::admin_restore(&s(&[
            "--from",
            &dir.join("lc-ship/sent").display().to_string(),
            "--out",
            &out.display().to_string(),
        ]));
        assert_eq!(rc, 0, "{msg}");
        let restored = SqliteBackend::open(
            &out,
            Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Options::default()
            },
        )
        .unwrap();
        let mut new = OnHost(open(restored));

        let shut = |(rc, why): (i32, String)| {
            assert_eq!(rc, REFUSED, "{why}");
            assert!(why.contains("have not been looked up"), "{why}");
        };
        shut(event(&mut new, "sp-new", &claim()));
        let member = format!("sp-there:{here}");
        let round = |verb: &str, id: &str, repo: &str, member: &str| {
            let mut a = s(&[verb, id, "--repo", repo, "--head", &here, "--base", &here]);
            a.extend(s(&["--members", member, "--parent", "r1", "--actor", "t"]));
            a
        };
        shut(new.call(&round("cut", "r2", "spira", &member)));
        shut(new.call(&round("stage", "r3", "spira", &member)));
        shut(new.call(&s(&[
            "promote", "r1", "--head", &here, "--base", &here, "--actor", "t",
        ])));

        let mut told = Told::default();
        let before = ok(&mut new, &["list", "--live", "--bare"]);
        let (rc, said) = run(&[], &mut new, &mut told);
        assert_eq!(rc, REFUSED, "{said}");
        assert!(said.starts_with("4 item(s) would start again"), "{said}");
        assert!(said.contains("dumpstar: cannot be read"), "{said}");
        assert_eq!(ok(&mut new, &["list", "--live", "--bare"]), before);
        assert!(told.0.is_empty());

        let (rc, said) = run(&s(&["--apply"]), &mut new, &mut told);
        assert_eq!(rc, REFUSED, "{said}");
        for id in ["sp-held", "sp-reserved", "sp-round", "sp-built"] {
            let r = row(&mut new, id);
            assert_eq!(r["state"], "READY", "{id}: {r}");
            assert_eq!(r["tip"], Value::Null, "{id}: {r}");
            assert_eq!(r["builder_claims"], "0", "{id}: {r}");
        }
        assert!(row(&mut new, "sp-held")["holds"]
            .as_str()
            .unwrap()
            .contains("manual"));
        assert_eq!(row(&mut new, "sp-reserved")["takeover"]["owner"], "c1");
        assert_eq!(row(&mut new, "sp-there")["tip"], here.as_str());
        assert_eq!(row(&mut new, "sp-away")["tip"], gone.as_str());
        assert_eq!(row(&mut new, "sp-away")["state"], "SUBMITTED");
        let round = read(&mut new, &["show-batch", "r1"]).unwrap();
        assert_eq!(round["state"], "ABANDONED");

        assert_eq!(told.0.len(), 1, "{:?}", told.0);
        let body = &told.0[0].1;
        assert!(
            body.contains(&format!("sp-held (spira): commit {gone} is missing")),
            "{body}"
        );
        assert!(
            body.contains(&format!(
                "sp-built (spira): built on sp-held; the missing commit is {gone}"
            )),
            "{body}"
        );
        assert!(
            !body.contains("sp-there") && !body.contains("sp-away ("),
            "{body}"
        );

        // The other repository goes on; the unread one stays shut.
        applied(&mut new, "sp-new", claim());
        shut(event(&mut new, "sp-away", &claim()));
        let (rc, said) = run(&s(&["--apply"]), &mut new, &mut told);
        assert_eq!(rc, REFUSED, "{said}");
        assert_eq!(told.0.len(), 1, "nothing new to tell: {:?}", told.0);
        let (rc, why) = new.call(&s(&["list", "--unexamined", "--repo", "dumpstar"]));
        assert_eq!(rc, REFUSED, "{why}");
        assert_eq!(
            new.call(&s(&["list", "--unexamined", "--repo", "spira"])).0,
            0
        );

        // A commit lost later is not a restore's to reset.
        std::fs::remove_dir_all(repo.join(".git")).unwrap();
        testkit::git(&repo, &["init", "-q"]);
        run(&s(&["--apply"]), &mut new, &mut told);
        assert_eq!(row(&mut new, "sp-there")["tip"], here.as_str());
    }
}
