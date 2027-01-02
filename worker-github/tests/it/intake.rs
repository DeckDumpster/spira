// The requests the intake tasks make of the GitHub program, through the service's `Effects`: with
// the built program running each is answered by it, and with it not running each fails naming it
// while a request no program hosts still runs.

use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use decider::{Asked, Decider as _, Effect, Event, Facts, Input, Outcome, Values};
use deciders::intake_gh as intake;
use runtime::event::{
    EventKind, ForgeChanged, ForgeKind, StoreChanged, FORGE_STREAM, STORE_STREAM,
};
use runtime::host::EffectRunner;
use runtime::journal::Journal as _;
use runtime::ports::VirtualClock;
use runtime::taskrig::TaskRig;
use runtime::EffectSpec;
use runtime_host::programs::{Hosted, Spawn, Started};
use spira_runtime::{Effects, Settings};
use worker_github::intake_gh::{join, observe, ObservePorts, ReadRecord};

use super::{once_over, world, world_of, HOME_REPO, WORKER};

use deciders::intake_gh::Snapshot;

const HOSTED: &[&str] = &[
    "intake.gh.observe",
    "intake.gh.file_work",
    "intake.gh.file_untrusted",
    "intake.gh.digest",
    "intake.gh.unverifiable",
    "intake.gh_closeout.observe",
    "intake.gh_closeout.drain",
];

pub(crate) fn effects(running: bool) -> (Effects, super::World) {
    let w = world();
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let once = once_over(&w, AtomicBool::new(!running));
    let programs = Hosted::new([WORKER.to_string()], Arc::new(once))
        .on_virtual_clock(VirtualClock::new(0))
        .running(WORKER, ours.effects);
    let e = Effects {
        programs: Some(Arc::new(programs)),
        ..Effects::default()
    };
    (e, w)
}

pub(crate) fn ask(e: &Effects, name: &str, input: &str) -> Result<String, String> {
    e.run("k", &EffectSpec::keyed(name, "k", input, 30_000))
}

