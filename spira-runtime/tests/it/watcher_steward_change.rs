// The steward-change watch under the scheduler's test driver, its real observe and act run
// against a git repository and a store door that records what it is asked.
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use runtime::taskrig::TaskRig;
use runtime::RuntimeError;
use spira_otel::metrics::{fixture::Capture, MetricsSink};
use spira_runtime::watchers::steward_change::*;
use spira_runtime::watchers::WATCH_PUBLISH;
use spira_store::lc_call::LcClient;
use testkit::git;

const ALLOWED_SECS: u64 = 600;

#[derive(Default)]
struct Store {
    state: String,
    express: bool,
    tip: String,
    facts: Vec<(String, String)>,
    filed: Vec<String>,
    unreadable: bool,
}

struct World {
    dir: testkit::TempDir,
    metrics: Capture,
    store: Arc<Mutex<Store>>,
    rig: TaskRig,
    base: String,
}

fn answer(store: &Mutex<Store>, argv: &[String]) -> Option<String> {
    let mut s = store.lock().unwrap();
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let row = |s: &Store| {
        serde_json::json!([{ "bead_id": "sp-x", "state": s.state, "tip": s.tip, "express": s.express, "since": 0 }])
            .to_string()
    };
    Some(match words.as_slice() {
        ["event-seq", ..] => serde_json::json!({ "seq": 7, "keys": ["sp-x"] }).to_string(),
        ["list", "--state", wanted] if *wanted == s.state => row(&s),
        ["list", "--state", _] => "[]".into(),
        ["list", ..] => row(&s),
        ["content", "show", ..] if s.unreadable => return None,
        ["content", "show", ..] => {
            serde_json::json!([{ "title": "Draw", "priority": 1, "labels": ["repo:deck"] }])
                .to_string()
        }
        ["fact", "list", ..] => serde_json::to_string(
            &s.facts
                .iter()
                .map(|(k, v)| serde_json::json!({ "event_type": k, "new_value": v }))
                .collect::<Vec<_>>(),
        )
        .ok()?,
        ["fact", "add", _, "--kind", kind, "--actor", _, "--cause", cause] => {
            let fact = (kind.to_string(), cause.to_string());
            s.facts.push(fact);
            String::new()
        }
        ["work", "-", "file", title, ..] => {
            s.filed.push(title.to_string());
            "sp-pass".into()
        }
        _ => return None,
    })
}

/// A repository whose branch `spira/sp-x` changes `changed`, under a brief listing `web/`.
fn world(changed: &str) -> World {
    let dir = testkit::TempDir::new("steward-change");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join(".spira")).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["config", "user.name", "t"]);
    std::fs::write(
        repo.join(".spira/product.md"),
        "## Surfaces\n- Web: served by `web/`\n",
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    git(&repo, &["checkout", "-qb", "spira/sp-x"]);
    let file = repo.join(changed);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, "x\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "change"]);
    let tip = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();

    let store = Arc::new(Mutex::new(Store {
        state: "SUBMITTED".into(),
        tip,
        ..Store::default()
    }));
    let socket = dir.path().join("lc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let served = store.clone();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            answer(&served, argv).ok_or_else(|| RuntimeError::new("the double has no such verb"))
        })
    });

    let door = Arc::new((socket, dir.path().join("run"), repo));
    let looking = |door: &(PathBuf, PathBuf, PathBuf),
                   run: &dyn Fn(&Looking) -> Result<String, String>| {
        let client = LcClient::socket(&door.0);
        let repo = door.2.clone();
        run(&Looking {
            lc: &client,
            run: &door.1,
            repo_of: &move |_| Ok(Some((repo.clone(), "main".into()))),
            allowed_secs: ALLOWED_SECS,
            now_secs: 0,
        })
    };
    let (observing, acting) = (door.clone(), door);
    let metrics = Capture::start();
    let endpoint = metrics.addr.clone();
    let rig = TaskRig::new(1, StewardChange.registration())
        .unwrap()
        .double(OBSERVE, move |input| {
            let asked: Asked = serde_json::from_str(input).map_err(|e| e.to_string())?;
            looking(&observing, &|at| observe(&asked, at))
        })
        .double(ACT, move |input| {
            let action: Action = serde_json::from_str(input).map_err(|e| e.to_string())?;
            let sink = MetricsSink::for_component(Some(&endpoint), NAME);
            looking(&acting, &|at| {
                act(&action, at, &|product, captures| {
                    count_landed(&sink, product, captures)
                })
            })
        })
        .double(WATCH_PUBLISH, |_| Ok(String::new()));
    World {
        dir,
        metrics,
        store,
        rig,
        base,
    }
}

impl World {
    fn boot(&mut self) {
        let (_, stream, kind) = StewardChange::boot();
        self.rig.tick(stream, kind).unwrap();
        assert!(self.rig.refused().is_empty(), "{:?}", self.rig.refused());
    }

    fn published(&self) -> Vec<String> {
        self.rig
            .requested()
            .iter()
            .filter(|r| r.name == WATCH_PUBLISH)
            .map(|r| r.input.clone())
            .collect()
    }

    fn filed(&self) -> Vec<String> {
        self.store.lock().unwrap().filed.clone()
    }
}

