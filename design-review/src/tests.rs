use super::*;
use margin_client::FakeMargin;
use runtime::ports::VirtualClock;
use spira_store::lc_call::{Reply, Transport};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PAGE: &str = "wiki/projects/p/designs/d.md";

type Said = std::rc::Rc<std::cell::RefCell<Vec<(String, serde_json::Value)>>>;

const FILE_WITHIN: u64 = 1_000;
const LAND_WITHIN: u64 = 5_000;
const NOW_S: u64 = 7;

/// A duty store that keeps what `create-duty` is given and answers `list-duties` from it.
#[derive(Default)]
struct Duties {
    made: Mutex<Vec<Vec<String>>>,
    refuse_text_containing: Mutex<Option<String>>,
    /// Duties already held: state, text, opened_at.
    held: Mutex<Vec<(String, String, u64)>>,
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
            other => Err(format!("unscripted {other}")),
        }
    }
}

struct Fx {
    dir: testkit::TempDir,
    fake: FakeMargin,
    said: Said,
    duties: Arc<Duties>,
}

fn fx() -> Fx {
    let dir = testkit::TempDir::new("design-review");
    std::fs::create_dir_all(dir.path().join("w/wiki/projects/p/designs")).unwrap();
    std::fs::write(dir.path().join("w").join(PAGE), "# The Design\n\nbody\n").unwrap();
    Fx {
        dir,
        fake: FakeMargin::default(),
        said: Said::default(),
        duties: Arc::default(),
    }
}

fn go(f: &Fx, argv: &[&str], stdin: &str) -> Outcome {
    let ports = Ports {
        run_dir: f.dir.path().join("run"),
        wiki: f.dir.path().join("w"),
        margin: Box::new(f.fake.clone()),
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
    };
    run(
        &argv.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        &ports,
    )
}

#[test_id(tdr0001)]
#[test]
fn the_first_post_makes_one_collection_of_one_prose_document_holding_the_file_and_writes_the_record(
) {
    let f = fx();
    let o = go(&f, &["post", "--page", PAGE], "cover");
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(f.fake.collections_posted(), 1);
    let (title, cover, docs) = f.fake.collection_posted(0);
    assert_eq!((title.as_str(), cover.as_str()), ("The Design", "cover"));
    assert_eq!(
        docs,
        vec![Doc {
            path: PAGE.into(),
            kind: "prose".into(),
            text: "# The Design\n\nbody\n".into()
        }]
    );
    let r = by_collection(&f.dir.path().join("run"), "col1").unwrap();
    assert_eq!(
        (r.page.as_str(), r.version, r.state.as_str(), r.posted_at_ms),
        (PAGE, 1, "open", 7_000)
    );
    assert_eq!(o.stdout, format!("{}\n", r.url));
}

#[test_id(tdr0002)]
#[test]
fn a_changed_page_posts_one_new_version_and_no_new_collection_and_an_unchanged_one_posts_nothing() {
    let f = fx();
    go(&f, &["post", "--page", PAGE], "cover");
    let same = go(&f, &["post", "--page", PAGE], "");
    assert_eq!(same.code, 0);
    std::fs::write(
        f.dir.path().join("w").join(PAGE),
        "# The Design\n\nnew body\n",
    )
    .unwrap();
    let o = go(&f, &["post", "--page", PAGE], "");
    assert!(o.stdout.trim_end().ends_with("version 2"), "{}", o.stdout);
    assert_eq!(f.fake.collections_posted(), 1);
    assert_eq!(
        f.fake.document_text("col1-d1", 2).unwrap(),
        "# The Design\n\nnew body\n"
    );
    let r = by_collection(&f.dir.path().join("run"), "col1").unwrap();
    assert_eq!(r.version, 2);
    let again = go(&f, &["post", "--page", PAGE], "");
    assert_eq!(by_collection(&f.dir.path().join("run"), "col1").unwrap(), r);
    assert!(!again.stdout.contains("version"));
    assert!(
        f.fake.document_text("col1-d1", 3).is_err(),
        "an unchanged page posts no version"
    );
}

