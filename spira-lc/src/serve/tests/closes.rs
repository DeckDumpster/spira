use super::*;

#[test_id(tfwk0i3)]
#[test]
fn the_reply_is_on_the_stream_before_an_owed_store_close_finishes() {
    use std::io::Read;
    let (server, mut client) = std::os::unix::net::UnixStream::pair().unwrap();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let (started, started_rx) = std::sync::mpsc::channel::<()>();
    let settler = std::thread::spawn(move || {
        let ans = super::Answer {
            owed: vec![("sp-d".into(), "why".into())].into(),
            ..Default::default()
        };
        super::reply_then_settle(&server, &ans, false, || {}, &mut |id, reason| {
            assert_eq!((id, reason), ("sp-d", "why"));
            let _ = started.send(());
            let _ = release_rx.recv();
            Ok(())
        });
    });
    started_rx.recv().unwrap();
    let mut head = [0u8; 1];
    client.read_exact(&mut head).unwrap();
    assert_eq!(
        head[0], b'{',
        "the reply was written while the settle still blocks"
    );
    drop(release);
    settler.join().unwrap();
}

#[test_id(tdaevhv)]
#[test]
fn close_reads_its_reason_from_the_request_body_and_writes_bd_on_the_server() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-a");
    let (code, _, err) = over(
        &w,
        &c,
        &[
            "close",
            "sp-a",
            "--reason-file",
            "-",
            "--dropped",
            "--actor",
            "queue",
        ],
        None,
    );
    assert_eq!(code, 2, "no body sent: {err}");
    assert!(
        err.contains("--reason-file: stdin: nothing was sent"),
        "{err}"
    );
    assert!(w.writes.borrow().is_empty());
    let (code, _, err) = over(
        &w,
        &c,
        &[
            "close",
            "sp-a",
            "--reason-file",
            "-",
            "--dropped",
            "--actor",
            "queue",
        ],
        Some("not needed after all\n"),
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(*w.writes.borrow(), ["close sp-a"], "the server wrote bd");
    assert!(w.lc(&["show", "sp-a"]).1.contains("DROPPED"));
}

#[test_id(ticx58l)]
#[test]
fn a_cleared_close_reads_back_as_the_typed_cause_cleared_in_show() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-a");
    let (code, _, err) = over(
        &w,
        &c,
        &[
            "close",
            "sp-a",
            "--reason-file",
            "-",
            "--cleared",
            "--actor",
            "watch.throughput",
        ],
        Some("the stall ended\n"),
    );
    assert_eq!(code, 0, "{err}");
    let shown: serde_json::Value = serde_json::from_str(&w.lc(&["show", "sp-a"]).1).unwrap();
    assert_eq!(
        (
            shown["bead"]["state"].as_str(),
            shown["bead"]["reason"].as_str()
        ),
        (Some("DROPPED"), Some("cleared")),
        "{shown}"
    );
}

#[test_id(t6327cx)]
#[test]
fn close_ask_closes_the_ask_and_settles_its_decision_bead() {
    let (w, c) = (World::new(), Content::default());
    w.file("sp-k", "task", None, &[]);
    w.ok(&["create-ask", "sp-k"]);
    let (code, out, err) = over(
        &w,
        &c,
        &[
            "close-ask",
            "sp-k",
            "--exit",
            "answered",
            "--quote",
            "yes",
            "--actor",
            "operator",
            "--channel",
            "mail",
        ],
        None,
    );
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        *w.writes.borrow(),
        ["close sp-k"],
        "the decision bead closed with it"
    );
}

#[test_id(tb67w52)]
#[test]
fn a_close_ask_with_an_account_says_it_on_the_decision_beads_close_and_not_on_the_record() {
    let (w, c) = (World::new(), Content::default());
    w.file("sp-k", "task", None, &[]);
    w.ok(&["create-ask", "sp-k"]);
    let argv = [
        "close-ask",
        "sp-k",
        "--exit",
        "answered",
        "--channel",
        "chat",
        "--quote",
        "yes",
        "--actor",
        "claude",
        "--account",
        "landed the brief",
    ];
    let (code, out, err) = over(&w, &c, &argv, None);
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        *w.close_reasons.borrow(),
        ["ask answered: yes\nlanded the brief"]
    );
    let shown: serde_json::Value = serde_json::from_str(&w.lc(&["show-ask", "sp-k"]).1).unwrap();
    assert_eq!(
        (
            shown["quote"].as_str(),
            shown["channel"].as_str(),
            shown["closed_by"].as_str()
        ),
        (Some("yes"), Some("chat"), Some("claude")),
        "{shown}"
    );
}

#[test_id(t6setjq)]
#[test]
fn closing_the_bead_of_an_answered_ask_keeps_the_closers_account() {
    let (w, c) = (World::new(), Content::default());
    w.file("sp-k", "task", None, &[]);
    w.ok(&["create-ask", "sp-k"]);
    // The record alone: the state a `close-ask` whose bead write failed leaves.
    w.ok(&[
        "close-ask",
        "sp-k",
        "--exit",
        "answered",
        "--channel",
        "chat",
        "--quote",
        "yes",
        "--actor",
        "claude",
    ]);
    let (code, out, err) = over(
        &w,
        &c,
        &[
            "close",
            "sp-k",
            "--reason",
            "landed the brief",
            "--actor",
            "claude",
        ],
        None,
    );
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(
        *w.close_reasons.borrow(),
        ["ask answered: yes\nlanded the brief"]
    );
}

