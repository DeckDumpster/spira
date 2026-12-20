use super::*;
use runtime::ports::VirtualClock;
use spira_store::lc_call::{Reply, Transport};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PAGE: &str = "wiki/projects/p/designs/d.md";
const LINK: &str = "https://claude.ai/artifact/d";
const POST: [&str; 5] = ["post", "--page", PAGE, "--doc", LINK];

type Said = std::rc::Rc<std::cell::RefCell<Vec<(String, serde_json::Value)>>>;

const FILE_WITHIN: u64 = 1_000;
const LAND_WITHIN: u64 = 5_000;
const NOW_S: u64 = 7;
const LABEL: &str = "needs-the-operator";
const ASK: &str = "## Question\nApprove the design?\n\n## Default\nLeave it in review.\n\n## Class basis\nIt is a design.\n\n## What was read\nwiki/projects/p/designs/base.md says nothing of this.\n";

fn mailer(f: &Fx) -> Mailer {
    let root = f.dir.path().to_path_buf();
    let kinds = testkit::manifest_dir().join("../spira/mail/kinds");
    let env = mail::env::Env::from_config(root.clone(), &|k| {
        Ok(match k {
            "SPIRA_MAIL" => root.join("mail").display().to_string(),
            "SPIRA_MAIL_KINDS" => kinds.display().to_string(),
            "SPIRA_MAIL_INDEX" => root.join("mail-index").display().to_string(),
            "SPIRA_RUN" => root.join("run").display().to_string(),
            "SPIRA_ASK_LABEL" => LABEL.into(),
            "SPIRA_DB" => "db".into(),
            "SPIRA_ID_PREFIX" => "sp".into(),
            "SPIRA_OPERATOR_ACTOR" => "operator".into(),
            "SPIRA_MAIL_MUTE" => "0".into(),
            "SPIRA_STATUTE_GUARDS" => String::new(),
            "SPIRA_LOOM_BUDGET_MS" => "100".into(),
            "SPIRA_MAIL_REPEAT_WINDOW" => "3600".into(),
            "SPIRA_MAIL_TIDY_FRESH" => "3600".into(),
            other => return Err(format!("unscripted key {other}")),
        })
    })
    .unwrap();
    Mailer {
        env,
        bd: Box::new(Beads(f.duties.clone())),
    }
}

/// A duty store that keeps what `create-duty` is given and answers `list-duties` from it.
#[derive(Default)]
struct Duties {
    made: Mutex<Vec<Vec<String>>>,
    refuse_text_containing: Mutex<Option<String>>,
    /// Duties already held: state, text, opened_at.
    held: Mutex<Vec<(String, String, u64)>>,
    asks: Mutex<Vec<AskRow>>,
}

#[derive(Clone)]
struct AskRow {
    id: String,
    title: String,
    body: String,
    /// The quote of the answer, once closed.
    answered: Option<String>,
}

impl Duties {
    fn asks(&self) -> Vec<AskRow> {
        self.asks.lock().unwrap().clone()
    }
    fn hold_ask(&self, title: &str, body: &str) -> String {
        let mut asks = self.asks.lock().unwrap();
        let id = format!("sp-ask{}", asks.len() + 1);
        asks.push(AskRow {
            id: id.clone(),
            title: title.into(),
            body: body.into(),
            answered: None,
        });
        id
    }
}

struct Beads(Arc<Duties>);

