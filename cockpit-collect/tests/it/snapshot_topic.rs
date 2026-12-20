//! The `snapshot` verb against a throwaway broker.

use std::path::Path;

use spira_test_id::test_id;

#[test_id(tjtj3cg)]
#[test]
fn the_snapshot_verb_prints_the_retained_body_and_says_why_when_there_is_none() {
    let broker = testkit::broker::Broker::up();
    let dir = testkit::TempDir::new("snapshot-verb");
    let text = |p: &Path| p.display().to_string();
    let toml = spira_config::process::fixture_toml(
        dir.path(),
        &[
            ("SPIRA_RUN", &text(dir.path())),
            ("SPIRA_BROKER_SOCKET", &text(broker.socket())),
        ],
    );
    // A loaded host can keep the verb's 2s mirror from syncing: that is not an answer from the
    // broker, so it is asked again until it has read one.
    let verb = || {
        (0..30)
            .map(|_| {
                std::process::Command::new(testkit::bin_exe("cockpit-collect"))
                    .arg("snapshot")
                    .env("SPIRA_TOML", &toml)
                    .env("SPIRA_HOME", spira_config::process::fixture_home())
                    .output()
                    .unwrap()
            })
            .find(|out| !String::from_utf8_lossy(&out.stderr).contains("not mirrored"))
            .expect("the verb never reached the broker")
    };
    let none = verb();
    let why = String::from_utf8_lossy(&none.stderr);
    assert_eq!(none.status.code(), Some(1), "{why}");
    assert!(why.contains("cockpit/snapshot"), "{why}");

    testkit::broker::retain(
        broker.socket(),
        &[(
            "cockpit/snapshot".into(),
            spira_pub::cockpit::payload("SP_AT='1'\n").to_string(),
        )],
    );
    let held = verb();
    assert_eq!(
        (held.status.code(), String::from_utf8_lossy(&held.stdout)),
        (Some(0), "SP_AT='1'\n".into()),
        "{}",
        String::from_utf8_lossy(&held.stderr)
    );
}

mod program {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use cockpit_collect::probes::Kv;
    use cockpit_ops::snapshot::serve::{Broker, Env, Outcome, Tier, TierSpec};
    use cockpit_ops::snapshot::view::Edges;
    use serde_json::Value;
    use spira_test_id::test_id;

    /// The probe of one test: what it reads is "the store".
    fn reading(held: &Mutex<String>) -> Option<Kv> {
        Some(vec![("SP_STORE".into(), held.lock().unwrap().clone())])
    }

    macro_rules! tier_over {
        ($spec:ident, $store:ident, $probe:literal) => {
            static $store: Mutex<String> = Mutex::new(String::new());
            fn read(_: &str) -> Option<Kv> {
                reading(&$store)
            }
            static $spec: TierSpec = TierSpec {
                name: "5s",
                probes: &[($probe, 1_000)],
                cadence_key: "SPIRA_RUNTIME_COCKPIT_TIER_5S_SECS",
                store: &[],
                topics: &[],
                needs_view_dir: false,
            };
        };
    }

    struct Rig {
        broker: testkit::broker::Broker,
        run: testkit::TempDir,
        sent: AtomicUsize,
        link: Broker,
        logged: Mutex<Vec<String>>,
    }

    impl Rig {
        fn new() -> Rig {
            let broker = testkit::broker::Broker::up();
            let mut options = spira_pub::Options::new(
                broker.socket(),
                Arc::new(runtime::ports::WallClock),
                Box::new(ports::SeededRng::new(7)),
            );
            // clock-safe: only ends a hung dial; the default second is a loaded host's to spend.
            options.connect_deadline = std::time::Duration::from_secs(3600);
            let publisher = spira_pub::Publisher::with("cockpit-snapshot-test", options).unwrap();
            Rig {
                broker,
                run: testkit::TempDir::new("snapshot-program"),
                sent: AtomicUsize::new(0),
                link: Broker::over(publisher),
                logged: Mutex::default(),
            }
        }