#[test_id(tdr0003)]
#[test]
fn a_first_post_with_an_empty_cover_note_exits_2_and_posts_nothing() {
    let f = fx();
    let o = go(&f, &["post", "--page", PAGE], "  \n");
    assert_eq!(o.code, 2);
    assert_eq!(f.fake.collections_posted(), 0);
}

#[test_id(tdr0004)]
#[test]
fn a_page_outside_the_wiki_or_missing_exits_2_naming_the_path() {
    let f = fx();
    let o = go(&f, &["post", "--page", "../x.md"], "cover");
    assert_eq!(o.code, 2);
    assert!(o.stderr.contains("../x.md"), "{}", o.stderr);
    let o = go(
        &f,
        &["post", "--page", "wiki/projects/p/designs/none.md"],
        "cover",
    );
    assert_eq!(o.code, 2);
    assert!(o.stderr.contains("none.md"), "{}", o.stderr);
    assert_eq!(f.fake.collections_posted(), 0);
}

#[test_id(tdr0005)]
#[test]
fn an_empty_reply_exits_2_and_a_reply_is_posted_unheld_in_the_thread() {
    let f = fx();
    go(&f, &["post", "--page", PAGE], "cover");
    let a = margin_client::Anchor {
        path: PAGE.into(),
        first: 1,
        last: 1,
    };
    let t = f.fake.his_thread("col1", a, "q", 1);
    assert_eq!(
        go(&f, &["reply", "--page", PAGE, "--thread", &t], "").code,
        2
    );
    assert!(f.fake.comments_posted().is_empty());
    assert_eq!(
        go(&f, &["reply", "--page", PAGE, "--thread", &t], "answer").code,
        0
    );
    let c = f.fake.comments_posted();
    assert_eq!(
        (c.len(), c[0].held, c[0].in_reply_to.as_deref()),
        (1, false, Some(t.as_str()))
    );
}

#[test_id(tdr0006)]
#[test]
fn a_closed_page_posted_again_opens_a_new_collection_and_a_bare_positional_is_refused() {
    let f = fx();
    go(&f, &["post", "--page", PAGE], "cover");
    assert_eq!(go(&f, &["close", "--page", PAGE], "").code, 0);
    assert_eq!(f.fake.closed(), vec!["col1".to_string()]);
    assert!(go(&f, &["status"], "").stdout.contains("closed"));
    go(&f, &["post", "--page", PAGE], "again");
    assert_eq!(f.fake.collections_posted(), 2);
    assert_eq!(go(&f, &["post", PAGE], "cover").code, 2);
}

#[test_id(tdr0007)]
#[test]
fn a_reply_names_a_thread_of_this_page_and_a_posted_page_and_help_lists_every_verb() {
    let f = fx();
    assert_eq!(
        go(&f, &["reply", "--page", PAGE, "--thread", "t"], "a").code,
        2,
        "not posted yet"
    );
    go(&f, &["post", "--page", PAGE], "cover");
    assert_eq!(go(&f, &["reply", "--page", PAGE], "a").code, 2, "no thread");
    assert_eq!(go(&f, &["reply", PAGE], "a").code, 2);
    assert_eq!(go(&f, &["close", PAGE], "").code, 2);
    let docs = ["a", "b"].map(|n| Doc {
        path: format!("wiki/projects/p/designs/{n}.md"),
        kind: "prose".into(),
        text: n.into(),
    });
    f.fake.post_collection("two", "c", &docs, None).unwrap();
    let r = Record {
        page: PAGE.into(),
        surface: "margin".into(),
        ask: String::new(),
        collection: "col2".into(),
        document: "col2-d2".into(),
        version: 1,
        url: "u".into(),
        sha256: "s".into(),
        state: "open".into(),
        posted_at_ms: 1,
    };
    save(&f.dir.path().join("run"), &r).unwrap();
    let other = f.fake.his_thread(
        "col2",
        margin_client::Anchor {
            path: docs[0].path.clone(),
            first: 1,
            last: 1,
        },
        "q",
        1,
    );
    let o = go(&f, &["reply", "--page", PAGE, "--thread", &other], "a");
    assert_eq!(o.code, 2, "{}", o.stderr);
    assert!(f.fake.comments_posted().is_empty());
    let help = go(&f, &["-h"], "").stdout;
    assert!(
        ["post", "reply", "comment", "seen", "verdict", "owe", "close", "status"]
            .iter()
            .all(|v| help.contains(v)),
        "{help}"
    );
}

