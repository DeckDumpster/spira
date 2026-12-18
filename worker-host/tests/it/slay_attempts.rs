// `slay` releasing a WORKING bead's claim, driven through its ports against a real control store,
// and the reconciler that then finishes the cancel it journalled.

use std::path::{Path, PathBuf};

use spira_config::admission::Procs;
use spira_config::session_containers::Reaped;
use spira_store::lc_call::LcClient;
use spira_world::slay::lc::LcLifecycle;
use spira_world::slay::{
    self, BeadView, Beads, Containers, Ctx, Dwarf, Git, Parsed, Ports, Report, SalvageFailed,
    Stopped,
};

use crate::attempts::{held_open, rig, unanswered_why, Rig, OTHER_SLOT, SLOT};

const BEAD: &str = "sp-x";

/// A host with no dwarf, worktree, branch or container: the attempt is all there is to stop.
struct Bare;

impl Beads for Bare {
    fn view(&self, id: &str) -> Option<BeadView> {
        Some(BeadView {
            id: id.into(),
            labels: vec![],
        })
    }
    fn clear_assignee(&self, _: &str) {}
    fn label_add(&self, _: &str, _: &str) {}
    fn label_remove(&self, _: &str, _: &str) {}
    fn note(&self, _: &str, _: &str) {}
    fn repo_root_of(&self, _: &str) -> Option<PathBuf> {
        Some("repo".into())
    }
}

impl Git for Bare {
    fn is_dir(&self, _: &Path) -> bool {
        false
    }
    fn branch_exists(&self, _: &Path, _: &str) -> bool {
        false
    }
    fn short_tip(&self, _: &Path, _: &str) -> Option<String> {
        None
    }
    fn landref(&self, _: &Path) -> Option<String> {
        None
    }
    fn names_bead_between(&self, _: &Path, _: &str, _: &str, _: &str) -> bool {
        false
    }
    fn ahead(&self, _: &Path, _: &str, _: &str) -> u64 {
        0
    }
    fn content_landed(&self, _: &Path, _: &str, _: &str) -> bool {
        false
    }
    fn abort_inflight(&self, _: &Path) {}
    fn commit_all(&self, _: &Path, _: &str) -> bool {
        false
    }
    fn park(&self, _: &Path, _: &str, _: &str) -> bool {
        false
    }
    fn salvage(&self, _: &str, _: &Path) -> Result<Option<PathBuf>, SalvageFailed> {
        Ok(None)
    }
    fn destroy_worktree(&self, _: &str, _: &Path, _: &Path, _: &str) -> bool {
        true
    }
    fn destroy_branch(&self, _: &str, _: &str, _: &Path, _: &str) -> Result<(), String> {
        Ok(())
    }
}

impl Dwarf for Bare {
    fn stop(&self, _: &str, _: Option<&str>, _: &mut Vec<String>) -> Stopped {
        Stopped::default()
    }
    fn alive(&self, _: &str) -> bool {
        false
    }
    fn pidfile_remains(&self, _: &str) -> bool {
        false
    }
}

impl Containers for Bare {
    fn reap(&self, _: &str, _: &str) -> Result<Vec<Reaped>, String> {
        Ok(vec![])
    }
}

impl Procs for Bare {
    fn start_of(&self, _: u32) -> Option<u64> {
        None
    }
    fn ppid_of(&self, _: u32) -> Option<u32> {
        None
    }
}

/// A dwarf whose stop gives its own claim back, as a slain session's teardown does.
struct Releasing<'a> {
    rig: &'a Rig,
    attempt: &'a str,
}

impl Dwarf for Releasing<'_> {
    fn stop(&self, id: &str, _: Option<&str>, _: &mut Vec<String>) -> Stopped {
        held_open(self.rig, self.attempt, "CANCELLING");
        self.rig.ok(&["holder-dead", id, "dwarf"]);
        Stopped::default()
    }
    fn alive(&self, _: &str) -> bool {
        false
    }
    fn pidfile_remains(&self, _: &str) -> bool {
        false
    }
}