#[test_id(tz3d8vq)]
#[test]
fn each_intake_request_that_leaves_the_store_is_answered_by_the_running_program() {
    let (e, _w) = effects(true);
    assert_eq!(
        ask(&e, "intake.gh_closeout.observe", "{}"),
        Ok(r#"{"halted":false}"#.into())
    );
    for name in HOSTED {
        if let Err(why) = ask(&e, name, "not an input") {
            assert!(
                !why.contains("runs no effect") && !why.contains("not running"),
                "{name}: {why}"
            );
        }
    }
}

#[test_id(tm8s4jc)]
#[test]
fn with_the_program_not_running_each_such_request_fails_naming_it_and_a_request_no_program_hosts_still_runs(
) {
    let (e, _w) = effects(false);
    for name in HOSTED {
        let why = ask(&e, name, "{}").unwrap_err();
        assert!(why.contains(WORKER), "{name}: {why}");
    }
    let other = ask(&e, runtime_watchers::checks::wake_audit::READS, "");
    assert!(
        other.as_ref().err().is_none_or(|why| !why.contains(WORKER)),
        "{other:?}"
    );
}

thread_local! {
    static ANSWERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn counted(_: &str, _: Option<u16>) {
    ANSWERS.with(|a| a.set(a.get() + 1));
}

/// Every open-issue page is empty; the first `down` asks get no answer.
struct Pages {
    down: std::cell::Cell<usize>,
}

impl gh_intake::ports::Http for Pages {
    fn get(&self, _: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        if self.down.get() > 0 {
            self.down.set(self.down.get() - 1);
            return Err("connection refused".into());
        }
        Ok((200, b"[]".to_vec()))
    }
}

/// The observe the run of an owed read's due asks.
fn catch_up(
    root: &testkit::TempDir,
    record: &std::sync::Mutex<ReadRecord>,
    http: &Pages,
) -> (usize, Snapshot) {
    let asked = serde_json::json!({ "offline": true, "catch_up": true });
    ask_observe(root, record, http, asked)
}

/// The answers one observe asked offline over two targets gets from GitHub, and what it said.
fn offline_ask(
    root: &testkit::TempDir,
    record: &std::sync::Mutex<ReadRecord>,
    http: &Pages,
) -> (usize, Snapshot) {
    ask_observe(root, record, http, serde_json::json!({ "offline": true }))
}

/// A store holding nothing under any reference.
fn no_refs(_: &str) -> Result<Vec<gh_intake::store::KnownRef>, String> {
    Ok(vec![])
}

/// [`offline_ask`], with `more` added to what the observe is asked.
fn ask_observe(
    root: &testkit::TempDir,
    record: &std::sync::Mutex<ReadRecord>,
    http: &dyn gh_intake::ports::Http,
    more: serde_json::Value,
) -> (usize, Snapshot) {
    observe_over(root, record, http, &no_refs, more)
}

fn observe_over(
    root: &testkit::TempDir,
    record: &std::sync::Mutex<ReadRecord>,
    http: &dyn gh_intake::ports::Http,
    by_ref: &dyn Fn(&str) -> Result<Vec<gh_intake::store::KnownRef>, String>,
    more: serde_json::Value,
) -> (usize, Snapshot) {
    let home = root.path().join(HOME_REPO);
    let map = format!("{HOME_REPO}|{}|local|local/main\n", home.display());
    let repos = || {
        Ok((
            home.clone(),
            spira_config::repos::Registry::new(Some(&map), &Default::default(), &home),
        ))
    };
    let mut input = serde_json::json!({
        "cfg": { "SPIRA_GH_INTAKE_REPO": "org/other", "SPIRA_GH_INTAKE_API": "https://api.test" },
        "seen": { "org/app": [], "org/other": [] },
    });
    for (k, v) in more.as_object().expect("an object") {
        input[k] = v.clone();
    }
    let before = ANSWERS.with(std::cell::Cell::get);
    let said = observe(
        &ObservePorts {
            run: &root.path().join("run"),
            repos: &repos,
            stamp: &|_| String::new(),
            http,
            tally: counted,
            now_secs: &|| 1_000,
            by_ref,
            record,
        },
        &input.to_string(),
    )
    .expect("the observe answers");
    let snap = serde_json::from_str(&said).expect("a snapshot");
    (ANSWERS.with(std::cell::Cell::get) - before, snap)
}

fn checkout() -> testkit::TempDir {
    let root = testkit::TempDir::new("github-intake-start");
    let git = root.path().join(HOME_REPO).join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(
        git.join("config"),
        "[remote \"origin\"]\n\turl = https://github.com/org/app.git\n",
    )
    .unwrap();
    root
}

#[test_id(tdm4w7q)]
#[test]
fn an_offline_ask_reads_each_target_its_process_has_not_read_and_then_none() {
    let (root, record) = (checkout(), Default::default());
    let http = Pages { down: 0.into() };
    let (calls, snap) = offline_ask(&root, &record, &http);
    assert_eq!((calls, snap.owes), (0, true));
    let (calls, snap) = catch_up(&root, &record, &http);
    assert_eq!(calls, 2);
    assert!(snap.offline && snap.was_read("org/app") && snap.was_read("org/other"));
    let (calls, snap) = offline_ask(&root, &record, &http);
    assert_eq!((calls, snap.owes), (0, false));
    assert!(!snap.was_read("org/app") && !snap.was_read("org/other"));
}

/// [`Pages`] whose answers carry a validator, so the observe holds them; keeps every URL asked for.
struct Tagged(Pages, std::cell::RefCell<Vec<String>>);

impl gh_intake::ports::Http for Tagged {
    fn get(&self, url: &str, timeout_s: u64) -> Result<(u16, Vec<u8>), String> {
        self.1.borrow_mut().push(url.to_string());
        self.0.get(url, timeout_s)
    }

    fn get_validated(
        &self,
        url: &str,
        timeout_s: u64,
        _: Option<&str>,
    ) -> Result<gh_intake::ports::Answer, String> {
        let (status, body) = self.get(url, timeout_s)?;
        let etag = Some("v1".to_string());
        Ok(gh_intake::ports::Answer { status, body, etag })
    }
}

#[test_id(tq4m8hz)]
#[test]
fn a_wake_that_reads_the_held_pages_asks_for_no_awaited_issue() {
    let (root, record) = (checkout(), Default::default());
    let http = Tagged(Pages { down: 0.into() }, Default::default());
    let first = serde_json::json!({ "offline": true, "catch_up": true });
    assert_eq!(ask_observe(&root, &record, &http, first).0, 2);
    let by_number = || http.1.borrow().iter().any(|u| u.ends_with("/issues/5"));
    let mut asked =
        serde_json::json!({ "offline": true, "awaiting": { "org/app": { "5": "opened" } } });
    let (calls, snap) = ask_observe(&root, &record, &http, asked.clone());
    assert!(snap.pages.contains_key("org/app"), "its held page is read");
    assert_eq!((calls, by_number()), (0, false));
    asked["delivered"] = serde_json::json!(["org/app"]);
    ask_observe(&root, &record, &http, asked);
    assert!(by_number(), "a whole read asks for it");
}

#[test_id(th6rq2n)]
#[test]
fn a_first_read_that_failed_is_asked_again_by_the_next_offline_ask() {
    let (root, record) = (checkout(), Default::default());
    let http = Pages { down: 1.into() };
    let (calls, snap) = catch_up(&root, &record, &http);
    assert_eq!(calls, 2);
    assert!(matches!(
        snap.pages["org/other"],
        deciders::intake_gh::Pages::Error(_)
    ));
    assert!(offline_ask(&root, &record, &http).1.owes);
    let (calls, snap) = catch_up(&root, &record, &http);
    assert_eq!(calls, 1);
    assert!(snap.was_read("org/other") && !snap.was_read("org/app"));
}

#[test_id(tx5kp2m)]
#[test]
fn an_offline_ask_leaves_the_first_read_of_what_the_decider_is_retrying() {
    let (root, record) = (checkout(), Default::default());
    let http = Pages { down: 0.into() };
    let failing = serde_json::json!({ "offline": true, "catch_up": true, "no_start": true });
    assert_eq!(ask_observe(&root, &record, &http, failing).0, 0);
    let owed = serde_json::json!({ "offline": true, "catch_up": true, "owed": ["org/app"] });
    let (calls, snap) = ask_observe(&root, &record, &http, owed);
    assert_eq!(calls, 1);
    assert!(snap.was_read("org/other") && !snap.was_read("org/app"));
}

/// GitHub with its rate limit spent.
struct Spent;

impl gh_intake::ports::Http for Spent {
    fn get(&self, _: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        Ok((403, b"API rate limit exceeded".to_vec()))
    }
}

#[test_id(tj5nw8c)]
#[test]
fn a_start_reads_a_repository_whose_retries_are_spent_once_though_it_fails_again() {
    let (root, record) = (checkout(), Default::default());
    let http = Pages { down: 2.into() };
    let asked = || serde_json::json!({ "offline": true, "catch_up": true, "spent": ["org/app", "org/other"] });
    assert_eq!(ask_observe(&root, &record, &http, asked()).0, 2);
    let (calls, snap) = ask_observe(&root, &record, &http, asked());
    assert_eq!((calls, snap.owes), (0, false));
}

#[test_id(tn3kd6v)]
#[test]
fn a_start_reads_once_for_an_observe_given_up_on() {
    let (root, record) = (checkout(), Default::default());
    let http = Pages { down: 0.into() };
    let given_up = serde_json::json!({ "offline": true, "catch_up": true, "given_up": true });
    assert_eq!(ask_observe(&root, &record, &http, given_up.clone()).0, 2);
    assert_eq!(
        ask_observe(&root, &Default::default(), &http, given_up).0,
        0
    );
}

/// No issue is open. Issue 954 was closed by a person with no commit; any other is not answered.
struct ClosedByHand;

impl gh_intake::ports::Http for ClosedByHand {
    fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        let body = if url.contains("/issues?") {
            serde_json::json!([])
        } else if url.contains("issues/954/events") {
            serde_json::json!([{ "event": "closed", "commit_id": null, "created_at": "2026-12-27T10:00:00Z" }])
        } else if url.ends_with("/954") {
            serde_json::json!({ "number": 954, "state": "closed", "state_reason": "completed", "closed_at": "2026-12-27T10:00:00Z" })
        } else {
            return Ok((502, vec![]));
        };
        Ok((200, serde_json::to_vec(&body).unwrap()))
    }
}

#[test_id(tc7hm2p)]
#[test]
fn a_departed_issue_is_settled_or_the_reason_it_is_not_is_told_by_number() {
    let (root, record) = (checkout(), Default::default());
    let asked = serde_json::json!({ "open": { "org/app": [954, 955] } });
    let (_, snap) = ask_observe(&root, &record, &ClosedByHand, asked);
    let [closed] = &snap.closed[..] else {
        panic!("{:?}", snap.closed)
    };
    assert_eq!(
        (
            closed.number,
            closed.reason.as_str(),
            closed.commit.as_str()
        ),
        (954, "completed", "")
    );
    let [unsettled] = &snap.unsettled[..] else {
        panic!("{:?}", snap.unsettled)
    };
    assert_eq!(
        (unsettled.number, unsettled.why.as_str()),
        (955, "issue: HTTP 502")
    );
}

/// `org/app` has issue 983 open; every other issue of it was closed by a person with no commit.
struct AllClosedByPerson;

impl gh_intake::ports::Http for AllClosedByPerson {
    fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        let at = "2026-12-24T20:18:43Z";
        let number = url
            .split("issues/")
            .nth(1)
            .and_then(|r| r.split('/').next());
        let body = if url.contains("repos/org/app/issues?") {
            serde_json::json!([{ "number": 983, "title": "t", "body": "b", "labels": [],
                "author_association": "OWNER", "user": { "login": "a", "type": "User" } }])
        } else if url.contains("issues?") {
            serde_json::json!([])
        } else if url.contains("events") {
            serde_json::json!([{ "event": "closed", "commit_id": null, "created_at": at }])
        } else {
            let number: u64 = number.and_then(|n| n.parse().ok()).expect("an issue's URL");
            serde_json::json!({ "number": number, "state": "closed", "state_reason": "completed", "closed_at": at })
        };
        Ok((200, serde_json::to_vec(&body).unwrap()))
    }
}

