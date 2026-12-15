use super::*;

#[test_id(tit30vd)]
#[test]
fn a_landing_moves_the_round_and_every_member_in_one_txn() {
    let r = Rig::new();
    green_round(&r);
    let req = r.req();
    let p = r.s.plan_land("b-1", &fast_forward(4), AT, &req).unwrap();
    let Ran::Done { applied, .. } = r.s.run_planned(p, &req, "land").unwrap() else {
        panic!("the landing did not run");
    };
    assert_eq!(
        applied,
        vec![true; 5],
        "FastForward, and Delivered twice per member"
    );
    assert_eq!(
        r.s.batch("b-1").unwrap().unwrap().1.value.row.state,
        BatchState::Landed
    );
    for id in ["sp-a", "sp-b"] {
        assert_eq!(r.state(id), BeadState::Landed);
        let d = r.s.delivery(id).unwrap().unwrap().value;
        assert_eq!(
            (d.state, d.merge_sha.as_deref()),
            (DeliveryState::Exited, Some("M1"))
        );
    }
}

#[test_id(thw2jk7)]
#[test]
fn a_landing_whose_member_moved_after_the_plan_writes_nothing() {
    let r = Rig::new();
    green_round(&r);
    let req = r.req();
    let p = r.s.plan_land("b-1", &fast_forward(4), AT, &req).unwrap();
    r.ok(&["set-repo", "sp-b", "other"]);
    let Ran::Done { applied, .. } = r.s.run_planned(p, &req, "land").unwrap() else {
        panic!("the landing did not run");
    };
    assert_eq!(applied, vec![false; 5]);
    assert_eq!(
        r.s.batch("b-1").unwrap().unwrap().1.value.row.state,
        BatchState::Green
    );
    for id in ["sp-a", "sp-b"] {
        assert_eq!(r.state(id), BeadState::InDelivery);
        assert_eq!(
            r.s.delivery(id).unwrap().unwrap().value.state,
            DeliveryState::Batched
        );
    }
}

#[test_id(tauz703)]
#[test]
fn a_landing_names_each_member_whose_bead_row_did_not_take_delivered() {
    let r = Rig::new();
    green_round(&r);
    put_records(&r, &[("sp-a".to_string(), "spira", BeadState::Dropped)]);
    r.s.delete("sp-b", false, &r.req()).unwrap();
    assert!(
        r.s.record("sp-b").unwrap().is_none(),
        "positive control: sp-b has no row"
    );
    let (rc, out) = r.lc(&[
        "land",
        "b-1",
        "--expect",
        "GREEN",
        "--version",
        "4",
        "--actor",
        "test",
        "--sha",
        "M1",
    ]);
    assert_eq!(rc, 0, "the fast-forward is still recorded: {out}");
    let answer: serde_json::Value = serde_json::from_str(&out).unwrap();
    let named: Vec<&str> = answer["undelivered"]
        .as_array()
        .unwrap_or_else(|| panic!("the answer names no member: {out}"))
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(named.len(), 2, "{out}");
    assert!(
        named[0].starts_with("member sp-a: bead row did not take Delivered: Terminal"),
        "{out}"
    );
    assert_eq!(
        named[1],
        "member sp-b: bead row did not take Delivered: no lifecycle row"
    );
    assert_eq!(
        r.s.batch("b-1").unwrap().unwrap().1.value.row.state,
        BatchState::Landed
    );
    let history = r.s.history("sp-a", Some("bead")).unwrap();
    assert!(
        history.iter().any(|c| c.audit.event == "Delivered"
            && !c.audit.applied
            && c.audit.evidence["note"].as_str() == Some(named[0])),
        "{history:?}"
    );
}

#[test_id(t2hemms)]
#[test]
fn a_landing_sends_no_second_delivered_to_a_member_already_landed_for_its_tip() {
    let r = Rig::new();
    green_round(&r);
    land_ahead_of_the_round(&r, "sp-a", T1);
    let (rc, out) = r.lc(&[
        "land",
        "b-1",
        "--expect",
        "GREEN",
        "--version",
        "4",
        "--actor",
        "test",
        "--sha",
        "M1",
    ]);
    assert_eq!(rc, 0, "{out}");
    assert!(!out.contains("undelivered"), "{out}");
    let history = r.s.history("sp-a", Some("bead")).unwrap();
    assert!(history.iter().all(|c| c.audit.applied), "{history:?}");
    assert_eq!(
        history
            .iter()
            .filter(|c| c.audit.event == "Delivered")
            .count(),
        1,
        "{history:?}"
    );
    let d = r.s.delivery("sp-a").unwrap().unwrap().value;
    assert_eq!(
        (d.state, d.merge_sha.as_deref()),
        (DeliveryState::Exited, Some("M1"))
    );
}