fn settle_pass(settler: &crate::settle::Settler, w: &World) {
    settler.pass(&mut &*w, &mut &*w, &mut |_| Ok(1));
}

#[test_id(th3m6x7)]
#[test]
fn a_delivered_close_is_owed_to_the_settler_and_not_forked_in_the_request() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-d");
    let settler = crate::settle::install_for_test();
    let (code, _, err) = over(
        &w,
        &c,
        &[
            "close",
            "sp-d",
            "--reason",
            "shipped",
            "--delivered",
            "--actor",
            "concierge",
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        w.writes.borrow().is_empty(),
        "bd was not written on the request's thread"
    );
    settle_pass(&settler, &w);
    assert_eq!(*w.writes.borrow(), ["close sp-d"]);
}

#[test_id(th4f4dd)]
#[test]
fn a_reopen_that_races_an_owed_close_wins() {
    let w = World::new();
    filed(&w, "sp-d");
    let settler = crate::settle::install_for_test();
    assert!(crate::settle::owe_closes(&[(
        "sp-d".to_string(),
        "shipped".to_string()
    )]));
    assert!(settler.owes());
    settle_pass(&settler, &w);
    assert!(
        !w.writes.borrow().iter().any(|x| x.starts_with("close")),
        "{:?}",
        w.writes.borrow()
    );
    assert!(!settler.owes());
}

#[test_id(tsyqpi0)]
#[test]
fn an_owed_close_of_a_bead_nothing_records_is_dropped() {
    let w = World::new();
    let settler = crate::settle::install_for_test();
    assert!(crate::settle::owe_closes(&[(
        "sp-none".to_string(),
        "r".to_string()
    )]));
    settle_pass(&settler, &w);
    assert!(w.writes.borrow().is_empty());
    assert!(!settler.owes());
}

#[test_id(tqxskjx)]
#[test]
fn an_ask_close_owes_its_decision_beads_close_to_the_settler() {
    let (w, c) = (World::new(), Content::default());
    w.file("sp-q", "task", None, &[]);
    w.ok(&["create-ask", "sp-q"]);
    let settler = crate::settle::install_for_test();
    let (code, out, err) = over(&w, &c, &["close", "sp-q", "--reason", "decided"], None);
    assert_eq!(code, 0, "{out}{err}");
    assert!(w.writes.borrow().is_empty(), "{:?}", w.writes.borrow());
    settle_pass(&settler, &w);
    assert_eq!(*w.writes.borrow(), ["close sp-q"]);
}

#[test_id(tkpt2yo)]
#[test]
fn a_failing_store_close_is_retried_three_passes_then_given_up() {
    struct Fails<'w>(&'w World, std::cell::Cell<u32>);
    impl crate::callers::Bd for Fails<'_> {
        fn issue_type(&mut self, id: &str) -> Result<String, String> {
            let mut w = self.0;
            w.issue_type(id)
        }
        fn close(&mut self, _: &str, _: &str) -> Result<(), String> {
            self.1.set(self.1.get() + 1);
            Err("bd is down".into())
        }
        fn closed(&mut self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
            let mut w = self.0;
            w.closed(ids)
        }
        fn known(&mut self, ids: &[String]) -> Result<Vec<String>, String> {
            let mut w = self.0;
            w.known(ids)
        }
        fn open_among(&mut self, ids: &[String]) -> Result<Vec<String>, String> {
            let mut w = self.0;
            w.open_among(ids)
        }
        fn reopen(&mut self, id: &str) -> Result<(), String> {
            let mut w = self.0;
            w.reopen(id)
        }
        fn work_beads(&mut self, id: &str) -> Result<Vec<String>, String> {
            let mut w = self.0;
            w.work_beads(id)
        }
        fn external(&mut self, id: &str) -> Result<bool, String> {
            let mut w = self.0;
            w.external(id)
        }
        fn blocking_dependents(&mut self, id: &str) -> Result<Vec<String>, String> {
            let mut w = self.0;
            w.blocking_dependents(id)
        }
        fn planning_watermark(&mut self) -> Result<Option<u64>, String> {
            let mut w = self.0;
            w.planning_watermark()
        }
    }
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-d");
    let settler = crate::settle::install_for_test();
    assert_eq!(
        over(
            &w,
            &c,
            &["close", "sp-d", "--reason", "shipped", "--delivered"],
            None
        )
        .0,
        0
    );
    let mut bd = Fails(&w, Default::default());
    for pass in 1..=3 {
        assert!(settler.owes(), "still owed before pass {pass}");
        settler.pass(&mut &w, &mut bd, &mut |_| Ok(1));
    }
    assert_eq!(bd.1.get(), 3);
    assert!(!settler.owes(), "given up to reconcile-content");
}

#[test_id(tr1tyci)]
#[test]
fn closes_that_owe_nothing_stay_in_the_request() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-m");
    w.ok(&[
        "event",
        "bead",
        "sp-m",
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#,
    ]);
    let settler = crate::settle::install_for_test();
    let (code, _, _) = over(
        &w,
        &c,
        &["close", "sp-m", "--reason", "r", "--actor", "mail"],
        None,
    );
    assert_eq!(code, 3);
    assert!(!settler.owes());
    w.file("sp-alert", "task", None, &[]);
    assert_eq!(
        over(&w, &c, &["close", "sp-alert", "--reason", "r"], None).0,
        0
    );
    assert_eq!(
        *w.writes.borrow(),
        ["close sp-alert"],
        "an unowned bead closes in the request"
    );
    assert!(!settler.owes());
}
