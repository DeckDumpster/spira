use super::*;
use std::cell::RefCell;

#[test_id(t39wdir)]
#[test]
fn deliberate_causes_list() {
    assert_eq!(
        deliberate_causes_text(),
        "work-close-converted 1\neject 0\nbatch-conflict 0\n"
    );
    assert!(admission_exempt("work-close-converted"));
    assert!(!admission_exempt("eject"));
    assert!(!admission_exempt("gate-red"));
    assert!(!admission_exempt("rebase-conflict"));
    assert!(!admission_exempt(""));
    assert!(!admission_exempt("unrecorded"));
}

// ---------------------------------------------------------------------------------------
// a fake World: every call recorded, nothing touches a subprocess or a filesystem

#[derive(Default)]
struct Fake {
    reopen_fails: bool,
    note_fails: bool,
    calls: RefCell<Vec<String>>,
}

impl Fake {
    fn log(&self, s: impl Into<String>) {
        self.calls.borrow_mut().push(s.into());
    }
    fn has(&self, s: &str) -> bool {
        self.calls.borrow().iter().any(|c| c == s)
    }
}

impl World for Fake {
    fn write_ejected(&mut self, id: &str, suites: &str) {
        self.log(format!("write_ejected {id} {suites}"));
    }
    fn record_failing(&mut self, id: &str, suites: &str) {
        self.log(format!("record_failing {id} {suites}"));
    }
    fn record_rejection(&mut self, id: &str, r: &spira_config::escalation::Rejection) {
        self.log(format!(
            "record_rejection {id} {}|{}|{}",
            r.cause, r.suites, r.reason
        ));
    }
    fn lc_reopen(&mut self, id: &str, cause: &str) -> Result<(), String> {
        self.log(format!("lc_reopen {id} {cause}"));
        if self.reopen_fails {
            Err("machine refused".into())
        } else {
            Ok(())
        }
    }
    fn stop_holder(&mut self, id: &str, cause: &str) -> Result<(), String> {
        self.log(format!("stop_holder {id} {cause}"));
        Ok(())
    }
    fn write_reopen_event(&mut self, id: &str, cause: &str) {
        self.log(format!("write_reopen_event {id} {cause}"));
    }
    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        self.log(format!("note {id} {text}"));
        if self.note_fails {
            Err("note refused".into())
        } else {
            Ok(())
        }
    }
}

fn opts(id: &str, cause: &str) -> Opts {
    Opts {
        id: id.into(),
        cause: cause.into(),
        note: String::new(),
        suites: String::new(),
    }
}

#[test_id(tz9skb0)]
#[test]
fn happy_path_every_step_in_order() {
    let mut w = Fake::default();
    let rc = run(&opts("sp-a", "gate-red"), &mut w).0;
    assert_eq!(rc, 0);
    assert_eq!(
        *w.calls.borrow(),
        vec![
            "stop_holder sp-a gate-red",
            "record_rejection sp-a gate-red||",
            "lc_reopen sp-a gate-red",
            "write_reopen_event sp-a gate-red",
        ]
    );
}

#[test_id(t01ksnk)]
#[test]
fn suites_write_the_sidecar() {
    let mut w = Fake::default();
    let mut o = opts("sp-a", "batch-eject");
    o.suites = "test-x.sh".into();
    run(&o, &mut w);
    assert!(w.has("write_ejected sp-a test-x.sh"));
}

#[test_id(t6g6i61)]
#[test]
fn no_suites_means_no_sidecar_write() {
    let mut w = Fake::default();
    run(&opts("sp-a", "gate-red"), &mut w);
    assert!(!w
        .calls
        .borrow()
        .iter()
        .any(|c| c.starts_with("write_ejected")));
}

#[test_id(tlw7d9m)]
#[test]
fn work_close_converted_is_exempt_leaves_the_row_alone() {
    let mut w = Fake::default();
    assert_eq!(run(&opts("sp-a", "work-close-converted"), &mut w).0, 0);
    assert!(
        !w.calls.borrow().iter().any(|c| c.starts_with("lc_reopen")),
        "the conversion carries the CERTIFIED row forward"
    );
    assert!(w.has("write_reopen_event sp-a work-close-converted"));
}

