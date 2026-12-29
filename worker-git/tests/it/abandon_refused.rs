// The abandon and land effects run against a `queue` that refuses.

use worker_git::batcher_local as worker;

#[test_id(t8tsdr8)]
#[test]
fn an_abandon_the_queue_refuses_is_a_failed_effect() {
    let tmp = testkit::TempDir::new("abandon-refused");
    let home = tmp.path().to_path_buf();
    testkit::write_exe(
        home.join("queue"),
        "#!/bin/sh\necho 'the round stays open' >&2\nexit 1\n",
    );
    let env = || Ok(batcher_cut::io::lifecycle_tests_env(&home));
    let repo = |_: &batcher_cut::io::Env, name: &str| {
        Ok(batcher_cut::io::Repo {
            name: name.into(),
            path: home.clone(),
            base: "main".into(),
            forge: "forge".into(),
            land: batcher_cut::io::Land::Local,
        })
    };
    let refs = spira_pub::refs::RefBus::off();
    let none = |_: &str| Ok(String::new());
    let ports = worker::Ports {
        run: &home,
        env: &env,
        repo: &repo,
        units: None,
        refs: &refs,
        land: &|_, _, _| Err("no land here".into()),
        rounds: &|_| Ok(vec![]),
        send_ask: &none,
        holds_image: &|_, _, _, _| Err("no container store here".into()),
    };
    use deciders::batcher_local as bl;
    for bead in ["", bl::NO_DRIVER, bl::ROUND_UNJUDGED, bl::ROUND_FLIP_LIMIT] {
        let leg = serde_json::json!({
            "repo": "fixture",
            "batch": "B1",
            "bead": bead,
            "why": "refused",
        });

        let why = worker::abandon(&ports, &leg.to_string()).unwrap_err();

        assert!(why.contains("B1 is still open"), "{bead:?}: {why}");
    }
}

#[test_id(t4yj1ct)]
#[test]
fn a_land_whose_release_got_no_verdict_answers_the_decider_as_unanswered() {
    let tmp = testkit::TempDir::new("land-unanswered");
    let home = tmp.path().to_path_buf();
    let env = || Ok(batcher_cut::io::lifecycle_tests_env(&home));
    let repo = |_: &batcher_cut::io::Env, name: &str| {
        Ok(batcher_cut::io::Repo {
            name: name.into(),
            path: home.clone(),
            base: "main".into(),
            forge: "forge".into(),
            land: batcher_cut::io::Land::Local,
        })
    };
    let refs = spira_pub::refs::RefBus::off();
    let none = |_: &str| Ok(String::new());
    let ports = worker::Ports {
        run: &home,
        env: &env,
        repo: &repo,
        units: None,
        refs: &refs,
        land: &|_, _, _| {
            Ok(batcher_cut::io::LandRun {
                outcome: batcher_cut::io::LandOutcome::Refused,
                refusal: "no verdict".into(),
                code: Some(batcher_cut::io::LAND_RELEASE_UNANSWERED_EXIT),
            })
        },
        rounds: &|_| Ok(vec![]),
        send_ask: &none,
        holds_image: &|_, _, _, _| Err("no container store here".into()),
    };
    let leg = serde_json::json!({"repo": "fixture", "batch": "B1"});

    let said = worker::land(&ports, &leg.to_string()).unwrap();

    let landed: deciders::batcher_local::Landed = serde_json::from_str(&said).unwrap();
    assert!(
        landed.release_refused.is_some_and(|r| r.unanswered),
        "{said}"
    );
}