#[test_id(tgyz36q)]
#[test]
fn a_landing_names_a_member_already_landed_for_another_tip() {
    let r = Rig::new();
    green_round(&r);
    land_ahead_of_the_round(&r, "sp-a", T3);
    let (rc, out) = r.lc(&[
        "land",
        "b-1",
        "--expect",
        "GREEN",
        "--version",
        "4",
        "--actor",
        "test",
        "--sha",
        "M1",
    ]);
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains("member sp-a: bead row did not take Delivered: Terminal"),
        "{out}"
    );
    let history = r.s.history("sp-a", Some("bead")).unwrap();
    assert!(
        history
            .iter()
            .any(|c| c.audit.event == "Delivered" && !c.audit.applied),
        "{history:?}"
    );
}

#[test_id(tp1yhsj)]
#[test]
fn a_landing_sends_no_second_delivered_to_a_member_landed_by_content_on_base_at_its_sha() {
    let settled = format!("settle-landed:{T1} ancestor-of:local/main@X");
    for proof in [
        "merge-tree:M1",
        "ancestry:M1",
        "landed:M1",
        settled.as_str(),
    ] {
        let r = Rig::new();
        green_round(&r);
        land_by_content_on_base(&r, "sp-a", proof);
        let (rc, out) = r.lc(&[
            "land",
            "b-1",
            "--expect",
            "GREEN",
            "--version",
            "4",
            "--actor",
            "test",
            "--sha",
            "M1",
        ]);
        assert_eq!(rc, 0, "{proof}: {out}");
        assert!(!out.contains("undelivered"), "{proof}: {out}");
        let history = r.s.history("sp-a", Some("bead")).unwrap();
        assert!(
            history.iter().all(|c| c.audit.applied),
            "{proof}: {history:?}"
        );
        let d = r.s.delivery("sp-a").unwrap().unwrap().value;
        assert_eq!(
            (d.state, d.merge_sha.as_deref()),
            (DeliveryState::Exited, Some("M1")),
            "{proof}"
        );
    }
}

#[test_id(t74du3f)]
#[test]
fn a_landing_names_a_member_landed_by_content_on_base_at_another_sha() {
    let settled_other_tip = format!("settle-landed:{T3} ancestor-of:local/main@X");
    for proof in ["merge-tree:M9", settled_other_tip.as_str()] {
        let r = Rig::new();
        green_round(&r);
        land_by_content_on_base(&r, "sp-a", proof);
        let (rc, out) = r.lc(&[
            "land",
            "b-1",
            "--expect",
            "GREEN",
            "--version",
            "4",
            "--actor",
            "test",
            "--sha",
            "M1",
        ]);
        assert_eq!(rc, 0, "{proof}: {out}");
        assert!(
            out.contains("member sp-a: bead row did not take Delivered: Terminal"),
            "{proof}: {out}"
        );
    }
}