#[test_id(t4rpjk2)]
#[test]
fn eject_is_deliberate_but_not_exempt() {
    let mut w = Fake::default();
    run(&opts("sp-a", "eject"), &mut w);
    assert!(
        w.has("lc_reopen sp-a eject"),
        "the row is withdrawn through the machine"
    );
}

#[test_id(t64bzq8)]
#[test]
fn note_only_called_when_non_empty() {
    let mut w = Fake::default();
    run(&opts("sp-a", "gate-red"), &mut w);
    assert!(!w.calls.borrow().iter().any(|c| c.starts_with("note ")));

    let mut w2 = Fake::default();
    let mut o = opts("sp-a", "gate-red");
    o.note = "a human-readable note".into();
    run(&o, &mut w2);
    assert!(w2.has("note sp-a a human-readable note"));
}

#[test_id(tj2vel2)]
#[test]
fn lc_reopen_failure_sets_rc_1() {
    let mut w = Fake {
        reopen_fails: true,
        ..Default::default()
    };
    assert_eq!(run(&opts("sp-a", "gate-red"), &mut w).0, 1);
}

#[test_id(tyrfgz8)]
#[test]
fn note_failure_sets_rc_1_but_only_when_a_note_was_given() {
    let mut w = Fake {
        note_fails: true,
        ..Default::default()
    };
    assert_eq!(
        run(&opts("sp-a", "gate-red"), &mut w).0,
        0,
        "no note given: note's own (would-be) failure never runs"
    );

    let mut w2 = Fake {
        note_fails: true,
        ..Default::default()
    };
    let mut o = opts("sp-a", "gate-red");
    o.note = "x".into();
    assert_eq!(run(&o, &mut w2).0, 1);
}

#[test_id(t7llqwl)]
#[test]
fn write_reopen_event_failure_can_never_set_rc_nonzero() {
    // write_reopen_event has no Result at all in this trait — the bash wrapper it shims
    // always returns 0 regardless of what its child did, so there is nothing here that
    // COULD fail the reopen. This test exists so a future refactor that adds a Result to
    // the trait method has to consciously decide to keep ignoring it, not drift into
    // checking it by accident.
    let mut w = Fake::default();
    assert_eq!(run(&opts("sp-a", "gate-red"), &mut w).0, 0);
    assert!(w.has("write_reopen_event sp-a gate-red"));
}

#[test_id(t1fsmye)]
#[test]
fn every_failure_together_is_still_just_rc_1() {
    let mut w = Fake {
        reopen_fails: true,
        note_fails: true,
        ..Default::default()
    };
    let mut o = opts("sp-a", "gate-red");
    o.note = "x".into();
    assert_eq!(run(&o, &mut w).0, 1);
}

// ---------------------------------------------------------------------------------------
// crate::unpoison::Live's own `reopen::World` impl: the real bd / landing-pass argv shapes
// (wave 4.19, row I) — no fake, real subprocesses against fixture scripts, the same shape
// unpoison_tests.rs's own `live()` uses for its World impl.

// ---------------------------------------------------------------------------------------
// the harness stops the holding dwarf before the bead leaves WORKING

fn fake_dwarf(run: &std::path::Path, bead: &str, lease_until: i64) {
    std::fs::create_dir_all(run).unwrap();
    let pf = run.join(format!("dwarf-builder-{bead}.pid"));
    std::fs::write(&pf, "1\n").unwrap();
    std::fs::write(pf.with_extension("lease"), lease_until.to_string()).unwrap();
}

