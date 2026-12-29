//! The run ceiling: a testenv run is admitted only while the host has CPU for it, measured as
//! the host's cores over the cargo jobs one run uses (`SPIRA_TESTENV_MAX_RUNS` overrides). A run
//! past the ceiling waits for a slot and is never refused for load.

use spira_config::admission::{self as adm, Guard, Pool, Request, Seams};
use std::path::Path;

/// The slot this run holds until it ends.
pub struct Slot(pub Guard);

/// The wait outran the run's `--deadline` before a slot came free.
#[derive(Debug, PartialEq, Eq)]
pub struct DeadlineWaiting {
    pub waited: u64,
}

impl DeadlineWaiting {
    pub fn line(&self) -> String {
        format!("testenv: no CPU slot after {}s — the deadline passed while waiting for the run slot; nothing was tested", self.waited)
    }
}

/// The run pool's request for the process `holder_pid`.
pub fn request<'a>(run: &'a Path, holder_pid: u32, who: &'a str) -> Request<'a> {
    Request {
        run,
        pool: Pool::Run,
        holder_pid,
        who,
        inherit: None,
        weight: 1,
        bound_secs: crate::cap::remaining(),
    }
}

/// Blocks until a slot is free, saying the wait on `say`, or until `out_of_time`.
pub fn take(
    q: &Request,
    seams: &Seams,
    out_of_time: &dyn Fn() -> bool,
    say: &mut dyn FnMut(&str),
) -> Result<Slot, DeadlineWaiting> {
    let started = adm::now_epoch();
    adm::acquire_unless(q, seams, say, out_of_time)
        .map(Slot)
        .ok_or_else(|| DeadlineWaiting {
            waited: adm::now_epoch().saturating_sub(started),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_config::admission::Procs;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    #[test_id(t5ilr7c)]
    #[test]
    fn the_run_slot_request_carries_the_cap_armed_on_this_thread() {
        let run = Path::new("run");
        assert_eq!(request(run, 1, "x").bound_secs, None);
        let armed = crate::cap::arm(crate::cap::Cap {
            secs: 600,
            source: "test",
        });
        assert!(matches!(request(run, 1, "x").bound_secs, Some(s) if (599..=600).contains(&s)));
        let held = crate::cap::hold();
        assert!(matches!(request(run, 1, "x").bound_secs, Some(s) if (599..=600).contains(&s)));
        drop(held);
        armed.finish();
    }

    struct Procs1;
    impl Procs for Procs1 {
        fn start_of(&self, pid: u32) -> Option<u64> {
            Some(pid as u64)
        }
        fn ppid_of(&self, _pid: u32) -> Option<u32> {
            None
        }
    }

    fn take_as(
        run: &Path,
        pid: u32,
        who: &str,
        sleep: &dyn Fn(Duration),
        out_of_time: &dyn Fn() -> bool,
        say: &mut dyn FnMut(&str),
    ) -> Result<Slot, DeadlineWaiting> {
        let size_of = || 1;
        take(
            &request(run, pid, who),
            &Seams {
                size_of: &size_of,
                procs: &Procs1,
                sleep,
            },
            out_of_time,
            say,
        )
    }

    fn dir() -> testkit::TempDir {
        testkit::TempDir::new("testenv-runslot")
    }

    #[test_id(t7mljy9)]
    #[test]
    fn with_the_ceiling_at_one_a_second_run_reports_waiting_and_proceeds_when_the_first_releases() {
        let d = dir();
        let Ok(slot) = take_as(&d, 101, "sp-a", &|_| {}, &|| false, &mut |_| {}) else {
            panic!("free slot")
        };
        let first = RefCell::new(Some(slot));
        let said = RefCell::new(Vec::new());
        let sleeps = Cell::new(0);
        let sleep = |_: Duration| {
            sleeps.set(sleeps.get() + 1);
            first.borrow_mut().take();
        };
        let second = take_as(&d, 202, "sp-b", &sleep, &|| false, &mut |l: &str| {
            said.borrow_mut().push(l.to_string())
        });
        assert!(second.is_ok());
        assert_eq!(
            sleeps.get(),
            1,
            "it waited exactly until the first released"
        );
        assert_eq!(
            said.borrow().first().map(String::as_str),
            Some("testenv: waiting for a CPU slot (1 running)")
        );
    }

    #[test_id(t69eg7c)]
    #[test]
    fn the_unit_script_refuses_by_name_when_it_is_handed_no_jobs() {
        let tree = testkit::TempDir::new("testenv-unit-script-jobs");
        let script = tree.path().join("spira/unit-tests.sh");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::create_dir_all(tree.path().join("target")).unwrap();
        let home = spira_config::resolve::locate_home_for_process().unwrap();
        std::fs::copy(home.join("unit-tests.sh"), &script).unwrap();
        std::fs::write(tree.path().join("target/unit-tests.crates"), "c\n").unwrap();
        let out = std::process::Command::new("bash")
            .arg(&script)
            .env_clear()
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(
            said.contains("CARGO_BUILD_JOBS was not handed over"),
            "{said}"
        );
    }

    #[test_id(t4f4otp)]
    #[test]
    fn a_wait_past_the_deadline_is_a_fault_naming_the_slot() {
        let d = dir();
        let Ok(_held) = take_as(&d, 101, "sp-a", &|_| {}, &|| false, &mut |_| {}) else {
            panic!("free slot")
        };
        let out_of_time = Cell::new(false);
        let sleep = |_: Duration| out_of_time.set(true);
        let r = take_as(&d, 202, "sp-b", &sleep, &|| out_of_time.get(), &mut |_| {});
        let e = r.err().expect("the wait outran the deadline");
        assert!(
            e.line().contains("CPU slot") && e.line().contains("deadline"),
            "{}",
            e.line()
        );
    }
}
