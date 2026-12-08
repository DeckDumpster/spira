//! `testenv session-reap (--bead <id> | --unit <name>)`: remove every container this tool
//! started for one builder session, as recorded in `spira_config::session_containers`.
//! Prints one `removed <name>` or `failed <name>` line per container; exits 1 if any failed.

use std::path::Path;

use spira_config::session_containers::{self as record, Reaped, Who};

use crate::runtime::ContainerRuntime;

pub fn reap(rt: &dyn ContainerRuntime, run: &Path, who: Who) -> Vec<Reaped> {
    record::owned(run, who)
        .into_iter()
        .map(|name| {
            rt.purge(&name);
            if rt.exists(&name) {
                Reaped::Failed(name)
            } else {
                record::release(run, &name);
                Reaped::Removed(name)
            }
        })
        .collect()
}

pub fn parse(args: &[String]) -> Result<Who<'_>, String> {
    match args {
        [flag, v] if flag == "--bead" && !v.is_empty() => Ok(Who::Bead(v)),
        [flag, v] if flag == "--unit" && !v.is_empty() => Ok(Who::Unit(v)),
        _ => Err("usage: testenv session-reap (--bead <id> | --unit <name>)".into()),
    }
}

pub fn main(args: &[String], run: &Path, rt: &dyn ContainerRuntime) -> i32 {
    let who = match parse(args) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let reaped = reap(rt, run, who);
    for r in &reaped {
        println!("{}", r.render());
    }
    i32::from(reaped.iter().any(|r| matches!(r, Reaped::Failed(_))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::fake::FakeRuntime;
    use spira_config::session_containers::Owner;

    fn run_dir(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(tag)
    }

    fn started(rt: &FakeRuntime, run: &Path, bead: &str, names: &[&str]) {
        for n in names {
            rt.containers.lock().unwrap().push((*n).into());
            record::register(
                run,
                &Owner {
                    bead: bead.into(),
                    unit: format!("unit-{bead}"),
                },
                n,
            )
            .unwrap();
        }
    }

    #[test_id(ts5ft1y)]
    #[test]
    fn a_sessions_containers_go_and_no_one_elses_do() {
        let dir = run_dir("scope");
        let run = dir.path();
        let rt = FakeRuntime::default();
        started(
            &rt,
            run,
            "sp-a",
            &["testenv-foreign-k-1-0-unit", "spira-batch-aa"],
        );
        started(&rt, run, "sp-live", &["spira-batch-bb"]);
        for ownerless in ["spira-batch-gate", "spira-warm-0-1-1"] {
            rt.containers.lock().unwrap().push(ownerless.into());
        }
        let got = reap(&rt, run, Who::Bead("sp-a"));
        assert_eq!(
            got,
            [
                Reaped::Removed("spira-batch-aa".into()),
                Reaped::Removed("testenv-foreign-k-1-0-unit".into())
            ]
        );
        assert_eq!(
            *rt.containers.lock().unwrap(),
            ["spira-batch-bb", "spira-batch-gate", "spira-warm-0-1-1"]
        );
        assert!(record::owned(run, Who::Bead("sp-a")).is_empty());
        assert_eq!(record::owned(run, Who::Bead("sp-live")), ["spira-batch-bb"]);
    }

    #[test_id(tp151y3)]
    #[test]
    fn a_unit_that_ended_on_its_own_is_reaped_by_its_name_alone() {
        let dir = run_dir("unit");
        let run = dir.path();
        let rt = FakeRuntime::default();
        started(
            &rt,
            run,
            "sp-a",
            &["testenv-foreign-k-1-0-unit", "spira-batch-aa"],
        );
        started(&rt, run, "sp-live", &["spira-batch-bb"]);
        let got = reap(&rt, run, Who::Unit("unit-sp-a"));
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(*rt.containers.lock().unwrap(), ["spira-batch-bb"]);
    }

    #[test_id(t62qpiz)]
    #[test]
    fn a_container_that_survives_its_removal_is_failed_and_stays_recorded() {
        struct Stubborn(FakeRuntime);
        impl ContainerRuntime for Stubborn {
            fn run_once(&self, r: &crate::runtime::RunRequest) -> crate::runtime::ExecOutcome {
                self.0.run_once(r)
            }
            fn exec(&self, r: &crate::runtime::ExecRequest) -> crate::runtime::ExecOutcome {
                self.0.exec(r)
            }
            fn inspect(&self, n: &str, f: &str) -> Option<String> {
                self.0.inspect(n, f)
            }
            fn exists(&self, n: &str) -> bool {
                self.0.exists(n)
            }
            fn names_with_prefix(&self, p: &str) -> Vec<String> {
                self.0.names_with_prefix(p)
            }
            fn purge(&self, _: &str) {}
            fn rename(&self, a: &str, b: &str) -> bool {
                self.0.rename(a, b)
            }
            fn testenv_detached(&self, a: &[String]) {
                self.0.testenv_detached(a)
            }
            fn testenv(
                &self,
                a: &[String],
                d: Option<std::time::Instant>,
            ) -> crate::runtime::ExecOutcome {
                self.0.testenv(a, d)
            }
            fn copy_out(
                &self,
                n: &str,
                f: &str,
                t: &Path,
                d: Option<std::time::Instant>,
            ) -> Result<(), String> {
                self.0.copy_out(n, f, t, d)
            }
        }
        let dir = run_dir("stuck");
        let run = dir.path();
        let rt = Stubborn(FakeRuntime::default());
        started(&rt.0, run, "sp-a", &["spira-batch-aa"]);
        assert_eq!(
            reap(&rt, run, Who::Bead("sp-a")),
            [Reaped::Failed("spira-batch-aa".into())]
        );
        assert_eq!(record::owned(run, Who::Bead("sp-a")), ["spira-batch-aa"]);
    }

    #[test_id(t4x961z)]
    #[test]
    fn the_command_names_exactly_one_session() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(parse(&a(&["--bead", "sp-a"])), Ok(Who::Bead("sp-a")));
        assert_eq!(parse(&a(&["--unit", "u"])), Ok(Who::Unit("u")));
        for bad in [
            &[][..],
            &["--bead"],
            &["--bead", ""],
            &["--bead", "a", "--unit", "b"],
            &["sp-a"],
        ] {
            assert!(parse(&a(bad)).is_err(), "{bad:?}");
        }
    }
}