#[test_id(t9dl0xs)]
#[test]
fn a_live_holder_gets_a_stop_request_and_is_waited_for() {
    let dir = testkit::TempDir::new("spira-claim-stop-holder");
    let run = dir.join("run");
    fake_dwarf(&run, "sp-a", 10_000);
    let clock = std::cell::Cell::new(100i64);
    let ticks = std::cell::Cell::new(0);
    let r = stop_holder_in(
        &run,
        "sp-a",
        "local-tier-red",
        false,
        60,
        &|| clock.get(),
        &|| {
            clock.set(clock.get() + 1);
            ticks.set(ticks.get() + 1);
            // the dwarf sees the request on its next beat and tears down
            if run.join("dwarf/sp-a.stop").is_file() && ticks.get() == 3 {
                let _ = std::fs::remove_file(run.join("dwarf-builder-sp-a.lease"));
            }
        },
    );
    assert!(r.is_ok(), "{r:?}");
    assert!(ticks.get() >= 3, "returned before the dwarf exited");
    let said = std::fs::read_to_string(run.join("dwarf/sp-a.stop")).unwrap();
    assert!(said.contains("local-tier-red"), "{said}");
}

#[test_id(teuycm4)]
#[test]
fn a_holder_that_will_not_exit_refuses_the_release() {
    let dir = testkit::TempDir::new("spira-claim-stop-stuck");
    let run = dir.join("run");
    fake_dwarf(&run, "sp-a", 1_000_000);
    let clock = std::cell::Cell::new(100i64);
    let r = stop_holder_in(&run, "sp-a", "gate-red", false, 5, &|| clock.get(), &|| {
        clock.set(clock.get() + 1)
    });
    assert!(r.unwrap_err().contains("did not exit"));
}

#[test_id(tzczze3)]
#[test]
fn no_live_holder_and_an_dwarves_own_call_wait_for_nothing() {
    let dir = testkit::TempDir::new("spira-claim-stop-none");
    let run = dir.join("run");
    let never = || panic!("must not wait");
    assert!(stop_holder_in(&run, "sp-a", "x", false, 5, &|| 100, &never).is_ok());
    fake_dwarf(&run, "sp-a", 10_000);
    assert!(stop_holder_in(&run, "sp-a", "x", true, 5, &|| 100, &never).is_ok());
    assert!(
        !run.join("dwarf/sp-a.stop").exists(),
        "a dwarf's own hand-back must not stop itself"
    );
    fake_dwarf(&run, "sp-b", 50);
    assert!(
        stop_holder_in(&run, "sp-b", "x", false, 5, &|| 100, &never).is_ok(),
        "an expired lease is not a live holder"
    );
}

#[test_id(th31u5e)]
#[test]
fn a_refused_stop_leaves_the_bead_working() {
    struct Stuck(Fake);
    impl World for Stuck {
        fn write_ejected(&mut self, i: &str, s: &str) {
            self.0.write_ejected(i, s)
        }
        fn record_failing(&mut self, i: &str, s: &str) {
            self.0.record_failing(i, s)
        }
        fn record_rejection(&mut self, i: &str, r: &spira_config::escalation::Rejection) {
            self.0.record_rejection(i, r)
        }
        fn lc_reopen(&mut self, i: &str, c: &str) -> Result<(), String> {
            self.0.lc_reopen(i, c)
        }
        fn stop_holder(&mut self, _: &str, _: &str) -> Result<(), String> {
            Err("still running".into())
        }
        fn write_reopen_event(&mut self, i: &str, c: &str) {
            self.0.write_reopen_event(i, c)
        }
        fn note(&mut self, i: &str, t: &str) -> Result<(), String> {
            self.0.note(i, t)
        }
    }
    let mut w = Stuck(Fake::default());
    let (code, failures) = run(&opts("sp-a", "local-tier-red"), &mut w);
    assert_eq!(code, 1);
    assert_eq!(failures, vec!["stop-holder: still running".to_string()]);
    assert!(
        w.0.calls.borrow().is_empty(),
        "the row moved with the dwarf still running: {:?}",
        w.0.calls.borrow()
    );
}

