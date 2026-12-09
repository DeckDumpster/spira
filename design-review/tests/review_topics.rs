//! `design-review`'s verbs against a real broker and a real control store: what each publishes on
//! `review/<key>`, and that a doc review's verdict waits for the read of its comments.

#[macro_use]
extern crate spira_test_id;

use design_review::{run, Outcome, Ports};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use margin_client::FakeMargin;
use runtime::ports::{SeededRng, VirtualClock, WallClock};
use serde_json::Value;
use spira_lc::door::MemoryDoor;
use spira_pub::review::Say;
use spira_pub::{Class, Options, Publisher};
use spira_store::lc_call::LcClient;
use state_store_sqlite::{Options as StoreOptions, SqliteBackend};
use testkit::broker::Broker;

const PAGE: &str = "wiki/projects/p/designs/d.md";
const TOPIC: &str = "review/wiki__projects__p__designs__d.md";
const DOC: &str = "https://claude.ai/artifact/abc";
/// A loaded host can starve one connect or flush past the shipped deadlines, which these
/// verbs' outcomes do not depend on.
const FAILSAFE: Duration = Duration::from_secs(30);

fn say_on(socket: PathBuf) -> Say {
    Box::new(move |topic, value| {
        let seed = runtime::ports::os_seed()?;
        let mut options =
            Options::new(&socket, Arc::new(WallClock), Box::new(SeededRng::new(seed)));
        options.connect_deadline = FAILSAFE;
        let publisher = Publisher::with("design-review", options).map_err(|e| e.to_string())?;
        publisher
            .publish(Class::State, topic, value)
            .and_then(|()| publisher.flush(FAILSAFE))
            .map_err(|e| e.to_string())
    })
}

struct Fx {
    dir: testkit::TempDir,
    broker: Broker,
    store: LcClient,
    _door: MemoryDoor<SqliteBackend>,
}

fn fx() -> Fx {
    fx_reading(StoreOptions::default())
}

fn fx_reading(options: StoreOptions) -> Fx {
    let dir = testkit::TempDir::new("review-topics");
    std::fs::create_dir_all(dir.path().join("w/wiki/projects/p/designs")).unwrap();
    std::fs::write(dir.path().join("w").join(PAGE), "# The Design\n\nbody\n").unwrap();
    let socket = dir.path().join("lc.sock");
    let door = MemoryDoor::serve_file_with(&socket, &dir.path().join("control.db"), options)
        .expect("the control store opens");
    Fx {
        dir,
        store: LcClient::socket(socket),
        broker: Broker::up(),
        _door: door,
    }
}

impl Fx {
    fn go(&self, argv: &[&str], stdin: &str) -> Outcome {
        let ports = Ports {
            run_dir: self.dir.path().join("run"),
            wiki: self.dir.path().join("w"),
            margin: Box::new(FakeMargin::default()),
            clock: Box::new(VirtualClock::new(7_000)),
            stdin: stdin.into(),
            say: say_on(self.broker.socket().into()),
            store: Ok(self.store.clone()),
        };
        run(
            &argv.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            &ports,
        )
    }

    fn retained(&self) -> Value {
        let held = self.broker.retained(TOPIC);
        assert_eq!(held.len(), 1, "{TOPIC} holds {held:?}");
        serde_json::from_str(&held[0].1).unwrap()
    }

    fn open_doc(&self) {
        let o = self.go(
            &["post", "--page", PAGE, "--doc", DOC],
            "Approve the design?",
        );
        assert_eq!(o.code, 0, "{}", o.stderr);
    }

    fn verdict(&self, read: &[&str]) -> Outcome {
        let mut argv = vec!["verdict", "--page", PAGE, "--approved"];
        argv.extend(read);
        self.go(&argv, "")
    }

    fn comment(&self, id: &str) {
        let o = self.go(
            &[
                "comment", "--page", PAGE, "--id", id, "--author", "operator", "--anchor", "body",
            ],
            "make it shorter",
        );
        assert_eq!(o.code, 0, "{}", o.stderr);
    }
}

#[test_id(te2ymt4)]
#[test]
fn a_post_publishes_the_review_opened_with_its_surface_link_and_ask() {
    let f = fx();
    let o = f.go(&["post", "--page", PAGE], "Approve the design?");
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v = f.retained();
    assert_eq!(
        (&v["kind"], &v["surface"], &v["ask"]),
        (
            &"opened".into(),
            &"margin".into(),
            &"Approve the design?".into()
        )
    );
    assert_eq!(v["link"].as_str(), Some(o.stdout.trim()), "{}", o.stderr);
}

#[test_id(taie151)]
#[test]
fn a_doc_review_is_opened_with_the_docs_link() {
    let f = fx();
    f.open_doc();
    let v = f.retained();
    assert_eq!(
        (&v["kind"], &v["surface"], &v["link"]),
        (&"opened".into(), &"doc".into(), &DOC.into())
    );
}