fn slay_bead(rig: &Rig, flags: &[&str]) -> Report {
    slay_with_dwarf(rig, &Bare, flags)
}

fn slay_with_dwarf(rig: &Rig, dwarf: &dyn Dwarf, flags: &[&str]) -> Report {
    let lc = LcLifecycle(Ok(LcClient::socket(rig.store.socket())));
    let ports = Ports {
        git: &Bare,
        beads: &Bare,
        lc: &lc,
        dwarf,
        containers: &Bare,
        procs: &Bare,
    };
    let ctx = Ctx {
        run: Path::new("run"),
        submitted_label: "submitted",
        store: "the-store",
    };
    let mut argv = vec!["--bead".to_string(), BEAD.to_string()];
    argv.extend(flags.iter().map(|f| f.to_string()));
    let Ok(Parsed::Run(args)) = slay::parse_args(&argv) else {
        panic!("{argv:?}")
    };
    slay::slay(&ctx, &ports, &args)
}

fn slain(r: &Report) {
    assert_eq!(r.code, 0, "{:?}", r.out);
    assert_eq!(r.out.last().unwrap(), &format!("slain: {BEAD}"), "{r:?}");
}

fn bead_row(rig: &Rig) -> serde_json::Value {
    rig.ok(&["show", BEAD])["bead"].clone()
}

/// A dwarf's claim of the READY bead naming `attempt`, which binds it to the claim's fence.
fn claim(rig: &Rig, attempt: &str) -> String {
    let row = bead_row(rig);
    let version = row["version"].as_str().unwrap();
    rig.ok(&[
        "event",
        "bead",
        BEAD,
        "--expect",
        "READY",
        "--version",
        version,
        "--actor",
        "dwarf-x",
        "--kind",
        r#"{"Claim":{"holder":"dwarf-x@1.2","lease_until":4102444800,"persona":"builder"}}"#,
        "--attempt",
        attempt,
    ]);
    rig.show(attempt)["fence"].as_str().unwrap().to_string()
}

fn filed(rig: &Rig) {
    rig.ok(&["create-bead", BEAD, "--repo", "spira", "--ready"]);
}

fn working_on_executor(rig: &Rig) -> String {
    filed(rig);
    let id = rig.on_executor(SLOT, "RUNNING");
    claim(rig, &id);
    id
}

fn reserve_successor(rig: &Rig, succeeds: &str) -> (i32, String) {
    rig.lc(&[
        "reserve-attempt",
        "--rune",
        "builder",
        "--worker",
        "local",
        "--slot",
        SLOT,
        "--succeeds",
        succeeds,
    ])
}

fn slay_then_reconnect(flags: &[&str]) {
    let rig = rig();
    let id = working_on_executor(&rig);
    slain(&slay_bead(&rig, flags));
    assert_eq!(bead_row(&rig)["state"], "READY");
    held_open(&rig, &id, "CANCELLING");

    rig.adapter_says("fail");
    rig.flag("fail-stop");
    let done = rig.pass();
    unanswered_why(&done, &id);
    let shown = held_open(&rig, &id, "CANCELLING");
    assert!(shown["awaiting_since"].is_i64(), "{shown}");
    let (code, why) = reserve_successor(&rig, &id);
    assert_eq!(code, 3, "{why}");

    rig.adapter_says("running");
    let asked = rig.stops().matches(&id).count();
    rig.pass();
    assert_eq!(
        rig.stops().matches(&id).count(),
        asked + 1,
        "{}",
        rig.stops()
    );

    rig.adapter_says(&format!("ended:{id}"));
    let done = rig.pass();
    assert_eq!(done.steps, [(id.clone(), "cancelled".to_string())]);
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "CANCELLED", "{shown}");
    assert_eq!(shown["holds_slot"], false, "{shown}");
    rig.reserve(SLOT);
}

#[test_id(thonaii)]
#[test]
fn slay_cancels_the_bound_attempt_and_a_reconnect_stops_it_and_frees_its_slot() {
    slay_then_reconnect(&[]);
}