/// A restart over `carry`: the turns of `intake.gh` and the observes they ask, until the read the
/// restart owes has been judged. `org/other` is named with no bead repo, so it never resolves.
fn restarted(mut carry: intake::Carry) -> intake::Carry {
    let (root, record) = (checkout(), Default::default());
    let values = Values::of(intake::KEYS.iter().map(|k| {
        let v = match *k {
            "SPIRA_GH_INTAKE_REPO" => "org/other",
            "SPIRA_GH_INTAKE_API" => "https://api.test",
            _ => "",
        };
        (*k, v)
    }));
    let config = intake::Decide::configure(&values).unwrap();
    let facts = Facts::default();
    let turn = |event: Event, carry: &intake::Carry, now_ms: u64| {
        intake::Decide::default().decide(&Input {
            event: &event,
            now_ms,
            facts: Ok(&facts),
            delivered: &[],
            carried: carry,
            config: &config,
        })
    };
    for now_ms in [1_000_000, 1_000_001] {
        let asked = turn(Event::Woke, &carry, now_ms);
        let [Effect::Probe(probe)] = &asked.effects[..] else {
            panic!("{:?}", asked.effects)
        };
        let more = serde_json::from_str(&probe.input).unwrap();
        let (_, snap) = ask_observe(&root, &record, &AllClosedByPerson, more);
        let event = Event::Answered {
            asked: Asked {
                name: probe.name.clone(),
                input: probe.input.clone(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(&snap).unwrap()),
        };
        carry = turn(event, &asked.carry, now_ms).carry;
    }
    carry
}

/// `org/app` read before, holding `open`, its page's retries spent.
fn gave_up_holding(open: Vec<u64>) -> intake::Carry {
    let spent = intake::Failing {
        count: 6,
        ..Default::default()
    };
    intake::Carry {
        seen: [("org/app".into(), vec![]), ("org/other".into(), vec![])].into(),
        open: [("org/app".into(), open)].into(),
        failing: [("org/app".into(), spent)].into(),
        asking: intake::NO_IDS.into(),
        ..Default::default()
    }
}

#[test_id(ty99pmn)]
#[test]
fn issues_closed_by_hand_leave_the_carry_on_the_first_read_though_another_target_is_unresolvable() {
    let carry = restarted(gave_up_holding((954..=962).collect()));
    assert_eq!(carry.open["org/app"], [983]);
    assert!(carry.failing.is_empty(), "{:?}", carry.failing);
}

#[test_id(ta2t6cg)]
#[test]
fn a_departed_issue_past_the_lookup_bound_is_recorded_as_not_asked_and_why() {
    let departed = intake::CLOSED_LOOKUPS as u64 + 1;
    let carry = restarted(gave_up_holding((1..=departed).collect()));
    let [(key, failing)] = &carry.failing.iter().collect::<Vec<_>>()[..] else {
        panic!("{:?}", carry.failing)
    };
    assert!(key.starts_with("org/app#"), "{key}");
    let why = &failing.why;
    assert!(
        why.starts_with("not asked: ") && why.contains("30 lookups"),
        "{why}"
    );
}

#[test_id(tr9wd4h)]
#[test]
fn after_a_rate_limit_no_offline_ask_reads_until_an_asked_read_succeeds() {
    let (root, record) = (checkout(), Default::default());
    let offline = || serde_json::json!({ "offline": true, "catch_up": true });
    assert!(ask_observe(&root, &record, &Spent, offline()).0 > 0);
    assert_eq!(ask_observe(&root, &record, &Spent, offline()).0, 0);
    let http = Pages { down: 0.into() };
    assert_eq!(ask_observe(&root, &record, &http, offline()).0, 0);
    let flaky = Pages { down: 1.into() };
    let cause = serde_json::json!({ "offline": false });
    assert_eq!(ask_observe(&root, &record, &flaky, cause).0, 2);
    let (calls, _) = ask_observe(&root, &record, &http, offline());
    assert_eq!(
        calls, 1,
        "the target that cause did not read is owed its first read"
    );
}

/// GitHub with issue 7 reopened, its page named by an ETag, and no event to show for it.
struct Reopened;

impl gh_intake::ports::Http for Reopened {
    fn get(&self, _: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        Ok((200, b"[]".to_vec()))
    }

    fn get_validated(
        &self,
        url: &str,
        timeout_secs: u64,
        _: Option<&str>,
    ) -> Result<gh_intake::ports::Answer, String> {
        if url.contains("/events") {
            let (status, body) = self.get(url, timeout_secs)?;
            return Ok(gh_intake::ports::Answer {
                status,
                body,
                etag: None,
            });
        }
        let issue = r#"[{"number":7,"title":"t","state_reason":"reopened","labels":[],"user":{"login":"a","type":"User"}}]"#;
        Ok(gh_intake::ports::Answer {
            status: 200,
            body: issue.into(),
            etag: Some("\"v1\"".into()),
        })
    }
}

/// The store holds bead `b-7` for issue 7 of `org/app`.
fn issue_seven(ext_ref: &str) -> Result<Vec<gh_intake::store::KnownRef>, String> {
    Ok((ext_ref == "github:org/app#7")
        .then(|| gh_intake::store::KnownRef {
            id: "b-7".into(),
            ext_ref: ext_ref.into(),
            labels: vec![],
        })
        .into_iter()
        .collect())
}

/// Issues 1 to `open` of each repository are open, on one page.
struct Open(u64);

impl gh_intake::ports::Http for Open {
    fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        if !url.contains("/issues?") {
            return Ok((200, b"[]".to_vec()));
        }
        let page: Vec<_> = (1..=self.0)
            .map(|n| {
                serde_json::json!({ "number": n, "title": "t", "body": "b", "labels": [],
                "author_association": "OWNER", "user": { "login": "a", "type": "User" } })
            })
            .collect();
        Ok((200, serde_json::to_vec(&page).unwrap()))
    }
}

#[test_id(tk7r2mc)]
#[test]
fn the_store_is_asked_only_for_the_open_issues_still_to_settle_however_many_are_closed() {
    // Ten times the closed items the store held when this was written.
    const CLOSED: u64 = 6_300;
    let root = checkout();
    let asked = std::cell::RefCell::new(Vec::<String>::new());
    let store = |ext_ref: &str| {
        asked.borrow_mut().push(ext_ref.to_string());
        Ok(vec![])
    };
    let settled: Vec<u64> = (100..100 + CLOSED).collect();
    observe_over(
        &root,
        &Default::default(),
        &Open(2),
        &store,
        serde_json::json!({ "seen": { "org/app": settled, "org/other": [1, 2] }, "untrusted": { "org/app": [], "org/other": [] } }),
    );
    assert_eq!(
        *asked.borrow(),
        [
            "github:org/app#1",
            "github-untrusted:org/app#1",
            "github:org/app#2",
            "github-untrusted:org/app#2",
        ]
    );
}

#[test_id(tb2ms8q)]
#[test]
fn a_settled_reopen_is_read_by_one_offline_ask_and_again_when_its_beads_settle_anew() {
    let (root, record) = (checkout(), Default::default());
    let calls = |last_write: u64| {
        let asked = serde_json::json!({
            "offline": true,
            "catch_up": true,
            "seen": { "org/app": [7], "org/other": [7] },
            "rows": [["b-7", "DONE", last_write]],
        });
        observe_over(&root, &record, &Reopened, &issue_seven, asked).0
    };
    assert_eq!(calls(1), 3, "two pages and the reopen's events");
    assert_eq!(calls(1), 0);
    assert_eq!(calls(2), 1, "settled anew");
}

