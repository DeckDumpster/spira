//! A comment in the reader's change feed, taken by the `margin-comments` row and run by the real
//! effect against an HTTP reader and a real broker: it is published on the review, not mailed.

#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;

use runtime::event::*;
use runtime::host::EffectRunner;
use runtime::taskrig::TaskRig;
use spira_pub::report::Bus;
use spira_runtime::compose::Dial;
use spira_runtime::watchers::margin_comments::{MarginComments, DELIVER};
use spira_runtime::watchers::WATCH_PUBLISH;
use spira_runtime::Effects;
use testkit::broker::Broker;

/// Answers the three reads one comment costs, for collection `c1`.
fn reader() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let request = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| !l.unwrap().is_empty()) {}
            let route = request
                .split_whitespace()
                .nth(1)
                .unwrap()
                .trim_start_matches('/');
            let body = match route {
                "api/collections/c1" => {
                    r#"{"title":"t","state":"open","updated_at":1,"documents":[{"id":"d1","version_id":5,"path":"src/a.rs","version":1}]}"#
                }
                "api/threads/t1" => {
                    r#"{"id":"t1","version_id":5,"first_line":2,"last_line":2,"comments":[{"id":"m1","author":"reader","body":"why two?","created_at":1}]}"#
                }
                "api/documents/d1/versions/1" => r#"{"text":"one\ntwo\nthree\n"}"#,
                other => panic!("unexpected read {other}"),
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    base
}

fn mail_env(dir: &Path) -> mail::env::Env {
    mail::env::Env {
        mail_root: dir.join("mail"),
        kinds_dir: testkit::manifest_dir().join("../spira/mail/kinds"),
        index_file: dir.join("index"),
        mute: false,
        loom_budget_ms: 1000,
        repeat_window_s: 0,
        tidy_fresh_s: 0,
        id_prefix: "sp".into(),
        ask_label: String::new(),
        db: String::new(),
        bd_conn_retries: 1,
        operator_actor: "operator".into(),
        run_dir: dir.to_path_buf(),
        home: dir.to_path_buf(),
        mail_from: None,
        lint_considered: None,
        repeat_considered: None,
        operator_considered: None,
        statute_guards: String::new(),
        statute_considered: None,
        allow_blocking: false,
        bead_id: None,
        lock_timeout_ms: 1000,
        condition: None,
    }
}

#[test_id(t2zjh6i)]
#[test]
fn a_comment_in_the_change_feed_is_published_on_its_review_and_sends_no_mail() {
    let dir = testkit::TempDir::new("margin-review-topic");
    let token = dir.path().join("token");
    std::fs::write(&token, "t").unwrap();
    let base = reader();
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_MARGIN_URL", &base),
            ("SPIRA_MARGIN_TOKEN_FILE", token.to_str().unwrap()),
        ],
    );
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);

    let mut row = TaskRig::new(
        1,
        MarginComments {
            sweep_ms: 3_600_000,
        }
        .registration(),
    )
    .unwrap()
    .double(WATCH_PUBLISH, |l| Ok(l.into()))
    .double(DELIVER, |_| Ok("{}".into()));
    let change = r#"{"through":3,"changes":[{"seq":3,"kind":"comment_created","collection_id":"c1","thread_id":"t1","comment_id":"m1","author":"reader"}]}"#;
    row.deliver(MARGIN_STREAM, EventKind::new(MARGIN_CHANGED, change))
        .unwrap();
    let asked: Vec<String> = row
        .requested()
        .iter()
        .filter(|q| q.name == DELIVER)
        .map(|q| q.input.clone())
        .collect();
    assert_eq!(asked.len(), 1, "{asked:?}");

    let broker = Broker::up();
    let socket = broker.socket().to_path_buf();
    let mut effects = Effects {
        dial: Dial::new(move |name| Bus::At(socket.clone()).publisher(name)),
        base_mail: Some(std::sync::Arc::new(mail_env(dir.path()))),
        ..Effects::default()
    };
    effects.world.run_dir = dir.path().to_path_buf();
    effects
        .run(DELIVER, &EffectSpec::keyed(DELIVER, "k", &asked[0], 60_000))
        .unwrap();

    assert!(!dir.path().join("mail").exists(), "the comment was mailed");
    let held = broker.retained("review/margin-c1");
    assert_eq!(held.len(), 1, "nothing published: {held:?}");
    let v: serde_json::Value = serde_json::from_str(&held[0].1).unwrap();
    assert_eq!(
        (&v["kind"], &v["author"], &v["anchor"], &v["comment"]),
        (
            &"comment".into(),
            &"reader".into(),
            &"two".into(),
            &"why two?".into()
        )
    );
}