        fn pass(
            &self,
            tier: &mut Tier,
            probe: fn(&str) -> Option<Kv>,
            supervised: bool,
            fail: bool,
        ) -> Outcome {
            let _env = testkit::env_read();
            let edges = Edges {
                run_dir: self.run.path().to_path_buf(),
                broker: None,
                lc_socket: Default::default(),
                units: None,
                vm_pool: None,
            };
            let send = |topic: &str, payload: &Value| {
                self.sent.fetch_add(1, Ordering::SeqCst);
                if fail {
                    return Err("broker down".to_string());
                }
                self.link.send(topic, payload)
            };
            let env = Env {
                run_dir: self.run.path(),
                view_dir: std::path::Path::new(""),
                edges: &edges,
                supervised,
                probe,
                key_of: |_| None,
                send: &send,
                log: &|line| self.logged.lock().unwrap().push(line.to_string()),
            };
            tier.pass(&env)
        }

        fn retained(&self, wanted: &str) -> bool {
            let got = spira_pub::cockpit::read_when(
                self.broker.socket(),
                std::time::Duration::from_secs(5),
                |body| body.contains(wanted),
            );
            got.is_ok()
        }
    }

    // covers: UC-cockpit-observability-01
    #[test_id(tj4014i)]
    #[test]
    fn a_store_change_seen_by_the_program_publishes_a_changed_retained_snapshot() {
        tier_over!(SPEC, STORE, "cockpit.alpha");
        let rig = Rig::new();
        let mut tier = Tier::new(&SPEC);
        *STORE.lock().unwrap() = "one".into();
        assert!(rig.pass(&mut tier, read, true, false).published);
        assert!(rig.retained("SP_STORE='one'"));
        *STORE.lock().unwrap() = "two".into();
        assert!(rig.pass(&mut tier, read, true, false).published);
        assert!(rig.retained("SP_STORE='two'"));
    }

    // covers: UC-cockpit-observability-01
    #[test_id(typ9ovw)]
    #[test]
    fn an_unchanged_reading_publishes_nothing() {
        tier_over!(SPEC, STORE, "cockpit.beta");
        let rig = Rig::new();
        let mut tier = Tier::new(&SPEC);
        *STORE.lock().unwrap() = "same".into();
        assert!(rig.pass(&mut tier, read, true, false).published);
        let sends = rig.sent.load(Ordering::SeqCst);
        let again = rig.pass(&mut tier, read, true, false);
        assert!(!again.published && again.refused.is_none() && again.failed.is_none());
        assert_eq!(rig.sent.load(Ordering::SeqCst), sends);
    }

    // covers: UC-cockpit-observability-01
    #[test_id(t6yti9h)]
    #[test]
    fn an_instance_the_write_key_does_not_name_publishes_nothing_and_logs_why() {
        tier_over!(SPEC, STORE, "cockpit.gamma");
        let rig = Rig::new();
        let mut tier = Tier::new(&SPEC);
        *STORE.lock().unwrap() = "x".into();
        let out = rig.pass(&mut tier, read, false, false);
        let why = out.refused.expect("the refusal is named");
        assert!(
            why.contains("may_write") && why.contains("SPIRA_RUNTIME_COCKPIT_TIER_WRITE"),
            "{why}"
        );
        assert_eq!(rig.sent.load(Ordering::SeqCst), 0);
        let logged = rig.logged.lock().unwrap().join("\n");
        assert!(logged.contains(&why), "the reason is logged: {logged}");
        assert!(rig.broker.retained("cockpit/snapshot").is_empty());
    }

    #[test_id(tl1v45b)]
    #[test]
    fn a_failed_publish_is_asked_again_though_the_reading_is_unchanged() {
        tier_over!(SPEC, STORE, "cockpit.delta");
        let rig = Rig::new();
        let mut tier = Tier::new(&SPEC);
        *STORE.lock().unwrap() = "v".into();
        let failed = rig.pass(&mut tier, read, true, true);
        assert!(!failed.published && failed.failed.is_some());
        assert!(
            rig.pass(&mut tier, read, true, false).published,
            "asked again"
        );
        assert!(
            !rig.pass(&mut tier, read, true, false).published,
            "and then not"
        );
    }
}