/// A GitHub listener for the built program: every request is counted, the first is held while
/// `hold` is set until a permit arrives, and the home repo's one open issue is as `reopened` says.
struct Forge {
    api: String,
    asked: Arc<AtomicUsize>,
    down: Arc<AtomicBool>,
    reopened: Arc<AtomicBool>,
    held: std::sync::mpsc::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

fn forge(hold: bool) -> Forge {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
    let api = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let (down, reopened) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let (told, held) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (count, is_down, is_reopened) = (asked.clone(), down.clone(), reopened.clone());
    std::thread::spawn(move || {
        let gate = Arc::new(std::sync::Mutex::new(gate));
        for conn in listener.incoming().flatten() {
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut request = String::new();
            let _ = reader.read_line(&mut request);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            let listing = !request.contains("/events");
            let (status, body) = if is_down.load(Ordering::SeqCst) {
                ("500 Server Error", "{}".to_string())
            } else if listing && is_reopened.load(Ordering::SeqCst) {
                let issue = serde_json::json!([{ "number": 7, "title": "t",
                    "state_reason": "reopened", "labels": [], "user": { "login": "a", "type": "User" } }]);
                ("200 OK", issue.to_string())
            } else {
                ("200 OK", "[]".to_string())
            };
            let etag = if is_reopened.load(Ordering::SeqCst) {
                "v2"
            } else {
                "v1"
            };
            let (gate, told) = (gate.clone(), told.clone());
            std::thread::spawn(move || {
                if hold && first {
                    let _ = told.send(());
                    let _ = gate.lock().unwrap().recv();
                }
                let mut conn = conn;
                let _ = write!(
                    conn,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nETag: \"{etag}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    Forge {
        api,
        asked,
        down,
        reopened,
        held,
        release,
    }
}

/// A release whose broker mints a token, so the built program's GitHub client asks the listener.
fn release() -> testkit::TempDir {
    let root = testkit::TempDir::new("github-intake-release");
    std::fs::create_dir_all(root.path().join("bin")).unwrap();
    testkit::write_exe(
        root.path().join("bin/broker"),
        "#!/bin/sh\necho fixture-token\n",
    );
    root
}

/// Starts another instance of the built program each time it is asked to.
struct Each(Arc<super::World>, testkit::TempDir);

impl Spawn for Each {
    fn start(&self, program: &str) -> Result<Started, String> {
        let mut once = once_over(&self.0, AtomicBool::new(false));
        once.env.push((
            "SPIRA_RELEASE",
            self.1.path().to_string_lossy().into_owned(),
        ));
        once.start(program)
    }
}

/// The program as the scheduler hosts it, over `w`'s run directory.
fn hosted(w: &Arc<super::World>) -> Arc<Hosted> {
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    Arc::new(
        Hosted::new([WORKER.to_string()], Arc::new(Each(w.clone(), release())))
            .on_virtual_clock(VirtualClock::new(0))
            .running(WORKER, ours.effects),
    )
}

fn program(programs: Arc<Hosted>) -> Effects {
    Effects {
        programs: Some(programs),
        ..Effects::default()
    }
}

fn observe_input(api: &str, offline: bool) -> String {
    serde_json::json!({
        "cfg": { "SPIRA_GH_INTAKE_API": api },
        "seen": { "org/app": [] },
        "offline": offline,
    })
    .to_string()
}

#[test_id(t1hy66t)]
#[test]
fn a_second_instance_started_while_the_first_holds_a_long_request_asks_github_nothing() {
    let w = Arc::new(world());
    let github = forge(true);
    let programs = hosted(&w);
    let first = {
        let (e, input) = (program(programs.clone()), observe_input(&github.api, false));
        std::thread::spawn(move || ask(&e, "intake.gh.observe", &input))
    };
    github
        .held
        .recv()
        .expect("the first instance is asking GitHub");
    let before = github.asked.load(Ordering::SeqCst);
    let second = ask(
        &program(programs),
        "intake.gh.observe",
        &observe_input(&github.api, true),
    );
    let made = github.asked.load(Ordering::SeqCst) - before;
    github.release.send(()).unwrap();
    second.expect("the second instance answers");
    first
        .join()
        .unwrap()
        .expect("the first answers once released");
    assert_eq!(made, 0, "requests of an instance that is no start");
}

/// The lifecycle state of issue 7's bead, as the store would answer it now.
struct Store(Arc<std::sync::Mutex<&'static str>>);

impl runtime::facts::FactSource for Store {
    fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
        let mut facts = decider::Facts::default();
        for ask in asks {
            if let decider::Ask::Read { fact, .. } = ask {
                let row = serde_json::json!([{ "bead_id": "b-7", "state": *self.0.lock().unwrap(), "updated_at": 0 }]);
                facts.reads.insert(fact.clone(), row.to_string());
            }
        }
        Ok(facts)
    }
}

/// The row the service registers for `intake.gh`, its GitHub at `api`.
fn registration(api: String) -> runtime::Registration {
    let settings = Settings::from_lookup(&move |k| {
        let fixture: toml::Table = spira_config::process::complete_fixture_text()
            .parse()
            .expect("complete.toml parses");
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_GH_INTAKE_API" => api.clone(),
            "SPIRA_GH_INTAKE_REPO" => "org/app".into(),
            "SPIRA_GH_INTAKE_BEAD_REPO" => HOME_REPO.into(),
            k if k.ends_with("_CALENDAR") => fixture["spira"][spira_config::registry::field_of(k)]
                .as_str()
                .ok_or_else(|| format!("{k} has no value in the complete fixture"))?
                .to_string(),
            _ => "300".into(),
        })
    })
    .expect("the settings resolve");
    spira_runtime::registrations(&settings)
        .into_iter()
        .find(|r| r.name == intake::NAME)
        .expect("intake.gh is registered")
}

/// `intake.gh` as the service registers it, on a virtual clock, its observe the built program's.
struct Scheduler {
    rig: TaskRig,
    github: Forge,
    bead: Arc<std::sync::Mutex<&'static str>>,
    rev: u64,
    runs: usize,
    asked: usize,
}

const STREAM: &str = "task.intake.gh";

impl Scheduler {
    fn new(
        github: Forge,
        observe: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> Scheduler {
        let row = registration(github.api.clone());
        let bead = Arc::new(std::sync::Mutex::new("READY"));
        let mut rig = TaskRig::new(1, row)
            .expect("the row boots")
            .with_facts(Arc::new(Store(bead.clone())))
            .with_sweep()
            .double(intake::OBSERVE, observe);
        for quiet in [
            intake::PUBLISH,
            intake::DIGEST,
            intake::UNVERIFIABLE,
            "watch.publish",
            "store.call",
        ] {
            rig = rig.double(quiet, |_| Ok(String::new()));
        }
        rig.declare(intake::NAME, STREAM, EventKind::new(intake::TICK, ""));
        Scheduler {
            rig,
            github,
            bead,
            rev: 0,
            runs: 0,
            asked: 0,
        }
    }

    /// Restarts over a carry that has read `org/app` and holds no number of it.
    fn seen_app(&mut self, api: String) {
        self.carrying(api, &[]);
    }

    /// [`Scheduler::seen_app`], holding also the `org/app` entry of each map row in `more`.
    fn carrying(&mut self, api: String, more: &[(&str, serde_json::Value)]) {
        let entry = |row: &str, value: &serde_json::Value| {
            (
                runtime::rows::entry_key(row, "org/app"),
                serde_json::json!({ "key": "org/app", "value": value }).to_string(),
            )
        };
        let mut rows = vec![
            entry("seen", &serde_json::json!([])),
            ("asking".into(), r#""none""#.to_string()),
        ];
        rows.extend(more.iter().map(|(row, value)| entry(row, value)));
        self.rig
            .journal
            .commit(&runtime::journal::Turn {
                state: rows
                    .into_iter()
                    .map(|(skey, value)| runtime::journal::StateRow {
                        task: intake::NAME.into(),
                        skey,
                        value,
                        at: 0,
                    })
                    .collect(),
                tasks: [intake::NAME.to_string()].into(),
                ..Default::default()
            })
            .expect("the carry is stored");
        self.rig
            .reopen(registration(api))
            .expect("the runtime restarts");
        self.rig
            .declare(intake::NAME, STREAM, EventKind::new(intake::TICK, ""));
    }

    /// A write to an item the intake filed.
    fn store_wake(&mut self) {
        self.changed("github-refs/watermark");
    }

    fn changed(&mut self, key: &str) {
        self.rev += 1;
        let change = StoreChanged {
            rev: self.rev,
            keys: vec![key.into()],
            reload: false,
            after: None,
            unmoved: vec![],
        };
        self.rig
            .deliver(STORE_STREAM, change.kind())
            .expect("the store wake");
    }

    fn delivery(&mut self) {
        self.rev += 1;
        let change = ForgeChanged {
            repository: "org/app".into(),
            kind: ForgeKind::Issue,
            number: Some(self.rev),
            action: None,
            made_ms: None,
        };
        self.rig
            .deliver(FORGE_STREAM, change.kind())
            .expect("the delivery");
    }

    /// The causes of the runs begun and the requests GitHub got since the last look.
    fn since(&mut self) -> (Vec<String>, usize) {
        let said = |r: &runtime::wide::Fields, k: &str| match r.get(k) {
            Some(runtime::wide::Value::Str(v)) => v.clone(),
            _ => String::new(),
        };
        let runs: Vec<String> = self
            .rig
            .wide_records()
            .iter()
            .filter(|r| said(r, "task") == intake::NAME && !said(r, "cause").is_empty())
            .map(|r| said(r, "cause"))
            .collect();
        let new = runs[self.runs..].to_vec();
        self.runs = runs.len();
        let asked = self.github.asked.load(Ordering::SeqCst);
        let made = asked - std::mem::replace(&mut self.asked, asked);
        (new, made)
    }

    /// Lets every due of the next `ms` run, one millisecond at a time through the first few.
    fn settle(&mut self, ms: u64) -> Vec<(Vec<String>, usize)> {
        let mut seen = vec![self.since()];
        for _ in 0..5 {
            self.rig.advance(1).expect("the clock moves");
            seen.push(self.since());
        }
        self.rig.advance(ms).expect("the clock moves");
        seen.push(self.since());
        seen.retain(|(runs, made)| !runs.is_empty() || *made > 0);
        seen
    }
}

/// Every request of `seen` was made in a run a delivery or a due began, and some were made.
fn caused(what: &str, seen: &[(Vec<String>, usize)]) {
    assert!(
        seen.iter().any(|(_, made)| *made > 0),
        "{what} reads GitHub: {seen:?}"
    );
    for (runs, made) in seen.iter().filter(|(_, made)| *made > 0) {
        assert!(
            !runs.is_empty() && runs.iter().all(|c| c == "forge" || c == "timer"),
            "{what}: {made} request(s) in a run caused by {runs:?}: {seen:?}"
        );
    }
}

fn quiet(what: &str, seen: &[(Vec<String>, usize)]) {
    let made: usize = seen.iter().map(|(_, made)| made).sum();
    assert_eq!(made, 0, "{what}: {seen:?}");
}

#[test_id(tcnyr5l)]
#[test]
fn an_idle_hour_of_store_wakes_each_reaching_a_fresh_instance_asks_github_nothing() {
    let w = Arc::new(world());
    let github = forge(false);
    let kept = hosted(&w);
    ask(
        &program(kept.clone()),
        "intake.gh.observe",
        &observe_input(&github.api, false),
    )
    .expect("the program's start reads");
    let each = w.clone();
    let mut s = Scheduler::new(github, move |input| {
        // The kept instance is busy elsewhere, so the host starts one more for this ask.
        ask(&program(hosted(&each)), "intake.gh.observe", input)
    });
    s.since();
    let mut made = 0;
    for _ in 0..60 {
        s.store_wake();
        made += s.settle(60_000).iter().map(|(_, m)| m).sum::<usize>();
    }
    assert_eq!(made, 0, "requests in an idle hour of 60 store wakes");
}

#[test_id(tw3t2h6)]
#[test]
fn every_read_intake_keeps_is_made_in_a_run_a_delivery_or_a_due_began() {
    let w = Arc::new(world());
    let effects = program(hosted(&w));
    let _door = holding_door(&w.root.path().join("no-store.sock"));
    let github = forge(false);
    let api = github.api.clone();
    let mut s = Scheduler::new(github, move |input| {
        ask(&effects, "intake.gh.observe", input)
    });
    s.seen_app(api);

    s.store_wake();
    caused("a start", &s.settle(1_000));
    s.store_wake();
    quiet("a store wake after the start", &s.settle(1_000));

    s.delivery();
    caused("a delivery", &s.settle(1_000));

    s.github.down.store(true, Ordering::SeqCst);
    s.delivery();
    caused("a delivery GitHub fails", &s.settle(1_000));
    s.github.down.store(false, Ordering::SeqCst);
    s.store_wake();
    quiet("a store wake before the retry is due", &s.settle(1_000));
    caused("the retry's due", &s.settle(decider::RETRY_BASE_MS));

    s.github.reopened.store(true, Ordering::SeqCst);
    s.delivery();
    caused("a delivery of the reopen", &s.settle(1_000));
    s.store_wake();
    quiet(
        "a store wake with the reopened issue's bead in flight",
        &s.settle(1_000),
    );
    s.since();
    s.changed("lifecycle/b-7");
    assert_eq!(s.settle(1_000), [], "a lease renewal wakes nothing");
    *s.bead.lock().unwrap() = "LANDED";
    s.changed("gh-closeout/b-7");
    caused("the settled reopen", &s.settle(1_000));
    s.store_wake();
    quiet("a store wake after the settled reopen", &s.settle(1_000));
}

#[test_id(t6yv0wt)]
#[test]
fn a_new_instance_owes_the_read_only_once_none_is_left_or_the_scheduler_changed() {
    let root = checkout();
    let run = root.path().join("run");
    let http = Pages { down: 0.into() };
    let owes = || offline_ask(&root, &Default::default(), &http).1.owes;
    let reads = || assert_eq!(catch_up(&root, &Default::default(), &http).0, 2);
    let marker = run.join(intake::STARTED_FILE);
    let first = join(&run, 1).expect("the first instance");
    std::fs::remove_file(&marker).expect("a start is marked");
    reads();
    let second = join(&run, 1).expect("an instance beside it");
    assert!(!owes(), "a second instance is no start");
    assert!(!marker.exists(), "a second instance marks none");
    drop((first, second));
    let restarted = join(&run, 1).expect("an instance after the program's exit");
    assert!(owes(), "a restart after the last exit is a start");
    reads();
    let _next = join(&run, 2).expect("an instance of a new scheduler");
    assert!(owes(), "another scheduler's record is not this one's");
    drop(restarted);
}

/// A content door whose contract check is unsettled: the create is recorded, and the hold on it
/// answers with the bead.
fn unsettled_door(socket: &std::path::Path) -> std::sync::mpsc::Receiver<String> {
    door(socket, "[]")
}

/// A door whose store holds bead `b-7` for issue 7 of `org/app`.
fn holding_door(socket: &std::path::Path) -> std::sync::mpsc::Receiver<String> {
    door(
        socket,
        r#"[{"id":"b-7","external_ref":"github:org/app#7","labels":[]}]"#,
    )
}

fn door(socket: &std::path::Path, held: &'static str) -> std::sync::mpsc::Receiver<String> {
    let listener = std::os::unix::net::UnixListener::bind(socket).unwrap();
    let (heard, calls) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut from = BufReader::new(&stream);
            let mut line = String::new();
            if from.read_line(&mut line).is_err() {
                continue;
            }
            let head: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            let argv = head.get("argv").unwrap_or(&head).as_array().unwrap();
            let mut body = vec![0; head["len"].as_u64().unwrap_or(0) as usize];
            std::io::Read::read_exact(&mut from, &mut body).unwrap();
            let (verb, sub) = (argv[0].as_str().unwrap(), argv[1].as_str().unwrap());
            let (code, out) = match (verb, sub) {
                ("content", "ref") => (0, held),
                ("content", "create") => (2, "parked wf-1\n"),
                ("filing-await", "wf-1") => (0, "sp-new\n"),
                _ => (2, "unexpected"),
            };
            let _ = heard.send(format!("{verb} {sub}"));
            let _ = write!(
                &stream,
                "{{\"exit_code\":{code},\"len\":{}}}\n{out}",
                out.len()
            );
        }
    });
    calls
}

/// Lets the start of `intake.gh` and the `settle` ms after it run, leaves unanswered the read the
/// due `after` ms later asks, restarts the runtime and its programs at once, and returns what the
/// observe is asked by that read's deadline. GitHub fails until that due when `failing`.
fn asked_after_a_cut(
    failing: bool,
    settle: u64,
    after: u64,
    cut: fn(&intake::ObserveIn) -> bool,
) -> Vec<intake::ObserveIn> {
    let w = Arc::new(world());
    let github = forge(false);
    github.down.store(failing, Ordering::SeqCst);
    let api = github.api.clone();
    let effects = Arc::new(std::sync::Mutex::new(program(hosted(&w))));
    let running = effects.clone();
    let mut s = Scheduler::new(github, move |input| {
        ask(&running.lock().unwrap(), "intake.gh.observe", input)
    });
    let asks = |rig: &TaskRig, from: usize| -> Vec<intake::ObserveIn> {
        rig.requested()[from..]
            .iter()
            .filter(|r| r.name == intake::OBSERVE)
            .map(|r| serde_json::from_str(&r.input).unwrap())
            .collect()
    };
    s.store_wake();
    s.rig.advance(settle).expect("the start's dues run");
    s.github.down.store(false, Ordering::SeqCst);
    s.rig = s.rig.hanging(intake::OBSERVE);
    let before = s.rig.requested().len();
    s.rig.advance(after).expect("the due runs");
    let out = asks(&s.rig, before);
    assert!(out.iter().any(cut), "the read to be cut is out: {out:?}");
    let deadline = s.rig.now() + intake::OBSERVE_DEADLINE_MS;
    let before = s.rig.requested().len();
    *effects.lock().unwrap() = program(hosted(&w));
    s.rig
        .reopen(registration(api))
        .expect("the runtime restarts");
    s.rig
        .declare(intake::NAME, STREAM, EventKind::new(intake::TICK, ""));
    s.rig
        .advance(deadline - s.rig.now())
        .expect("the clock reaches the deadline");
    asks(&s.rig, before)
}

#[test_id(t1ra4nn)]
#[test]
fn a_retry_read_a_restart_cut_is_made_again_by_its_deadline() {
    let asked = asked_after_a_cut(true, 1, decider::RETRY_BASE_MS, |ask| !ask.offline);
    let whole = asked.iter().filter(|a| !a.offline).count();
    assert_eq!(whole, 1, "one more whole read: {asked:?}");
}

#[test_id(tduo1f4)]
#[test]
fn an_owed_first_read_a_restart_cut_is_made_again_by_its_deadline() {
    let asked = asked_after_a_cut(false, 0, 1, |ask| ask.catch_up);
    let catch_ups = asked.iter().filter(|a| a.catch_up).count();
    assert_eq!(catch_ups, 1, "one more catch-up: {asked:?}");
}

#[test_id(to5qye0)]
#[test]
fn a_work_filing_that_meets_an_unsettled_verdict_is_filed_within_its_acts_deadline() {
    let dir = testkit::TempDir::new("intake-unsettled");
    let socket = dir.path().join("lc.sock");
    let calls = unsettled_door(&socket);
    let act = intake::Filing {
        title: "t".into(),
        ext_ref: "github:o/r#1".into(),
        bead_repo: "r".into(),
        author: "alice".into(),
        text: "b".into(),
        reopen_of: vec![],
        reopen: None,
    };
    let input = serde_json::to_string(&intake::Pinned {
        cfg: Default::default(),
        act,
    })
    .unwrap();
    assert_eq!(
        worker_github::intake_gh::run_file_work(&socket, &input),
        Ok("filed github:o/r#1".into())
    );
    assert_eq!(
        calls.try_iter().collect::<Vec<_>>(),
        ["content ref", "content create", "filing-await wf-1"]
    );
    assert!(u128::from(intake::FILE_DEADLINE_MS) >= spira_store::lc_call::PARKED_WAIT.as_millis());
}

#[test_id(tv4pn9s)]
#[test]
fn a_new_issue_of_a_repository_given_up_on_is_filed_by_a_restarts_catch_up() {
    let (root, record) = (checkout(), std::sync::Mutex::new(ReadRecord::default()));
    let github = forge(false);
    let api = github.api.clone();
    let mut s = Scheduler::new(github, move |input| {
        let asked = serde_json::from_str(input).expect("the ask");
        let (_, snap) = observe_over(&root, &record, &Open(1), &no_refs, asked);
        serde_json::to_string(&snap).map_err(|e| e.to_string())
    });
    s.rig = s.rig.double("intake.gh.file_work", |_| Ok(String::new()));
    let spent = serde_json::json!(
        { "bead_repo": HOME_REPO, "count": 6, "since": 1, "why": "no answer", "due": null }
    );
    s.carrying(
        api,
        &[("open", serde_json::json!([954])), ("failing", spent)],
    );
    s.store_wake();
    s.settle(1_000);
    let filed: Vec<_> = s
        .rig
        .requested()
        .iter()
        .filter(|r| r.name == "intake.gh.file_work")
        .collect();
    assert!(
        matches!(&filed[..], [f] if f.input.contains("github:org/app#1")),
        "{filed:?}"
    );
}

#[test_id(tz6rb4k)]
#[test]
fn a_repository_whose_retries_are_spent_is_read_on_a_look_and_after_a_restart() {
    let w = Arc::new(world());
    let github = forge(false);
    let api = github.api.clone();
    let effects = Arc::new(std::sync::Mutex::new(program(hosted(&w))));
    let running = effects.clone();
    let mut s = Scheduler::new(github, move |input| {
        ask(&running.lock().unwrap(), "intake.gh.observe", input)
    });
    s.seen_app(api.clone());
    s.store_wake();
    s.settle(1_000);
    s.github.down.store(true, Ordering::SeqCst);
    s.delivery();
    s.settle(decider::RETRY_BASE_MS << decider::RETRIES);
    s.store_wake();
    quiet("a store wake once the retries are spent", &s.settle(1_000));

    let look = runtime::Look {
        task: Some(intake::NAME.into()),
        actor: "op".into(),
        reason: "r".into(),
    };
    s.rig
        .deliver(runtime::event::LOOK_STREAM, look.kind())
        .expect("the look");
    assert!(
        s.settle(1_000).iter().any(|(_, made)| *made > 0),
        "a look reads"
    );
    s.store_wake();
    quiet("a store wake after the look", &s.settle(1_000));

    *effects.lock().unwrap() = program(hosted(&w));
    s.rig
        .reopen(registration(api))
        .expect("the runtime restarts");
    s.rig
        .declare(intake::NAME, STREAM, EventKind::new(intake::TICK, ""));
    (s.runs, s.asked) = (0, s.github.asked.load(Ordering::SeqCst));
    s.store_wake();
    caused("a restart", &s.settle(1_000));
    s.store_wake();
    quiet("a store wake after the restart's read", &s.settle(1_000));
}

/// GitHub for the delivery test: each request's path is kept, and the open issues of every
/// repository are `open` once it is set.
fn github_with_issue(open: Arc<AtomicBool>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
    let api = format!("http://{}", listener.local_addr().unwrap());
    let paths = Arc::new(std::sync::Mutex::new(vec![]));
    let kept = paths.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut request = String::new();
            let _ = reader.read_line(&mut request);
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            kept.lock()
                .unwrap()
                .push(request.split_whitespace().nth(1).unwrap_or("").to_string());
            let body = if open.load(Ordering::SeqCst) && request.contains("/issues?") {
                serde_json::json!([{ "number": 8, "title": "t", "body": "b", "labels": [],
                    "author_association": "OWNER", "user": { "login": "a", "type": "User" } }])
                .to_string()
            } else {
                "[]".to_string()
            };
            let mut conn = conn;
            let _ = write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"v{}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
                body.len()
            );
        }
    });
    (api, paths)
}

