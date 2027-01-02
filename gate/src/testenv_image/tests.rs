use super::*;
use std::cell::{Cell, RefCell};

const DOCTOR_RED: &str = "STEP 6/9: RUN spira-config\n--> ok\nSTEP 7/9: RUN doctor-check\n26 ok, 3 waived, 1 FAIL\nFAIL docker — not found on PATH and not waived (add to waivers with a reason)\ndoctor-check: image build FAILED\n";

struct Fake {
    changed: Result<Vec<String>, String>,
    probe: Probe,
    probes: Cell<u32>,
    end: (i32, String, String),
    builds: Cell<u32>,
    detached: Cell<u32>,
    saved: RefCell<Vec<Record>>,
}

impl Fake {
    fn new(paths: &[&str], probe: Probe) -> Fake {
        Fake {
            changed: Ok(paths.iter().map(|p| p.to_string()).collect()),
            probe,
            probes: Cell::new(0),
            end: (0, String::new(), String::new()),
            builds: Cell::new(0),
            detached: Cell::new(0),
            saved: RefCell::new(Vec::new()),
        }
    }
    fn builds_to(mut self, rc: i32, log: &str) -> Fake {
        self.end = (rc, log.into(), String::new());
        self
    }
}

struct Done<'a>(&'a Fake);

impl Running for Done<'_> {
    fn wait(&mut self, _: Duration) -> Option<i32> {
        Some(self.0.end.0)
    }
    fn stderr(&self) -> String {
        self.0.end.2.clone()
    }
}

impl Host for Fake {
    fn changed(&self, _: &Path, _: &str) -> Result<Vec<String>, String> {
        self.changed.clone()
    }
    fn probe(&self, _: &Path) -> Probe {
        self.probes.set(self.probes.get() + 1);
        self.probe.clone()
    }
    fn build(&self, _: &Path, _: &Path) -> Result<Box<dyn Running + '_>, String> {
        self.builds.set(self.builds.get() + 1);
        Ok(Box::new(Done(self)))
    }
    fn detach(&self, _: &Path, _: &Path, _: &Path) -> Result<(), String> {
        self.detached.set(self.detached.get() + 1);
        Ok(())
    }
    fn read(&self, _: &Path) -> Option<String> {
        Some(self.end.1.clone())
    }
    fn save(&self, _: &Path, r: &Record) -> Result<(), String> {
        self.saved.borrow_mut().push(r.clone());
        Ok(())
    }
}

fn ask<'a>(record: Option<&'a Path>) -> Ask<'a> {
    Ask {
        tree: Path::new("."),
        base: "local/main",
        record,
        left_to_gate: false,
        no_containers: false,
        log: Path::new("build.log"),
    }
}

#[test_id(tlzvykh)]
#[test]
fn a_build_that_fails_at_a_doctor_check_line_is_the_trees_red_with_its_step() {
    let f = Fake::new(&["flake.lock"], Probe::Absent).builds_to(1, DOCTOR_RED);
    let v = run(&f, &ask(None));
    assert_eq!(v.rc, 1, "{v:?}");
    let said = v.lines.join("\n");
    assert!(said.contains(RED_REASON), "{said}");
    assert!(said.contains("STEP 7/9: RUN doctor-check"), "{said}");
    assert!(said.contains("FAIL docker — not found on PATH"), "{said}");
    assert!(said.contains(HAND_BUILD), "{said}");
    assert!(!said.contains("STEP 6/9"), "only the failing step: {said}");
}

#[test_id(tqd1tc9)]
#[test]
fn an_image_the_host_holds_passes_and_starts_no_build() {
    let f = Fake::new(
        &["flake.lock"],
        Probe::Ready("localhost/spira-testenv:t".into()),
    );
    let v = run(&f, &ask(None));
    assert_eq!(v.rc, 0, "{v:?}");
    assert!(v
        .lines
        .iter()
        .any(|l| l.starts_with("fence: testenv-image checked 1")));
    assert_eq!((f.builds.get(), f.detached.get()), (0, 0));
}

#[test_id(t3n08ld)]
#[test]
fn a_branch_that_changes_no_tag_input_passes_and_asks_the_backend_nothing() {
    let f = Fake::new(
        &["gate/src/lib.rs", "spira/testenv/README.md"],
        Probe::Absent,
    );
    let v = run(&f, &ask(None));
    assert_eq!(v.rc, 0, "{v:?}");
    assert!(v
        .lines
        .iter()
        .any(|l| l == "fence: testenv-image checked 2 changed-files"));
    assert_eq!(
        (f.probes.get(), f.builds.get(), f.detached.get()),
        (0, 0, 0)
    );
}

#[test_id(to8um39)]
#[test]
fn a_backend_that_cannot_be_reached_is_no_verdict_naming_it_never_a_red() {
    let f = Fake::new(
        &["flake.lock"],
        Probe::Unreachable("testenv: the docker container backend does not answer".into()),
    );
    let v = run(&f, &ask(None));
    assert_eq!(v.rc, 75, "{v:?}");
    let said = v.lines.join("\n");
    assert!(
        said.contains("could not run: testenv: the docker container backend does not answer"),
        "{said}"
    );
    assert!(!said.contains(RED_REASON), "{said}");
    assert_eq!(f.builds.get(), 0);
    let v = run(
        &f,
        &Ask {
            no_containers: true,
            ..ask(None)
        },
    );
    assert_eq!(v.rc, 0, "{v:?}");
    assert!(
        v.lines[0].contains("not run here, left to the gate"),
        "{v:?}"
    );
    assert_eq!(f.builds.get(), 0);
}