#[test_id(t193j48)]
#[test]
fn a_comment_read_off_a_doc_is_published_with_its_author_anchor_and_text() {
    let f = fx();
    f.open_doc();
    f.comment("c-1");
    let v = f.retained();
    assert_eq!(
        (&v["kind"], &v["author"], &v["anchor"], &v["comment"]),
        (
            &"comment".into(),
            &"operator".into(),
            &"body".into(),
            &"make it shorter".into()
        )
    );
    let o = f.go(&["seen", "--page", PAGE], "");
    assert_eq!(o.stdout, "c-1\n", "{}", o.stderr);
}

#[test_id(twgoe64)]
#[test]
fn a_verdict_on_a_doc_review_is_refused_until_the_comment_read_is_recorded() {
    let f = fx();
    f.open_doc();
    let unread = f.verdict(&[]);
    assert_eq!(unread.code, 2, "{}", unread.stderr);
    assert!(
        unread.stderr.contains("read of its comments"),
        "{}",
        unread.stderr
    );
    let unpublished = f.verdict(&["--last-comment", "c-1"]);
    assert_eq!(unpublished.code, 2, "{}", unpublished.stderr);
    assert!(
        unpublished.stderr.contains("records no comment"),
        "{}",
        unpublished.stderr
    );
    assert_eq!(
        f.retained()["kind"],
        "opened",
        "nothing was said: {}",
        unpublished.stderr
    );

    f.comment("c-1");
    f.comment("c-2");
    for stale in [&["--last-comment", "c-1"][..], &["--no-comments"]] {
        let o = f.verdict(stale);
        assert_eq!(o.code, 2, "{stale:?}: {}", o.stderr);
        assert!(o.stderr.contains("comment c-2"), "{}", o.stderr);
    }
    let o = f.verdict(&["--last-comment", "c-2"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    let v = f.retained();
    assert_eq!(
        (&v["kind"], &v["surface"], &v["read_through"]),
        (&"approved".into(), &"doc".into(), &"c-2".into()),
        "{}",
        o.stderr
    );
}

#[test_id(t5tkbbt)]
#[test]
fn a_doc_with_no_comments_is_approved_on_saying_so_and_close_does_not_skip_the_read() {
    let f = fx();
    f.open_doc();
    let o = f.go(&["close", "--page", PAGE], "");
    assert_eq!(o.code, 2, "{}", o.stderr);
    assert!(o.stderr.contains("verdict --closed"), "{}", o.stderr);
    let o = f.verdict(&["--no-comments"]);
    assert_eq!(o.code, 0, "{}", o.stderr);
    assert_eq!(f.retained()["kind"], "approved");
}

/// A loaded host, played by the store's read clock passing the shipped limit inside each read.
#[test_id(thahnhm)]
#[test]
fn a_host_too_slow_for_the_shipped_read_limit_still_refuses_the_unread_verdict_by_its_comment() {
    let clock = VirtualClock::new(0);
    let slow = Arc::new(AtomicBool::new(false));
    let held = Arc::new(AtomicUsize::new(0));
    let (host, on, count) = (clock.clone(), slow.clone(), held.clone());
    let past_limit = StoreOptions::default().max_read_ms * 2;
    let f = fx_reading(StoreOptions {
        clock: Arc::new(clock),
        read_probe: Some(Arc::new(move || {
            if on.load(Ordering::SeqCst) {
                count.fetch_add(1, Ordering::SeqCst);
                host.advance(past_limit);
            }
        })),
        ..StoreOptions::default()
    });
    f.open_doc();
    f.comment("c-1");
    f.comment("c-2");
    slow.store(true, Ordering::SeqCst);
    let o = f.verdict(&["--no-comments"]);
    assert!(held.load(Ordering::SeqCst) > 0, "no read was held");
    assert_eq!(o.code, 2, "{}", o.stderr);
    assert!(o.stderr.contains("comment c-2"), "{}", o.stderr);
}

#[test_id(twgfyov)]
#[test]
fn a_verdict_whose_store_is_unreachable_exits_1_naming_the_store_and_says_nothing() {
    let mut f = fx();
    f.open_doc();
    let gone = f.dir.path().join("gone.sock");
    f.store = LcClient::socket(&gone).not_running_wait(Duration::ZERO);
    let o = f.verdict(&["--no-comments"]);
    assert_eq!(o.code, 1, "{}", o.stderr);
    assert!(
        o.stderr.contains("store not running") && o.stderr.contains(&*gone.to_string_lossy()),
        "{}",
        o.stderr
    );
    assert_eq!(f.retained()["kind"], "opened", "nothing was said");
}