/// Counts the programs the host starts.
struct Starts(Each, Arc<AtomicUsize>);

impl Spawn for Starts {
    fn start(&self, program: &str) -> Result<Started, String> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.start(program)
    }
}

#[test_id(t5d2n8c)]
#[test]
fn one_issue_delivery_asks_github_about_its_repository_alone_and_costs_two_reference_lookups_three_filing_calls_and_one_started_program(
) {
    let w = Arc::new(world_of(&[("other-a", "org/a"), ("other-b", "org/b")]));
    let door = unsettled_door(&w.root.path().join("no-store.sock"));
    let open = Arc::new(AtomicBool::new(false));
    let (api, paths) = github_with_issue(open.clone());
    let counter = w.root.path().join("tokens");
    let release = testkit::TempDir::new("github-intake-release");
    std::fs::create_dir_all(release.path().join("bin")).unwrap();
    testkit::write_exe(
        release.path().join("bin/broker"),
        &format!(
            "#!/bin/sh\necho minted >> {}\necho fixture-token\n",
            counter.display()
        ),
    );
    let started = Arc::new(AtomicUsize::new(0));
    let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
    let ours = declared.into_iter().find(|d| d.program == WORKER).unwrap();
    let programs = Arc::new(
        Hosted::new(
            [WORKER.to_string()],
            Arc::new(Starts(Each(w.clone(), release), started.clone())),
        )
        .on_virtual_clock(VirtualClock::new(0))
        .running(WORKER, ours.effects),
    );
    let effects = Arc::new(program(programs));
    let github = Forge {
        api: api.clone(),
        ..forge(false)
    };
    let observed = effects.clone();
    let filed = effects.clone();
    let mut s = Scheduler::new(github, move |input| {
        ask(&observed, "intake.gh.observe", input)
    });
    s.rig = s.rig.double(intake::FILE_WORK, move |input| {
        ask(&filed, "intake.gh.file_work", input)
    });
    s.seen_app(api.clone());
    s.store_wake();
    s.settle(1_000);

    let (paths_before, starts_before) = (
        paths.lock().unwrap().len(),
        started.load(Ordering::SeqCst)
            + std::fs::read_to_string(&counter).map_or(0, |t| t.lines().count()),
    );
    door.try_iter().for_each(drop);
    let requested_before = s.rig.requested().len();
    open.store(true, Ordering::SeqCst);
    s.delivery();
    s.settle(1_000);

    let asked: Vec<String> = paths.lock().unwrap()[paths_before..].to_vec();
    let own = "/repos/org/app/"; // not a path: the forge API's route for the delivered repository
    assert!(
        asked.iter().any(|p| p.contains("/issues?")) && asked.iter().all(|p| p.starts_with(own)),
        "only the delivered repository is read: {asked:?}"
    );
    assert_eq!(
        door.try_iter().collect::<Vec<_>>(),
        [
            "content ref",
            "content ref",
            "content ref",
            "content create",
            "filing-await wf-1"
        ],
        "the observe's two lookups, then the filing's calls on the store"
    );
    let requests: Vec<_> = s.rig.requested()[requested_before..]
        .iter()
        .map(|r| r.name.clone())
        .collect();
    assert!(
        requests.iter().any(|n| n == intake::FILE_WORK),
        "the issue is filed: {requests:?}"
    );
    assert_eq!(
        requests.iter().filter(|n| *n == "store.call").count(),
        0,
        "{requests:?}"
    );
    let starts = started.load(Ordering::SeqCst)
        + std::fs::read_to_string(&counter).map_or(0, |t| t.lines().count())
        - starts_before;
    assert_eq!(
        starts, 1,
        "programs started: the broker's token for the one observe"
    );
}