impl mail::bead::Bd for Beads {
    fn run(&self, args: &[String], stdin: Option<&str>) -> mail::bead::BdOut {
        use mail::bead::BdOut;
        match args[0].as_str() {
            "create" => BdOut::ok(self.0.hold_ask(&args[1], stdin.unwrap_or(""))),
            "list" => BdOut::ok("[]"),
            _ => BdOut::ok(""),
        }
    }
    fn close(&self, _: &str, _: &str) -> Result<(), spira_store::lc_call::LcError> {
        Ok(())
    }
    fn ensure_ask(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
}

impl Duties {
    fn made(&self) -> Vec<Vec<String>> {
        self.made.lock().unwrap().clone()
    }
    fn refusing(&self, part: Option<&str>) {
        *self.refuse_text_containing.lock().unwrap() = part.map(str::to_string);
    }
}

fn flag(argv: &[String], name: &str) -> String {
    let i = argv.iter().position(|a| a == name).unwrap();
    argv[i + 1].clone()
}

impl Transport for Duties {
    fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
        let ok = |out: String| {
            Ok(Reply {
                code: 0,
                out,
                err: String::new(),
                read_ended: false,
            })
        };
        let mut made = self.made.lock().unwrap();
        match argv[0].as_str() {
            "create-duty" => {
                let text = flag(argv, "--text");
                if self
                    .refuse_text_containing
                    .lock()
                    .unwrap()
                    .as_deref()
                    .is_some_and(|p| text.contains(p))
                {
                    return Ok(Reply {
                        code: 3,
                        out: String::new(),
                        err: "the store is not taking duties".into(),
                        read_ended: false,
                    });
                }
                made.push(argv.to_vec());
                ok(serde_json::json!({ "duty_id": format!("du-{:08}", made.len()) }).to_string())
            }
            "list-duties" => {
                let state = flag(argv, "--state");
                let held = self.held.lock().unwrap();
                let rows: Vec<_> = made
                    .iter()
                    .filter(|_| state == "WAITING")
                    .map(|a| serde_json::json!({ "text": flag(a, "--text"), "opened_at": NOW_S }))
                    .chain(
                        held.iter()
                            .filter(|h| h.0 == state)
                            .map(|h| serde_json::json!({ "text": h.1, "opened_at": h.2 })),
                    )
                    .collect();
                ok(serde_json::json!({ "duties": rows, "next": null }).to_string())
            }
            "fact" if argv[1] == "list" => ok("[]".into()),
            "plan" => {
                assert_eq!(flag(argv, "--label"), LABEL);
                let items: Vec<_> = self
                    .asks()
                    .iter()
                    .filter(|a| a.answered.is_none())
                    .map(|a| serde_json::json!({ "id": a.id, "title": a.title, "description": a.body }))
                    .collect();
                ok(serde_json::json!({ "watermark": 1, "items": items }).to_string())
            }
            "close-ask" => {
                assert_eq!(flag(argv, "--exit"), "answered");
                let mut asks = self.asks.lock().unwrap();
                let ask = asks.iter_mut().find(|a| a.id == argv[1]).unwrap();
                ask.answered = Some(flag(argv, "--quote"));
                ok(String::new())
            }
            other => Err(format!("unscripted {other}")),
        }
    }
}

struct Fx {
    dir: testkit::TempDir,
    said: Said,
    duties: Arc<Duties>,
}

fn fx() -> Fx {
    let dir = testkit::TempDir::new("design-review");
    std::fs::create_dir_all(dir.path().join("w/wiki/projects/p/designs")).unwrap();
    std::fs::write(dir.path().join("w").join(PAGE), "# The Design\n\nbody\n").unwrap();
    Fx {
        dir,
        said: Said::default(),
        duties: Arc::default(),
    }
}

fn go(f: &Fx, argv: &[&str], stdin: &str) -> Outcome {
    let ports = Ports {
        run_dir: f.dir.path().join("run"),
        wiki: f.dir.path().join("w"),
        clock: Box::new(VirtualClock::new(7_000)),
        stdin: stdin.into(),
        say: {
            let said = f.said.clone();
            Box::new(move |topic, value| {
                said.borrow_mut().push((topic.into(), value.clone()));
                Ok(())
            })
        },
        store: Ok(LcClient::over(f.duties.clone(), false)),
        windows: Ok(Windows {
            file_secs: FILE_WITHIN,
            land_secs: LAND_WITHIN,
        }),
        mail: Ok(mailer(f)),
    };
    run(
        &argv.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        &ports,
    )
}

#[test_id(tdr0001)]
#[test]
fn a_post_records_the_doc_and_says_opened_and_a_repost_keeps_the_ask() {
    let f = fx();
    let o = go(&f, &POST, ASK);
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(o.stdout, format!("{LINK}\n"));
    let r = load(&f.dir.path().join("run"), PAGE).unwrap().unwrap();
    assert_eq!(
        (r.surface.as_str(), r.url.as_str(), r.state.as_str()),
        ("doc", LINK, "open")
    );
    assert_eq!((r.version, r.posted_at_ms), (1, 7_000));
    assert_eq!(
        go(&f, &["status"], "").stdout,
        format!("{PAGE} open version 1 {LINK} at 7000\n")
    );
    assert_eq!(go(&f, &POST, "").code, 0);
    let said = f.said.borrow();
    assert_eq!(said.len(), 2);
    for (topic, v) in said.iter() {
        assert_eq!(topic, "review/wiki__projects__p__designs__d.md");
        assert_eq!(
            (&v["kind"], &v["surface"], &v["ask"]),
            (&"opened".into(), &"doc".into(), &ASK.trim().into())
        );
    }
}