#[test_id(t5psxrb)]
#[test]
fn the_stop_comes_before_the_state_leaves_working() {
    let mut w = Fake::default();
    assert_eq!(run(&opts("sp-a", "local-tier-red"), &mut w).0, 0);
    let calls = w.calls.borrow();
    let stop = calls
        .iter()
        .position(|c| c.starts_with("stop_holder"))
        .unwrap();
    let lc = calls
        .iter()
        .position(|c| c.starts_with("lc_reopen"))
        .unwrap();
    assert!(stop < lc);
    drop(calls);
    let mut w = Fake::default();
    assert_eq!(run(&opts("sp-a", "work-close-converted"), &mut w).0, 0);
    assert!(
        !w.has("stop_holder sp-a work-close-converted"),
        "a conversion is the holder's own hand-off"
    );
}

#[test_id(t2yqjie)]
#[test]
fn only_a_red_ejection_records_failing_checks() {
    let red = Opts {
        id: "sp-a".into(),
        cause: "eject-red".into(),
        note: String::new(),
        suites: "test-x.sh,test-y.sh".into(),
    };
    let mut w = Fake::default();
    assert_eq!(run(&red, &mut w).0, 0);
    assert!(
        w.has("record_failing sp-a test-x.sh,test-y.sh"),
        "{:?}",
        w.calls.borrow()
    );
    let plain = Opts {
        cause: "eject".into(),
        ..red
    };
    let mut w = Fake::default();
    assert_eq!(run(&plain, &mut w).0, 0);
    assert!(
        !w.calls
            .borrow()
            .iter()
            .any(|c| c.starts_with("record_failing")),
        "a harness eject judges nothing"
    );
}

#[test_id(t9rpske)]
#[test]
fn a_judged_reopen_records_a_rejection_and_a_harness_one_does_not() {
    let mut w = Fake::default();
    let red = Opts {
        id: "sp-a".into(),
        cause: "eject-red".into(),
        note: "five tests failed".into(),
        suites: "test-x.sh".into(),
    };
    assert_eq!(run(&red, &mut w).0, 0);
    assert!(
        w.has("record_rejection sp-a eject-red|test-x.sh|five tests failed"),
        "{:?}",
        w.calls.borrow()
    );
    for cause in ["eject", "gate-no-verdict", "gate-base-red", "queue-eject"] {
        let mut w = Fake::default();
        assert_eq!(
            run(
                &Opts {
                    cause: cause.into(),
                    ..red.clone()
                },
                &mut w
            )
            .0,
            0
        );
        assert!(
            !w.calls
                .borrow()
                .iter()
                .any(|c| c.starts_with("record_rejection")),
            "{cause} is not a rejection"
        );
    }
}

#[test_id(tj84d4o)]
#[test]
fn a_refused_lc_reopen_is_reported_with_its_step_and_the_machines_own_error() {
    let mut w = Fake {
        reopen_fails: true,
        ..Default::default()
    };
    let (code, failures) = run(&opts("sp-a", "gate-red"), &mut w);
    assert_eq!(code, 1);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].starts_with("lc-reopen:"), "{failures:?}");
    assert!(failures[0].contains("machine refused"), "{failures:?}");
}

#[test_id(tmdmllf)]
#[test]
fn a_failed_note_is_reported_with_its_step_and_bds_own_error() {
    let mut w = Fake {
        note_fails: true,
        ..Default::default()
    };
    let mut o = opts("sp-a", "gate-red");
    o.note = "why".into();
    let (code, failures) = run(&o, &mut w);
    assert_eq!(code, 1);
    assert_eq!(failures.len(), 1);
    assert!(failures[0].starts_with("note:"), "{failures:?}");
    assert!(failures[0].contains("note refused"), "{failures:?}");
}

#[test_id(tm2wwtw)]
#[test]
fn both_failures_are_reported_in_step_order() {
    let mut w = Fake {
        reopen_fails: true,
        note_fails: true,
        ..Default::default()
    };
    let mut o = opts("sp-a", "gate-red");
    o.note = "why".into();
    let (_, failures) = run(&o, &mut w);
    assert_eq!(failures.len(), 2);
    assert!(
        failures[0].starts_with("lc-reopen:") && failures[1].starts_with("note:"),
        "{failures:?}"
    );
}