/// How far the simulated GitHub's list of open issues runs behind its deliveries.
const LAG_MS: u64 = 5_000;

/// `org/app`'s issues on a clock the test moves: one issue by number is as it is now, the list of
/// open issues as it was [`LAG_MS`] ago.
#[derive(Default)]
struct Lagging {
    now: std::sync::atomic::AtomicU64,
    /// (when, number, the state it took)
    changes: std::sync::Mutex<Vec<(u64, u64, &'static str)>>,
    /// The list never moves.
    stuck: AtomicBool,
    /// Every URL asked for.
    asked: std::sync::Mutex<Vec<String>>,
}

impl Lagging {
    fn state(&self, number: u64, at: u64) -> Option<&'static str> {
        let changes = self.changes.lock().unwrap();
        let last = changes.iter().rev().find(|c| c.1 == number && c.0 <= at)?;
        Some(last.2)
    }
}

impl gh_intake::ports::Http for Lagging {
    fn get(&self, url: &str, _: u64) -> Result<(u16, Vec<u8>), String> {
        let now = self.now.load(Ordering::SeqCst);
        let at = "2026-12-24T20:18:43Z";
        self.asked.lock().unwrap().push(url.to_string());
        let body = if url.contains("/issues?") {
            let listed = (!self.stuck.load(Ordering::SeqCst) && url.contains("org/app"))
                .then(|| now.checked_sub(LAG_MS))
                .flatten();
            let open: Vec<_> = (1..=2u64)
                .filter(|n| listed.is_some_and(|then| self.state(*n, then) == Some("open")))
                .map(|n| {
                    serde_json::json!({ "number": n, "title": "t", "body": "b", "labels": [],
                    "author_association": "OWNER", "user": { "login": "a", "type": "User" } })
                })
                .collect();
            serde_json::json!(open)
        } else if url.contains("events") {
            serde_json::json!([{ "event": "closed", "commit_id": null, "created_at": at }])
        } else {
            let number = url
                .rsplit('/')
                .next()
                .and_then(|n| n.parse().ok())
                .expect("a number");
            match self.state(number, now) {
                Some("deleted") | None => return Ok((404, vec![])),
                Some(state) => serde_json::json!({ "number": number, "state": state,
                    "state_reason": "completed", "closed_at": at }),
            }
        };
        Ok((200, serde_json::to_vec(&body).unwrap()))
    }
}