#[test_id(t5nezmx)]
#[test]
fn slay_keeping_work_cancels_the_bound_attempt_and_a_reconnect_stops_it_and_frees_its_slot() {
    slay_then_reconnect(&["--keep-work"]);
}

#[test_id(tinll2v)]
#[test]
fn only_the_attempt_under_the_released_claims_fence_is_cancelled() {
    let rig = rig();
    filed(&rig);
    let old = rig.on_executor(SLOT, "RUNNING");
    let older_fence = claim(&rig, &old);
    let elsewhere = rig.on_executor(OTHER_SLOT, "RUNNING");
    rig.ok(&[
        "bind-attempt",
        &elsewhere,
        "--bead",
        BEAD,
        "--fence",
        &older_fence,
    ]);
    rig.ok(&[
        "event",
        "bead",
        BEAD,
        "--expect",
        "WORKING",
        "--version",
        bead_row(&rig)["version"].as_str().unwrap(),
        "--actor",
        "dwarf-x",
        "--kind",
        "\"Release\"",
    ]);
    let current = rig.ok(&[
        "reserve-attempt",
        "--rune",
        "builder",
        "--worker",
        "local",
        "--slot",
        SLOT,
        "--succeeds",
        &old,
    ])["attempt_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(claim(&rig, &current), older_fence);
    let before = rig.show(&old);
    assert_eq!(before["state"], "SUPERSEDED", "{before}");

    slain(&slay_bead(&rig, &["--keep-work"]));

    held_open(&rig, &current, "CANCELLING");
    let after = rig.show(&old);
    assert_eq!(after["state"], before["state"], "{after}");
    assert_eq!(after["holds_slot"], before["holds_slot"], "{after}");
    held_open(&rig, &elsewhere, "RUNNING");
}

#[test_id(tkxujih)]
#[test]
fn a_bound_attempt_with_no_executor_and_no_unit_is_cancelled_and_frees_its_slot() {
    let rig = rig();
    filed(&rig);
    let id = rig.reserve(SLOT);
    rig.ok(&["start-attempt", &id]);
    rig.ok(&["run-attempt", &id]);
    claim(&rig, &id);

    slain(&slay_bead(&rig, &["--keep-work"]));
    held_open(&rig, &id, "CANCELLING");

    rig.pass();
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "CANCELLED", "{shown}");
    assert_eq!(shown["outcome"], "its unit is gone", "{shown}");
    assert_eq!(shown["holds_slot"], false, "{shown}");
}

#[test_id(tjahjh2)]
#[test]
fn a_claim_that_binds_no_attempt_is_slain_as_before_and_another_beads_attempt_runs_on() {
    let rig = rig();
    filed(&rig);
    rig.ok(&["create-bead", "sp-y", "--repo", "spira", "--ready"]);
    let other = rig.on_executor(SLOT, "RUNNING");
    rig.ok(&["bind-attempt", &other, "--bead", "sp-y", "--fence", "5.0"]);
    rig.ok(&[
        "event",
        "bead",
        BEAD,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "dwarf-x",
        "--kind",
        r#"{"Claim":{"holder":"dwarf-x@1.2","lease_until":4102444800,"persona":"builder"}}"#,
    ]);
    let before = rig.show(&other);

    let r = slay_bead(&rig, &["--keep-work"]);
    slain(&r);
    assert!(
        r.out.iter().any(|l| l.contains("attempt: none bound")),
        "{:?}",
        r.out
    );
    assert_eq!(bead_row(&rig)["state"], "READY");
    assert_eq!(rig.show(&other), before);
    held_open(&rig, &other, "RUNNING");
}

#[test_id(t4rntvh)]
#[test]
fn a_dwarf_that_gives_its_own_claim_back_when_stopped_finds_the_cancel_already_recorded() {
    let rig = rig();
    let id = working_on_executor(&rig);
    let dwarf = Releasing {
        rig: &rig,
        attempt: &id,
    };
    slain(&slay_with_dwarf(&rig, &dwarf, &["--keep-work"]));
    assert_eq!(bead_row(&rig)["state"], "READY");
    held_open(&rig, &id, "CANCELLING");
}