#[test_id(tll05dy)]
#[test]
fn a_selected_submission_gets_one_pass_and_a_retained_condition_once_it_is_overdue() {
    let mut w = world("web/cards.rs");
    w.boot();
    assert_eq!(w.filed().len(), 1);
    assert!(w.filed()[0].starts_with("Steward pass: sp-x "));
    assert!(w.published().is_empty());
    w.rig.advance(CADENCE_MS * 3).unwrap();
    assert_eq!(w.filed().len(), 1, "one pass to a tip");
    w.rig.advance(ALLOWED_SECS * 1000).unwrap();
    let said = w.published().join("\n");
    assert!(said.contains("sp-x") && said.contains("OVERDUE"), "{said}");
}

#[test_id(t6820og)]
#[test]
fn an_unlisted_path_dispatches_nothing() {
    let mut w = world("docs/notes.md");
    w.boot();
    w.rig.advance(ALLOWED_SECS * 2000).unwrap();
    assert!(w.filed().is_empty() && w.published().is_empty());
}

#[test_id(tj1biak)]
#[test]
fn an_express_item_gets_its_pass_only_after_it_has_landed() {
    let mut w = world("web/cards.rs");
    w.store.lock().unwrap().express = true;
    w.boot();
    w.rig.advance(ALLOWED_SECS * 2000).unwrap();
    assert!(w.filed().is_empty() && w.published().is_empty());
    {
        let mut s = w.store.lock().unwrap();
        let skipped = format!("{} {} express", s.tip, w.base);
        s.facts.push(("steward-skipped".into(), skipped));
        s.state = "LANDED".into();
    }
    w.rig.advance(CADENCE_MS * 3).unwrap();
    assert_eq!(w.filed().len(), 1);
    let s = w.store.lock().unwrap();
    let landed = format!("{} captures=no", s.tip);
    assert_eq!(
        s.facts
            .iter()
            .filter(|(k, v)| k == "steward-landed" && *v == landed)
            .count(),
        1,
        "{:?}",
        s.facts
    );
}

#[test_id(t7innna)]
#[test]
fn an_express_item_whose_pass_was_filed_with_it_gets_no_second_one() {
    let mut w = world("web/cards.rs");
    {
        let mut s = w.store.lock().unwrap();
        let skipped = format!("{} {} express", s.tip, w.base);
        s.facts.push(("steward-pass".into(), "express".into()));
        s.facts.push(("steward-skipped".into(), skipped));
        s.state = "LANDED".into();
    }
    w.boot();
    w.rig.advance(CADENCE_MS * 3).unwrap();
    w.rig.advance(CADENCE_MS * 3).unwrap();
    assert!(w.filed().is_empty(), "{:?}", w.filed());
}

#[test_id(t09eala)]
#[test]
fn a_tip_that_cannot_be_read_is_a_retained_condition_once_its_deadline_passes() {
    let mut w = world("web/cards.rs");
    w.store.lock().unwrap().unreadable = true;
    w.boot();
    assert!(w.published().is_empty());
    w.rig.advance(ALLOWED_SECS * 2000).unwrap();
    let said = w.published().join("\n");
    assert!(said.contains("sp-x") && said.contains("OVERDUE"), "{said}");
}

#[test_id(tipq91z)]
#[test]
fn a_tip_the_item_was_reworked_off_is_not_read_or_counted_when_another_lands() {
    let mut w = world("web/cards.rs");
    let repo = w.dir.path().join("repo");
    git(&repo, &["checkout", "-qb", "rework", "main"]);
    std::fs::write(repo.join("notes.md"), "x\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "reworked"]);
    let reworked = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["merge", "-q", "--ff-only", "rework"]);
    {
        let mut s = w.store.lock().unwrap();
        let skipped = format!("{} {} express", s.tip, w.base);
        s.facts.push(("steward-skipped".into(), skipped));
        s.tip = reworked;
        s.state = "LANDED".into();
    }
    w.boot();
    w.rig.advance(CADENCE_MS * 3).unwrap();
    assert!(w.filed().is_empty(), "{:?}", w.filed());
    let s = w.store.lock().unwrap();
    assert!(
        s.facts.iter().all(|(k, _)| k != "steward-landed"),
        "{:?}",
        s.facts
    );
}

#[test_id(tml0t3c)]
#[test]
fn a_selected_landing_is_counted_by_product_and_whether_it_had_captures() {
    for captured in [false, true] {
        let mut w = world("web/cards.rs");
        let repo = w.dir.path().join("repo");
        // Landed from a rebased tip: the mark is on the landing ref, the row's tip is not it.
        git(&repo, &["checkout", "-q", "main"]);
        git(&repo, &["merge", "-q", "--ff-only", "spira/sp-x"]);
        {
            let mut s = w.store.lock().unwrap();
            let mark = format!("{} fits", s.tip);
            if captured {
                let shots =
                    spira_config::change_pass::shot_dir(&w.dir.path().join("run"), "sp-x", &s.tip);
                std::fs::create_dir_all(&shots).unwrap();
                std::fs::write(shots.join("look"), "Web\n").unwrap();
            }
            s.facts.push(("steward-verdict".into(), mark));
            s.tip = "0".repeat(40);
            s.state = "LANDED".into();
        }
        w.boot();
        w.rig.advance(CADENCE_MS * 3).unwrap();
        let counted = w.metrics.samples(1);
        let one = counted
            .iter()
            .find(|x| x.name == "spira_steward_landed")
            .unwrap_or_else(|| panic!("not counted"));
        assert_eq!(one.label("product"), Some("deck"));
        assert_eq!(
            one.label("captures"),
            Some(if captured { "yes" } else { "no" })
        );
    }
}