#[test_id(tf72k60)]
#[test]
fn under_a_gate_a_cold_build_is_started_apart_and_the_step_does_not_wait() {
    let f = Fake::new(&["flake.lock"], Probe::Absent);
    let v = run(&f, &ask(Some(Path::new("rec.json"))));
    assert_eq!(v.rc, 0, "{v:?}");
    assert_eq!((f.detached.get(), f.builds.get()), (1, 0));
    assert!(matches!(f.saved.borrow()[..], [Record::Building { .. }]));
}

#[test_id(tkfec5j)]
#[test]
fn under_work_checks_an_absent_image_is_deferred_to_the_round_and_starts_no_build() {
    let f = Fake::new(&["flake.lock"], Probe::Absent);
    let v = run(
        &f,
        &Ask {
            left_to_gate: true,
            ..ask(None)
        },
    );
    assert_eq!(v.rc, 0, "{v:?}");
    assert_eq!((f.builds.get(), f.detached.get()), (0, 0));
    assert!(f.saved.borrow().is_empty());
    assert!(
        v.lines.iter().any(|l| l.contains("deferred to the round")),
        "{v:?}"
    );
    assert!(v
        .lines
        .iter()
        .any(|l| l.starts_with("fence: testenv-image checked 1 image (")));
}

#[test_id(th82quu)]
#[test]
fn without_work_checks_or_a_gate_record_the_build_is_waited_for_and_is_the_verdict() {
    let f = Fake::new(&["flake.lock"], Probe::Absent).builds_to(1, DOCTOR_RED);
    let v = run(&f, &ask(None));
    assert_eq!((f.builds.get(), f.detached.get()), (1, 0));
    assert_eq!(v.rc, 1, "{v:?}");
}

#[test_id(tkqdtso)]
#[test]
fn a_tag_that_cannot_be_hashed_is_the_trees_red_and_a_gate_reports_it_after_the_tests() {
    let why = "testenv tag: cannot read flake.lock";
    let f = Fake::new(&["flake.lock"], Probe::Unhashable(why.into()));
    let v = run(&f, &ask(None));
    assert_eq!(v.rc, 1, "{v:?}");
    assert!(v.lines.join("\n").contains(why));
    let g = run(&f, &ask(Some(Path::new("rec.json"))));
    assert_eq!(g.rc, 0, "{g:?}");
    let [Record::Red { evidence }] = &f.saved.borrow()[..] else {
        panic!("{:?}", f.saved.borrow());
    };
    assert_eq!(evidence, why);
}

#[test_id(t0linlx)]
#[test]
fn the_supervisor_leaves_the_record_the_engine_settles() {
    let red = Fake::new(&[], Probe::Absent).builds_to(1, DOCTOR_RED);
    assert_eq!(
        supervise(&red, Path::new("."), Path::new("r"), Path::new("l")),
        0
    );
    let Record::Red { evidence } = red.saved.borrow()[0].clone() else {
        panic!("{:?}", red.saved.borrow());
    };
    assert!(evidence.contains("FAIL docker — not found on PATH"));
    let built = Fake::new(&[], Probe::Absent).builds_to(0, "");
    supervise(&built, Path::new("."), Path::new("r"), Path::new("l"));
    assert!(matches!(built.saved.borrow()[..], [Record::Ready { .. }]));
}

#[test_id(txcea5o)]
#[test]
fn a_build_that_never_reached_a_step_or_ran_out_of_disk_is_the_hosts_not_the_trees() {
    assert!(
        matches!(classify(1, "", "podman: not found"), End::Fault(c) if c.contains("podman: not found"))
    );
    assert!(matches!(
        classify(1, "STEP 3/9: RUN x\nwrite: no space left on device\n", ""),
        End::Fault(c) if c.contains("disk")
    ));
    assert_eq!(classify(0, "", ""), End::Built);
    assert!(
        matches!(classify(2, "[2/2] STEP 1/3: RUN y\nboom\n", ""), End::Red(e) if e.starts_with("[2/2] STEP 1/3: RUN y"))
    );
}

#[test_id(tz4uvb1)]
#[test]
fn a_build_still_running_when_the_tests_end_is_left_to_the_batcher_on_the_verdict() {
    let building = serde_json::to_string(&Record::Building {
        image: String::new(),
    })
    .unwrap();
    assert!(
        matches!(settle(Some(&building)), Settle::Pass(Some(n)) if n.contains("left to the batcher"))
    );
    assert_eq!(settle(None), Settle::Pass(None));
    let red = serde_json::to_string(&Record::Red {
        evidence: "e".into(),
    })
    .unwrap();
    assert_eq!(settle(Some(&red)), Settle::Red("e".into()));
    assert!(matches!(settle(Some("{")), Settle::Fault(_)));
}
