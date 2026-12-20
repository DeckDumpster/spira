use super::*;

/// The store's socket is absent when the client calls, and comes up once the client has found it
/// absent: the write waits for it and is applied once.
#[test_id(tpiz6wy)]
#[test]
fn a_hold_issued_before_the_socket_exists_is_applied_once_when_it_is_bound() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-a");
    let dir = testkit::TempDir::new("lc-serve-late");
    let path = dir.join("sock");
    let at = path.to_str().unwrap().to_string();
    let (bound, bound_rx) = std::sync::mpsc::channel();
    let bind_at = path.clone();
    let asked = std::thread::spawn(move || {
        let mut sent = false;
        let argv = [
            "hold",
            "sp-a",
            "wait",
            "snooze-until:9999999999",
            "operator",
        ]
        .map(String::from);
        crate::client::configured(&[], || {
            crate::client::forward_observed(
                &at,
                &argv,
                None,
                std::time::Duration::from_secs(60),
                std::time::Duration::from_secs(60),
                |attempt| {
                    if !sent && matches!(attempt, Err(spira_store::lc_call::Fail::NotRunning(_))) {
                        sent = true;
                        bound
                            .send(std::os::unix::net::UnixListener::bind(&bind_at).unwrap())
                            .unwrap();
                    }
                },
            )
        })
    });
    let listener = bound_rx.recv().unwrap();
    let (server, _) = listener.accept().unwrap();
    let mut reader = std::io::BufReader::new(server.try_clone().unwrap());
    let (req, _) = super::read_request(&mut reader).unwrap().unwrap();
    let (mut m, mut b) = (&w, &w);
    let ans = super::answer(
        req,
        &mut m,
        &mut b,
        &c,
        &|| Err("no run dir here".to_string()),
        crate::control::served::process().now(),
    );
    super::reply_then_settle(&server, &ans, false, || {}, &mut |id, reason| {
        crate::reconcile_content::settle_owed(&mut b, id, reason)
    });
    drop(server);
    let (code, _, err) = asked.join().unwrap();
    assert_eq!(code, 0, "{err}");
    assert_eq!(over(&w, &c, &["held", "sp-a", "wait"], None).0, 0);
    let history = over(&w, &c, &["history", "sp-a"], None).1;
    assert_eq!(
        history.matches("\"event\": \"Hold\"").count(),
        1,
        "{history}"
    );
}

#[test_id(thl9vdz)]
#[test]
fn hold_held_and_unhold_are_answered_by_the_socket_with_the_clis_exit_codes() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-a");
    assert_eq!(
        over(&w, &c, &["held", "sp-a", "wait"], None).0,
        1,
        "not held yet"
    );
    let (code, _, err) = over(
        &w,
        &c,
        &[
            "hold",
            "sp-a",
            "wait",
            "snooze-until:9999999999",
            "operator",
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(over(&w, &c, &["held", "sp-a", "wait"], None).0, 0);
    assert_eq!(over(&w, &c, &["holds", "sp-a"], None).1.trim(), "wait");
    assert_eq!(
        over(&w, &c, &["unhold", "sp-a", "wait", "operator"], None).0,
        0
    );
    assert_eq!(over(&w, &c, &["held", "sp-a", "wait"], None).0, 1);
    let (code, _, err) = over(&w, &c, &["hold", "sp-a", "nonsense"], None);
    assert_ne!(code, 0);
    assert!(
        !err.is_empty(),
        "a refusal keeps its text, on stderr: {err}"
    );
}

fn hold_seq(w: &World, c: &Content, id: &str) -> String {
    let history: serde_json::Value =
        serde_json::from_str(&over(w, c, &["history", id, "--machine", "bead"], None).1).unwrap();
    let rows = history.as_array().unwrap();
    let hold = rows.iter().rev().find(|r| r["event"] == "Hold").unwrap();
    hold["seq"].to_string().trim_matches('"').to_string()
}

#[test_id(tbg8bua)]
#[test]
fn a_refused_unhold_of_an_ask_names_the_reply_that_lifts_it() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-a");
    let (code, _, err) = over(
        &w,
        &c,
        &["hold", "sp-a", "ask", "which way?", "dwarf"],
        None,
    );
    assert_eq!(code, 0, "{err}");
    let seq = hold_seq(&w, &c, "sp-a");
    let (code, _, err) = over(&w, &c, &["unhold", "sp-a", "ask", "concierge"], None);
    assert_eq!(code, 3, "{err}");
    assert!(
        err.contains(&format!("spira-lc reply sp-a seq:{seq}")),
        "{err}"
    );
    assert!(err.contains("spira-lc withdraw-ask sp-a"), "{err}");
    assert!(err.contains("since 17"), "the ask's age is named: {err}");
    assert!(!err.contains("Some("), "{err}");
    let (code, _, err) = over(&w, &c, &["reply", "sp-a", &format!("seq:{seq}")], None);
    assert_eq!(code, 0, "{err}");
    assert_eq!(over(&w, &c, &["held", "sp-a", "ask"], None).0, 1);
}

#[test_id(tojnj58)]
#[test]
fn a_refused_unhold_of_a_red_tip_hold_names_the_tip_to_pass() {
    let (w, c) = (World::new(), Content::default());
    let tip = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    w.file("sp-a", "task", None, &[]);
    let req = |n: &str| state_store::Request::new(n, "test", "t");
    w.store
        .create(
            "sp-a",
            Some("harness"),
            Some(tip),
            crate::callers::world::AT,
            &req("create"),
        )
        .unwrap();
    let kind = serde_json::to_string(&lifecycle::bead::BeadEventKind::Reopened {
        tip: tip.into(),
        cause: "red".into(),
        bars_tip: true,
    })
    .unwrap();
    let (code, _, err) = over(
        &w,
        &c,
        &[
            "event",
            "bead",
            "sp-a",
            "--expect",
            "SUBMITTED",
            "--version",
            "1",
            "--actor",
            "round",
            "--kind",
            &kind,
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = over(
        &w,
        &c,
        &[
            "hold",
            "sp-a",
            "manual",
            "verify",
            "concierge",
            "--purpose",
            "verify",
        ],
        None,
    );
    assert_eq!(code, 0, "{err}");
    let before = over(&w, &c, &["show", "sp-a"], None).1;
    let (code, _, err) = over(&w, &c, &["unhold", "sp-a", "manual", "concierge"], None);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains(&format!("--evidence-tip {tip}")), "{err}");
    assert!(
        err.contains("spira-lc unhold sp-a manual concierge --reason"),
        "{err}"
    );
    assert_eq!(over(&w, &c, &["show", "sp-a"], None).1, before);
}

#[test_id(tefcqnu)]
#[test]
fn a_refused_unhold_of_a_closed_item_says_there_is_nothing_to_lift() {
    let (w, c) = (World::new(), Content::default());
    filed(&w, "sp-a");
    w.drop("sp-a");
    let (code, _, err) = over(&w, &c, &["unhold", "sp-a", "manual", "concierge"], None);
    assert_eq!(code, 3, "{err}");
    assert!(
        err.contains("closed") && err.contains("nothing to lift"),
        "{err}"
    );
    assert!(!err.contains("Some("), "{err}");
}