#[test_id(t9ejwe2)]
#[test]
fn closing_a_margin_review_says_closed_on_its_topic_once() {
    let f = fx();
    go(&f, &["post", "--page", PAGE], "cover");
    assert_eq!(go(&f, &["close", "--page", PAGE], "").code, 0);
    assert_eq!(go(&f, &["close", "--page", PAGE], "").code, 0);
    let said = f.said.borrow();
    let kinds: Vec<&str> = said
        .iter()
        .filter_map(|(_, v)| v["kind"].as_str())
        .collect();
    assert_eq!(kinds, ["opened", "closed"]);
    assert!(said
        .iter()
        .all(|(t, _)| t == "review/wiki__projects__p__designs__d.md"));
}

#[test_id(tqwcks6)]
#[test]
fn a_post_the_broker_does_not_take_keeps_the_collection_and_says_to_post_again() {
    let f = fx();
    let ports = Ports {
        run_dir: f.dir.path().join("run"),
        wiki: f.dir.path().join("w"),
        margin: Box::new(f.fake.clone()),
        clock: Box::new(VirtualClock::new(7_000)),
        stdin: "cover".into(),
        say: Box::new(|_, _| Err("broker down".into())),
        store: Err("no store".into()),
        windows: Err("no windows".into()),
    };
    let argv = ["post", "--page", PAGE].map(String::from);
    let o = run(&argv, &ports);
    assert_eq!(o.code, 1);
    assert!(o.stderr.contains("post again"), "{}", o.stderr);
    assert!(!o.stdout.is_empty(), "the link is still printed");
    assert_eq!(go(&f, &["post", "--page", PAGE], "").code, 0);
    assert_eq!(f.fake.collections_posted(), 1);
    assert_eq!(f.said.borrow()[0].1["ask"], "cover");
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
    go(f, &["post", "--page", PAGE], "cover");
    go(f, &["verdict", "--page", PAGE, "--approved"], "")
}

fn texts(f: &Fx) -> Vec<String> {
    f.duties.made().iter().map(|a| flag(a, "--text")).collect()
}

#[test_id(tdr0008)]
#[test]
fn approving_a_design_opens_one_file_duty_and_one_land_duty_owed_and_done_on_grant() {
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
        assert!(argv.contains(&"--done-on-grant".to_string()), "{argv:?}");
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
    let again = go(&f, &["verdict", "--page", PAGE, "--approved"], "");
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
    go(&f, &["post", "--page", PAGE], "cover");
    let ports = Ports {
        run_dir: f.dir.path().join("run"),
        wiki: f.dir.path().join("w"),
        margin: Box::new(f.fake.clone()),
        clock: Box::new(VirtualClock::new(7_000)),
        stdin: String::new(),
        say: Box::new(|_, _| Ok(())),
        store: Err("the store socket is absent".into()),
        windows: Ok(Windows {
            file_secs: 1,
            land_secs: 2,
        }),
    };
    let argv = ["verdict", "--page", PAGE, "--approved"].map(String::from);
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
    go(&f, &["post", "--page", PAGE], "cover");
    go(&f, &["verdict", "--page", PAGE, "--closed"], "");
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
    go(&f, &["post", "--page", PAGE], "cover");
    let o = go(&f, &["verdict", "--page", PAGE, "--closed"], "");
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