#[test_id(tdr0002)]
#[test]
fn a_post_without_a_doc_link_is_refused_saying_what_to_give() {
    let f = fx();
    for argv in [&POST[..3], &["post", "--page", PAGE, "--doc", " "]] {
        let o = go(&f, argv, "the ask");
        assert_eq!(o.code, 2, "{argv:?}");
        assert!(o.stderr.contains("--doc <link>"), "{}", o.stderr);
    }
    assert!(load(&f.dir.path().join("run"), PAGE).unwrap().is_none());
    assert!(f.said.borrow().is_empty());
}

#[test_id(tdr0003)]
#[test]
fn a_first_post_with_an_empty_ask_exits_2_and_records_nothing() {
    let f = fx();
    let o = go(&f, &POST, "  \n");
    assert_eq!(o.code, 2);
    assert!(load(&f.dir.path().join("run"), PAGE).unwrap().is_none());
}

#[test_id(tdr0004)]
#[test]
fn a_page_outside_the_wiki_or_missing_exits_2_naming_the_path() {
    let f = fx();
    for page in ["../x.md", "wiki/projects/p/designs/none.md"] {
        let o = go(&f, &["post", "--page", page, "--doc", LINK], "ask");
        assert_eq!(o.code, 2);
        assert!(o.stderr.contains(page), "{}", o.stderr);
    }
    assert_eq!(go(&f, &["post", PAGE], "ask").code, 2);
    assert!(f.said.borrow().is_empty());
}

#[test_id(tdr0007)]
#[test]
fn a_verdict_without_the_read_of_the_comments_is_refused_and_help_lists_every_verb() {
    let f = fx();
    go(&f, &POST, ASK);
    let o = go(&f, &["verdict", "--page", PAGE, "--approved"], "");
    assert_eq!(o.code, 2);
    assert!(o.stderr.contains("--no-comments"), "{}", o.stderr);
    assert!(f.duties.made().is_empty());
    let help = go(&f, &["-h"], "").stdout;
    assert!(
        ["post", "comment", "seen", "verdict", "owe", "status"]
            .iter()
            .all(|v| help.contains(v)),
        "{help}"
    );
}

#[test_id(tqwcks6)]
#[test]
fn a_post_the_broker_does_not_take_keeps_the_record_and_says_to_post_again() {
    let f = fx();
    let ports = Ports {
        run_dir: f.dir.path().join("run"),
        wiki: f.dir.path().join("w"),
        clock: Box::new(VirtualClock::new(7_000)),
        stdin: ASK.into(),
        say: Box::new(|_, _| Err("broker down".into())),
        store: Ok(LcClient::over(f.duties.clone(), false)),
        windows: Err("no windows".into()),
        mail: Ok(mailer(&f)),
    };
    let o = run(&POST.map(String::from), &ports);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("post again"), "{}", o.stderr);
    assert!(!o.stdout.is_empty(), "the link is still printed");
    assert_eq!(go(&f, &POST, "").code, 0);
    assert_eq!(f.said.borrow()[0].1["ask"], ASK.trim());
    assert_eq!(f.duties.asks().len(), 1);
}

#[test_id(tennj26)]
#[test]
fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
    let f = fx();
    let accepts = |verb: &str| !go(&f, &[verb], "").stderr.contains("unknown command");
    for v in crate::verbs() {
        assert!(accepts(v), "{v}");
    }
    assert!(!accepts("no-such-verb"));
}

const BUILD_PAGE: &str =
    "# The Design\n\n## Build\n\n| Stage | Item |\n|---|---|\n| 0 | a |\n| 1 | b |\n| 2 | c |\n";

fn approved(f: &Fx) -> Outcome {
    std::fs::write(f.dir.path().join("w").join(PAGE), BUILD_PAGE).unwrap();
    go(f, &POST, ASK);
    verdict(f, "--approved")
}

fn verdict(f: &Fx, kind: &str) -> Outcome {
    go(f, &["verdict", "--page", PAGE, kind, "--no-comments"], "")
}