/// `intake.gh` over a [`Lagging`] GitHub; a filing puts its ref in the store.
struct Told {
    s: Scheduler,
    github: Arc<Lagging>,
}

impl Told {
    /// A restart has read `org/app`, its list showing `open` there, each already seen.
    fn new(open: &[u64]) -> Told {
        let github = Arc::new(Lagging::default());
        github.now.store(LAG_MS, Ordering::SeqCst);
        github
            .changes
            .lock()
            .unwrap()
            .extend(open.iter().map(|n| (0, *n, "open")));
        let (root, record) = (checkout(), std::sync::Mutex::new(ReadRecord::default()));
        let filed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (seen, held) = (github.clone(), filed.clone());
        let listener = forge(false);
        let api = listener.api.clone();
        let mut s = Scheduler::new(listener, move |input| {
            let by_ref = |ext_ref: &str| {
                let held = held.lock().unwrap();
                Ok(held
                    .iter()
                    .filter(|r| *r == ext_ref)
                    .map(|r| gh_intake::store::KnownRef {
                        id: "b-7".into(),
                        ext_ref: r.clone(),
                        labels: vec![],
                    })
                    .collect())
            };
            let asked = serde_json::from_str(input).expect("the ask");
            let (_, snap) = observe_over(&root, &record, &*seen, &by_ref, asked);
            serde_json::to_string(&snap).map_err(|e| e.to_string())
        });
        s.rig = s.rig.double(intake::FILE_WORK, move |input| {
            let pinned: intake::Pinned<intake::Filing> =
                serde_json::from_str(input).expect("a filing");
            filed.lock().unwrap().push(pinned.act.ext_ref);
            Ok(String::new())
        });
        let held = serde_json::json!(open);
        s.carrying(api, &[("seen", held.clone()), ("open", held)]);
        s.store_wake();
        s.settle(1_000);
        Told { s, github }
    }