fn land_ahead_of_the_round(r: &Rig, id: &str, merge_sha: &str) {
    let version =
        r.s.record(id)
            .unwrap()
            .unwrap()
            .value
            .row
            .version
            .to_string();
    let delivered = format!(r#"{{"Delivered":{{"merge_sha":"{merge_sha}","proof":"ancestry"}}}}"#);
    r.bead_event(id, "IN_DELIVERY", &version, &delivered);
    assert_eq!(r.state(id), BeadState::Landed);
}

fn land_by_content_on_base(r: &Rig, id: &str, proof: &str) {
    let version =
        r.s.record(id)
            .unwrap()
            .unwrap()
            .value
            .row
            .version
            .to_string();
    let on_base = serde_json::json!({"ContentOnBase": {"proof": proof}}).to_string();
    r.bead_event(id, "IN_DELIVERY", &version, &on_base);
    assert_eq!(r.state(id), BeadState::Landed);
}

#[test_id(tz99khw)]
#[test]
fn a_landing_whose_every_member_took_delivered_names_none() {
    let r = Rig::new();
    green_round(&r);
    let (rc, out) = r.lc(&[
        "land",
        "b-1",
        "--expect",
        "GREEN",
        "--version",
        "4",
        "--actor",
        "test",
        "--sha",
        "M1",
    ]);
    assert_eq!(rc, 0, "{out}");
    assert!(!out.contains("undelivered"), "{out}");
}

#[test_id(twklda8)]
#[test]
fn a_batch_event_its_machine_refuses_writes_no_round_and_is_audited() {
    let r = Rig::new();
    green_round(&r);
    let before =
        r.s.contract()
            .get(&keys::batch("spira", "b-1"))
            .unwrap()
            .unwrap();
    let req = r.req();
    let p = r.s.plan_land("b-1", &fast_forward(3), AT, &req).unwrap();
    let Planned::Ran(Ran::Refused { rev, refusal }) = p else {
        panic!("a stale landing was planned");
    };
    assert_eq!(
        refusal,
        lifecycle::Refusal::StaleVersion {
            given: 3,
            current: 4
        }
    );
    let after =
        r.s.contract()
            .get(&keys::batch("spira", "b-1"))
            .unwrap()
            .unwrap();
    assert_eq!(after.mod_rev, before.mod_rev);
    let (_, audits) = r.audits_at(rev);
    assert_eq!(audits[0].refusal.as_deref(), Some("StaleVersion"));
    assert_eq!(r.s.history("b-1", Some("batch")).unwrap().len(), 5);
}

#[test_id(tzl1i5p)]
#[test]
fn a_round_landing_enqueues_one_closeout_for_each_github_member_and_none_for_the_rest() {
    let r = Rig::new().with_refs(&[("sp-a", "github:o/r#7")]);
    green_round(&r);
    let req = r.req();
    let p = r.s.plan_land("b-1", &fast_forward(4), AT, &req).unwrap();
    r.s.run_planned(p, &req, "land").unwrap();
    let rows = r.s.gh_closeouts().unwrap();
    assert_eq!(
        rows.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
        ["sp-a"],
        "{rows:?}"
    );
    assert_eq!(
        (
            rows[0].1["outcome_state"].as_str(),
            rows[0].1["external_ref"].as_str()
        ),
        (Some("LANDED"), Some("github:o/r#7"))
    );
    r.s.gh_closeout_done("sp-a", &r.req()).unwrap();
    let again = r.lc(&[
        "event",
        "bead",
        "sp-a",
        "--expect",
        "LANDED",
        "--version",
        "99",
        "--actor",
        "test",
        "--kind",
        r#"{"ContentOnBase":{"proof":"p"}}"#,
    ]);
    assert_ne!(
        again.0, 0,
        "a landed bead refuses a second landing: {}",
        again.1
    );
    assert!(
        r.s.gh_closeouts().unwrap().is_empty(),
        "a repeated landing event enqueues nothing"
    );
}

#[test_id(thqpevx)]
#[test]
fn a_content_on_base_landing_enqueues_one_closeout() {
    let r = Rig::new().with_refs(&[("sp-a", "github:o/r#7")]);
    r.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    r.bead_event("sp-a", "READY", "0", r#"{"ContentOnBase":{"proof":"p"}}"#);
    assert_eq!(r.state("sp-a"), BeadState::Landed);
    assert_eq!(r.s.gh_closeouts().unwrap().len(), 1);
}

#[test_id(tzgmims)]
#[test]
fn a_round_at_the_member_cap_is_cut_and_landed_over_older_newest_audit_entries() {
    let r = Rig::new();
    let members: Vec<(String, String)> = (0..state_store::limits::MAX_CUT_MEMBERS)
        .map(|n| (format!("sp-m{n:02}"), T1.to_string()))
        .collect();
    for (id, tip) in &members {
        r.certified(id, tip);
    }
    let older = ["IN_DELIVERY", "LANDED"]
        .iter()
        .flat_map(|state| (0..8).map(move |n| keys::newest_audit(state, 1, &format!("sp-old{n}"))))
        .fold(state_store::Txn::new(), |t, key| {
            let entry = serde_json::json!({ "at": 1, "bead": "sp-old" });
            t.put(&key, state_store::Object::new(entry))
        });
    r.s.contract().txn(&older, &r.req()).unwrap();

    let p = r.s.plan_cut(&r.cut_spec(&members)).unwrap();
    let Ran::Done { applied, .. } = r.s.run_planned(p, &r.req(), "cut").unwrap() else {
        panic!("the cut did not run");
    };
    assert!(applied.iter().all(|a| *a), "{applied:?}");
    let version = r.s.batch("b-1").unwrap().unwrap().1.value.row.version;
    batch_event(
        &r,
        BatchState::Open,
        version,
        BatchEventKind::CiStarted { run: "r1".into() },
    );
    batch_event(
        &r,
        BatchState::CiRunning,
        version + 1,
        BatchEventKind::Green,
    );
    let req = r.req();
    let p =
        r.s.plan_land("b-1", &fast_forward(version + 2), AT, &req)
            .unwrap();
    let Ran::Done { applied, .. } = r.s.run_planned(p, &req, "land").unwrap() else {
        panic!("the landing did not run");
    };
    assert!(applied.iter().all(|a| *a), "{applied:?}");
    let (_, newest) = r.s.newest_audit_into(0, "LANDED").unwrap().unwrap();
    assert_eq!(newest, members.last().unwrap().0);
}

#[test_id(tu9sng3)]
#[test]
fn a_landing_that_lands_two_members_in_one_commit_pushes_a_sample_for_each() {
    let b = MemBackend::new();
    let clock = clock();
    let (_, got) = spira_otel::metrics::fixture::capture(|sink| {
        let r = Rig::on(b, &clock);
        let r = Rig {
            s: r.s.with_metrics(sink.clone()),
            n: r.n,
        };
        green_round(&r);
        let req = r.req();
        let p = r.s.plan_land("b-1", &fast_forward(4), AT, &req).unwrap();
        r.s.run_planned(p, &req, "land").unwrap();
    });
    let got: Vec<_> = got
        .iter()
        .filter(|m| m.name == "spira_landing_last_at")
        .collect();
    assert_eq!(got.len(), 2, "{got:?}");
    for m in got {
        assert_eq!(m.label("repo"), Some("spira"));
        assert_eq!(m.value, AT as f64);
    }
}