fn texts(f: &Fx) -> Vec<String> {
    f.duties.made().iter().map(|a| flag(a, "--text")).collect()
}

#[test_id(tdr0008)]
#[test]
fn approving_a_design_opens_one_file_duty_and_one_land_duty_owed_to_the_operator() {
    let f = fx();
    let o = approved(&f);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let made = f.duties.made();
    assert_eq!(made.len(), 2, "{made:?}");
    assert_eq!(
        texts(&f),
        [
            format!("File every item of {PAGE} (approved 1970-01-01)"),
            format!("Land every item of {PAGE} (approved 1970-01-01)"),
        ]
    );
    for (argv, within) in made.iter().zip([FILE_WITHIN, LAND_WITHIN]) {
        assert_eq!(flag(argv, "--owner"), "concierge");
        assert_eq!(flag(argv, "--owed-to"), "operator");
        assert_eq!(flag(argv, "--deadline"), (NOW_S + within).to_string());
    }
}

#[test_id(tdr0009)]
#[test]
fn a_refused_duty_fails_the_verdict_with_the_stores_words_and_the_rerun_opens_one_pair() {
    let f = fx();
    f.duties.refusing(Some("Land"));
    let o = approved(&f);
    assert_eq!(o.code, 1);
    assert!(
        o.stderr.contains("the store is not taking duties"),
        "{}",
        o.stderr
    );
    assert_eq!(f.duties.made().len(), 1, "the file duty was opened");
    assert!(f.said.borrow().iter().all(|(_, v)| v["kind"] != "approved"));
    f.duties.refusing(None);
    let again = verdict(&f, "--approved");
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert_eq!(f.duties.made().len(), 2, "{:?}", texts(&f));
    let rerun = go(&f, &["owe", "--page", PAGE], "");
    assert_eq!(rerun.code, 0);
    assert_eq!(f.duties.made().len(), 2);
}

#[test_id(tdr0010)]
#[test]
fn a_store_that_cannot_be_reached_fails_the_approval_and_leaves_the_review_open() {
    let f = fx();
    std::fs::write(f.dir.path().join("w").join(PAGE), BUILD_PAGE).unwrap();
    go(&f, &POST, ASK);
    let ports = Ports {
        run_dir: f.dir.path().join("run"),
        wiki: f.dir.path().join("w"),
        clock: Box::new(VirtualClock::new(7_000)),
        stdin: String::new(),
        say: Box::new(|_, _| Ok(())),
        store: Err("the store socket is absent".into()),
        windows: Ok(Windows {
            file_secs: 1,
            land_secs: 2,
        }),
        mail: Ok(mailer(&f)),
    };
    let argv = ["verdict", "--page", PAGE, "--approved", "--no-comments"].map(String::from);
    let o = run(&argv, &ports);
    assert_eq!(o.code, 1);
    assert!(
        o.stderr.contains("the store socket is absent"),
        "{}",
        o.stderr
    );
    assert_eq!(
        load(&f.dir.path().join("run"), PAGE)
            .unwrap()
            .unwrap()
            .state,
        "open"
    );
}

#[test_id(tdr0011)]
#[test]
fn owe_opens_the_pair_for_an_approved_page_refuses_a_closed_one_and_opens_nothing_twice() {
    let f = fx();
    go(&f, &POST, ASK);
    verdict(&f, "--closed");
    let refused = go(&f, &["owe", "--page", PAGE], "");
    assert_eq!(refused.code, 2, "{}", refused.stderr);
    assert!(f.duties.made().is_empty());

    let mut r = load(&f.dir.path().join("run"), PAGE).unwrap().unwrap();
    r.state = "approved".into();
    save(&f.dir.path().join("run"), &r).unwrap();
    let o = go(&f, &["owe", "--page", PAGE], "");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(o.stdout, "du-00000001\ndu-00000002\n");
    assert_eq!(f.duties.made().len(), 2);
    let second = go(&f, &["owe", "--page", PAGE], "");
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert_eq!(f.duties.made().len(), 2);
}

#[test_id(tdr0012)]
#[test]
fn a_closed_verdict_opens_no_duty() {
    let f = fx();
    go(&f, &POST, ASK);
    let o = verdict(&f, "--closed");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert!(f.duties.made().is_empty());
}