    fn pass(&mut self, ms: u64) {
        self.github.now.fetch_add(ms, Ordering::SeqCst);
        self.s.settle(ms);
    }

    /// Issue `number` takes `state` now, and its delivery says `action`.
    fn change(&mut self, number: u64, state: &'static str, action: &str) {
        let now = self.github.now.load(Ordering::SeqCst);
        self.github
            .changes
            .lock()
            .unwrap()
            .push((now, number, state));
        self.s.rev += 1;
        let change = ForgeChanged {
            repository: "org/app".into(),
            kind: ForgeKind::Issue,
            number: Some(number),
            action: Some(action.into()),
            made_ms: None,
        };
        self.s
            .rig
            .deliver(FORGE_STREAM, change.kind())
            .expect("the delivery");
    }

    fn asked_for(&self, name: &str) -> Vec<String> {
        let requested = self.s.rig.requested();
        let of = requested.iter().filter(|r| r.name == name);
        of.map(|r| r.input.clone()).collect()
    }

    fn filed(&self) -> Vec<String> {
        let filings = self.asked_for(intake::FILE_WORK).into_iter();
        filings
            .map(|input| {
                let pinned: intake::Pinned<intake::Filing> =
                    serde_json::from_str(&input).expect("a filing");
                pinned.act.ext_ref
            })
            .collect()
    }

    fn conditions(&self) -> Vec<String> {
        self.asked_for("watch.publish")
    }

    /// No due is left: hours pass with no run.
    fn idle(&mut self) {
        self.s.since();
        self.s.rig.advance(7_200_000).expect("the clock moves");
        assert_eq!(self.s.since().0, Vec::<String>::new());
    }
}

#[test_id(t3tl1i1)]
#[test]
fn issues_the_list_does_not_show_yet_are_each_filed_once_with_no_later_delivery() {
    let mut t = Told::new(&[]);
    t.change(1, "open", "opened");
    t.change(2, "open", "opened");
    assert_eq!(t.filed(), Vec::<String>::new(), "the list is behind");
    t.pass(decider::RETRY_BASE_MS);
    assert_eq!(t.filed(), ["github:org/app#1", "github:org/app#2"]);
    t.pass(decider::RETRY_BASE_MS << decider::RETRIES);
    assert_eq!(t.filed().len(), 2);
    assert_eq!(t.conditions(), Vec::<String>::new());
    t.idle();
}

#[test_id(tc9wd3k)]
#[test]
fn a_close_the_list_lags_is_published_with_no_later_delivery() {
    let mut t = Told::new(&[1]);
    t.change(1, "closed", "closed");
    t.pass(decider::RETRY_BASE_MS);
    let published = t.asked_for(intake::PUBLISH);
    let last = published.last().expect("a transition");
    assert!(
        last.contains(&format!("issue/{HOME_REPO}/1")) && last.contains(r#""CLOSED""#),
        "{published:?}"
    );
    assert_eq!(t.filed(), Vec::<String>::new());
    t.idle();
}

#[test_id(tx2fk8n)]
#[test]
fn an_issue_closed_or_deleted_before_it_was_read_files_nothing_and_waits_for_nothing() {
    for (state, action) in [("closed", "closed"), ("deleted", "deleted")] {
        let mut t = Told::new(&[]);
        t.change(1, "open", "opened");
        let github = t.github.clone();
        let asked = || github.asked.lock().unwrap().clone();
        let by_number = asked().iter().any(|url| url.ends_with("issues/1"));
        assert!(by_number, "{action}: the opened issue is awaited");
        t.change(1, state, action);
        let settled = asked();
        t.s.rig.advance(7_200_000).expect("the clock moves");
        assert_eq!(asked(), settled, "{action}: no retry reads GitHub");
        assert_eq!(t.filed(), Vec::<String>::new(), "{action}");
        assert_eq!(t.conditions(), Vec::<String>::new(), "{action}");
        t.idle();
    }
}

#[test_id(tw6hp1s)]
#[test]
fn an_issue_the_list_never_shows_is_named_once_its_retries_are_spent() {
    let mut t = Told::new(&[]);
    t.github.stuck.store(true, Ordering::SeqCst);
    t.change(1, "open", "opened");
    for retry in 0..decider::RETRIES {
        assert_eq!(t.conditions(), Vec::<String>::new(), "before retry {retry}");
        t.pass(decider::RETRY_BASE_MS << retry);
    }
    let said = t.conditions();
    let last = said.last().expect("a condition");
    assert!(
        last.contains("org/app#1") && last.contains(&format!(r#""set":{{"{HOME_REPO}""#)),
        "{said:?}"
    );
    t.idle();
}

#[test_id(tn5rb2v)]
#[test]
fn an_issue_still_waited_for_across_a_restart_is_filed_once() {
    let mut t = Told::new(&[]);
    t.change(1, "open", "opened");
    t.github.stuck.store(true, Ordering::SeqCst);
    let api = t.s.github.api.clone();
    t.s.rig
        .reopen(registration(api))
        .expect("the runtime restarts");
    t.s.rig
        .declare(intake::NAME, STREAM, EventKind::new(intake::TICK, ""));
    t.s.runs = 0;
    t.pass(1_000);
    assert_eq!(t.filed(), Vec::<String>::new(), "the list is still behind");
    t.github.stuck.store(false, Ordering::SeqCst);
    t.pass(decider::RETRY_BASE_MS);
    assert_eq!(t.filed(), ["github:org/app#1"]);
}