#[test_id(tdr0013)]
#[test]
fn the_civil_date_of_an_approval_is_its_utc_calendar_day() {
    assert_eq!(civil_date(0), "1970-01-01");
    assert_eq!(civil_date(1_797_206_400), "2026-12-14");
    assert_eq!(civil_date(1_709_164_800), "2024-02-29");
}

#[test_id(tdr0014)]
#[test]
fn a_pair_of_an_earlier_review_does_not_stand_for_this_approval_but_one_since_closed_does() {
    let f = fx();
    let held = |state: &str, at: u64| {
        ["File", "Land"].map(|v| {
            (
                state.to_string(),
                format!("{v} every item of {PAGE} (approved 1969-12-31)"),
                at,
            )
        })
    };
    f.duties.held.lock().unwrap().extend(held("DONE", 0));
    assert_eq!(approved(&f).code, 0);
    assert_eq!(f.duties.made().len(), 2, "the old pair was a review ago");

    let g = fx();
    g.duties.held.lock().unwrap().extend(held("DONE", NOW_S));
    assert_eq!(approved(&g).code, 0);
    assert!(
        g.duties.made().is_empty(),
        "a pair closed on his grant is still this approval's"
    );
}

#[test_id(tdr0015)]
#[test]
fn a_post_files_one_design_ask_the_watcher_takes_as_naming_the_page_and_a_repost_none() {
    let f = fx();
    assert_eq!(go(&f, &POST, ASK).code, 0);
    assert_eq!(go(&f, &POST, "").code, 0);
    let asks = f.duties.asks();
    assert_eq!(asks.len(), 1);
    let body = &asks[0].body;
    assert!(body.contains("\nDefault: Leave it in review."), "{body}");
    assert!(body.contains("\nClass: design"), "{body}");
    assert!(body.contains(ASK.trim()), "{body}");
    let watched = deciders::design_asks::Page {
        rel: PAGE.into(),
        ..Default::default()
    };
    assert!(watched.named_in(body));
}

#[test_id(tdr0016)]
#[test]
fn a_post_whose_ask_the_door_refuses_says_what_is_missing_and_opens_nothing() {
    let f = fx();
    let o = go(&f, &POST, "please look");
    assert_eq!(o.code, 1);
    for missing in ["--default", "## Class basis", "## What was read"] {
        assert!(o.stderr.contains(missing), "{missing}: {}", o.stderr);
    }
    assert!(load(&f.dir.path().join("run"), PAGE).unwrap().is_none());
    assert!(f.said.borrow().is_empty());
    assert!(f.duties.asks().is_empty());
}

#[test_id(tdr0017)]
#[test]
fn only_an_open_design_ask_about_the_page_stands_for_it() {
    let hand = format!("## Question\nApprove {PAGE}?\n\nClass: design");
    for (body, filed) in [
        (hand.as_str(), 0),
        ("Is d ready?\nClass: design", 0),
        (&format!("Which colour for {PAGE}?\nClass: policy"), 1),
        ("Is d-v2 ready?\nClass: design", 1),
        (
            &format!("Design page: wiki/projects/p/designs/e.md\nsee {PAGE}\nClass: design"),
            1,
        ),
        (
            &format!("## What was read\n{PAGE}\n## Default\nwait\nClass: design"),
            1,
        ),
    ] {
        let f = fx();
        f.duties.hold_ask("Approve?", body);
        assert_eq!(go(&f, &POST, ASK).code, 0, "{body}");
        assert_eq!(f.duties.asks().len(), 1 + filed, "{body}");
    }
}

#[test_id(tdr0018)]
#[test]
fn a_verdict_answers_the_pages_open_ask_and_leaves_an_answered_one_as_it_was() {
    for (kind, said) in [("--approved", "approved"), ("--closed", "closed")] {
        let f = fx();
        go(&f, &POST, ASK);
        f.duties.hold_ask("Other", "Is e ready?\nClass: design");
        assert_eq!(verdict(&f, kind).code, 0);
        let asks = f.duties.asks();
        assert_eq!(asks[0].answered.as_deref(), Some(said));
        assert_eq!(asks[1].answered, None);
    }
    let f = fx();
    go(&f, &POST, ASK);
    f.duties.asks.lock().unwrap()[0].answered = Some("by mail".into());
    let o = verdict(&f, "--approved");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(f.duties.asks()[0].answered.as_deref(), Some("by mail"));
}
