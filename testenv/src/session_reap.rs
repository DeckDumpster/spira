//! `testenv session-reap (--bead <id> | --unit <name>) [--ending [<holder>]]`: remove every
//! container of one builder session, those `testenv` recorded in
//! `spira_config::session_containers` and those that only name the session's worktree.
//! `--ending` marks the session's own end, naming its holder; `--unit` is always one.
//! Prints `removed`, `failed` or `left` per container; exits 1 when the reap fell short.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use spira_config::session_containers::{self as record, Owner, Reaped, Who};

use crate::runtime::ContainerRuntime;
use crate::whose::{self, Container, Liveness, Naming};

pub struct Reap<'a> {
    pub rt: &'a dyn ContainerRuntime,
    pub run: &'a Path,
    pub live: &'a dyn Liveness,
}

/// What this reap is for: the beads whose session it takes, and whether that session is ending.
struct Session<'a> {
    who: Who<'a>,
    beads: BTreeSet<String>,
    ending: Option<&'a str>,
}

/// The beads the dwarf unit `unit` was started on, by the start records its pidfiles left.
fn started_on(run: &Path, unit: &str) -> BTreeSet<String> {
    let Ok(rd) = std::fs::read_dir(run) else {
        return BTreeSet::new();
    };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "start"))
        .filter_map(|p| std::fs::read(p).ok())
        .filter_map(|b| serde_json::from_slice::<unit_model::fleet::StartRecord>(&b).ok())
        .filter(|r| !unit.is_empty() && r.unit == unit)
        .filter_map(|r| r.bead)
        .collect()
}

enum Judged {
    Remove,
    Left(String),
    Unknown(String),
}

impl Reap<'_> {
    /// Why `bead`'s live session, gate run or round keeps a container that names it.
    fn kept_by(&self, bead: &str) -> Option<Judged> {
        match self.live.session(bead, None) {
            Err(e) => return Some(untold(bead, &e)),
            Ok(Some(_)) => return Some(Judged::Left(format!("{bead} has a live session"))),
            Ok(None) => {}
        }
        self.kept_by_run(bead)
    }

    fn kept_by_run(&self, bead: &str) -> Option<Judged> {
        match self.live.run_live(bead) {
            Err(e) => Some(untold(bead, &e)),
            Ok(true) => Some(Judged::Left(format!("{bead} has a live gate run or round"))),
            Ok(false) => None,
        }
    }

    fn judge(
        &self,
        s: &Session,
        c: &Container,
        named: &[Naming],
        owner: Option<&Owner>,
        mine: bool,
    ) -> Judged {
        if !mine && whose::made_by_harness(&c.name) {
            return Judged::Left("it is the harness's own".into());
        }
        let others: BTreeSet<&str> = named
            .iter()
            .map(|n| n.bead.as_str())
            .chain(owner.map(|o| o.bead.as_str()))
            .filter(|b| !s.beads.contains(*b))
            .collect();
        if let Some(kept) = others.into_iter().find_map(|b| self.kept_by(b)) {
            return kept;
        }
        let ours = named
            .iter()
            .map(|n| &n.bead)
            .chain(owner.map(|o| &o.bead))
            .find(|b| s.beads.contains(*b));
        let Some(bead) = ours else {
            return Judged::Remove;
        };
        let gates_own = named
            .iter()
            .any(|n| n.gate_tree && s.beads.contains(&n.bead))
            || (c.testenv_made && owner.is_none());
        if gates_own {
            if let Some(kept) = self.kept_by_run(bead) {
                return kept;
            }
        }
        // A unit starts one session, so what it recorded is that session's.
        if mine && matches!(s.who, Who::Unit(_)) {
            return Judged::Remove;
        }
        let live = match self.live.session(bead, s.ending) {
            Err(e) => return untold(bead, &e),
            Ok(None) => return Judged::Remove,
            Ok(Some(live)) => live,
        };
        if live.manual {
            return Judged::Left(format!("{bead} is under a manual hold"));
        }
        if s.ending.is_none() {
            return Judged::Left(format!("{bead} has a live session"));
        }
        match (live.since, c.created) {
            (Some(began), Some(made)) if made >= began => {
                Judged::Left(format!("it belongs to the later session of {bead}"))
            }
            (Some(_), Some(_)) => Judged::Remove,
            _ => Judged::Unknown(format!(
                "whether it was created before the live session of {bead} began"
            )),
        }
    }

    fn remove(&self, name: &str) -> Reaped {
        self.rt.purge(name);
        if self.rt.exists(name) {
            Reaped::Failed(name.into())
        } else {
            record::release(self.run, name);
            Reaped::Removed(name.into())
        }
    }

    /// Judges `name` as it stands now and takes it if it is the session's. `None`: not ours.
    fn one(
        &self,
        s: &Session,
        name: &str,
        records: &BTreeMap<String, Owner>,
        markers: &[String],
    ) -> Option<Reaped> {
        let owner = records.get(name);
        let mine = owner.is_some_and(|o| match s.who {
            Who::Bead(b) => o.bead == b,
            Who::Unit(u) => !u.is_empty() && o.unit == u,
        });
        let bare = || Container {
            name: name.into(),
            ..Default::default()
        };
        let c = match self.rt.inspect_container(name) {
            Ok(Some(c)) => c,
            Ok(None) if mine => return Some(self.remove(name)),
            Ok(None) => return None,
            Err(_) if mine => bare(),
            Err(e) => {
                return Some(Reaped::Unknown {
                    name: name.into(),
                    reason: format!("it could not be inspected: {e}"),
                })
            }
        };
        let named = whose::named_under(&c.text, markers);
        if !mine && !named.iter().any(|n| s.beads.contains(&n.bead)) {
            return None;
        }
        Some(match self.judge(s, &c, &named, owner, mine) {
            Judged::Remove => self.remove(name),
            Judged::Left(reason) => Reaped::Left {
                name: name.into(),
                reason,
            },
            Judged::Unknown(reason) => Reaped::Unknown {
                name: name.into(),
                reason,
            },
        })
    }

    pub fn reap(&self, who: Who, ending: Option<&str>) -> Vec<Reaped> {
        let records = record::all(self.run);
        let recorded = record::owned(self.run, who);
        let (beads, ending) = match who {
            Who::Bead(b) => (BTreeSet::from([b.to_string()]), ending),
            Who::Unit(u) => {
                let mut beads = started_on(self.run, u);
                beads.extend(
                    recorded
                        .iter()
                        .filter_map(|n| records.get(n))
                        .map(|o| o.bead.clone()),
                );
                (beads, Some(ending.unwrap_or_default()))
            }
        };
        let session = Session { who, beads, ending };
        let mut out = Vec::new();
        let mut names: BTreeSet<String> = recorded.into_iter().collect();
        match self.rt.list_containers() {
            Ok(listed) => names.extend(listed),
            Err(e) => out.push(Reaped::Unlisted(e)),
        }
        let markers = whose::worktree_markers(self.run);
        out.extend(
            names
                .iter()
                .filter_map(|n| self.one(&session, n, &records, &markers)),
        );
        out
    }
}

fn untold(bead: &str, why: &str) -> Judged {
    Judged::Unknown(format!("whether {bead} is live: {why}"))
}

pub fn parse(args: &[String]) -> Result<Who<'_>, String> {
    match args {
        [flag, v] if flag == "--bead" && !v.is_empty() => Ok(Who::Bead(v)),
        [flag, v] if flag == "--unit" && !v.is_empty() => Ok(Who::Unit(v)),
        _ => Err(
            "usage: testenv session-reap (--bead <id> | --unit <name>) [--ending [<holder>]]"
                .into(),
        ),
    }
}

/// `args` without a trailing `--ending [<holder>]`, and the holder it named.
fn ending_of(args: &[String]) -> (&[String], Option<&str>) {
    match args.iter().position(|a| a == "--ending") {
        Some(at) if args.len() <= at + 2 => (
            &args[..at],
            Some(args.get(at + 1).map_or("", String::as_str)),
        ),
        _ => (args, None),
    }
}

pub fn main(args: &[String], run: &Path, rt: &dyn ContainerRuntime, live: &dyn Liveness) -> i32 {
    let (args, ending) = ending_of(args);
    let who = match parse(args) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let reaped = Reap { rt, run, live }.reap(who, ending);
    for r in &reaped {
        println!("{}", r.render());
    }
    i32::from(reaped.iter().any(Reaped::failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::scripted::{Ctr, Scripted};
    use crate::docker::Docker;
    use crate::fixture::fake::FakeRuntime;
    use crate::whose::fake::Host;
    use crate::whose::Live;
    use std::sync::Arc;

    fn reap(rt: &dyn ContainerRuntime, run: &Path, who: Who) -> Vec<Reaped> {
        Reap {
            rt,
            run,
            live: &Host::default(),
        }
        .reap(who, None)
    }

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

    /// A stand-in backend a scenario fills and reads back.
    trait Stand {
        fn rt(&self) -> &dyn ContainerRuntime;
        fn add(&self, name: &str, spec: serde_json::Value);
        fn names(&self) -> Vec<String>;
        fn stick(&self, name: &str);
        fn fail_listing(&self);
    }

    impl Stand for FakeRuntime {
        fn rt(&self) -> &dyn ContainerRuntime {
            self
        }
        fn add(&self, name: &str, spec: serde_json::Value) {
            self.containers.lock().unwrap().push(name.into());
            self.described.lock().unwrap().insert(name.into(), spec);
        }
        fn names(&self) -> Vec<String> {
            self.containers.lock().unwrap().clone()
        }
        fn stick(&self, name: &str) {
            self.stuck.lock().unwrap().push(name.into());
        }
        fn fail_listing(&self) {
            *self.listing_fails.lock().unwrap() = Some("no podman answered".into());
        }
    }

    struct OnDocker {
        daemon: Arc<Scripted>,
        docker: Docker,
    }

    impl Stand for OnDocker {
        fn rt(&self) -> &dyn ContainerRuntime {
            &self.docker
        }
        fn add(&self, name: &str, spec: serde_json::Value) {
            self.daemon.with(|d| {
                d.containers.push(Ctr {
                    name: name.into(),
                    owner: String::new(),
                    image_id: "x".into(),
                    exit: 0,
                });
                d.described.insert(name.into(), spec);
            });
        }
        fn names(&self) -> Vec<String> {
            self.daemon.container_names()
        }
        fn stick(&self, name: &str) {
            self.daemon.with(|d| d.stuck.push(name.into()));
        }
        fn fail_listing(&self) {
            self.daemon.with(|d| d.down = Some(1));
        }
    }

    fn each_backend(scenario: impl Fn(&dyn Stand, &Path)) {
        let daemon = Scripted::new();
        let docker = OnDocker {
            docker: Docker::with_cli(daemon.clone()),
            daemon,
        };
        for stand in [&FakeRuntime::default() as &dyn Stand, &docker] {
            let dir = run_dir("backends");
            scenario(stand, dir.path());
        }
    }

    const BEGAN: i64 = 1_800_000_000;
    const BEFORE: &str = "2027-01-15T07:00:00.5Z";
    const AFTER: &str = "2027-01-15T09:00:00.5+00:00";

    /// A container as inspect describes it, mounting each of `trees` under the worktree root.
    fn mounting(run: &Path, name: &str, trees: &[&str], made: &str) -> serde_json::Value {
        let mounts: Vec<serde_json::Value> = trees
            .iter()
            .map(|t| serde_json::json!({"Source": run.join("worktree").join(t)}))
            .collect();
        serde_json::json!({"Name": name, "Created": made, "Mounts": mounts, "Config": {"Labels": {}}})
    }

    fn hand(stand: &dyn Stand, run: &Path, name: &str, trees: &[&str]) {
        stand.add(name, mounting(run, name, trees, BEFORE));
    }

    fn testenv_made(stand: &dyn Stand, run: &Path, name: &str, tree: &str) {
        let mut spec = mounting(run, name, &[tree], BEFORE);
        spec["Config"]["Labels"] = serde_json::json!({"spira.testenv.owner": name});
        stand.add(name, spec);
    }

    fn live(since: i64) -> Live {
        Live {
            since: Some(since),
            manual: false,
        }
    }

    fn reaped(
        stand: &dyn Stand,
        run: &Path,
        host: &Host,
        who: Who,
        ending: Option<&str>,
    ) -> Vec<Reaped> {
        Reap {
            rt: stand.rt(),
            run,
            live: host,
        }
        .reap(who, ending)
    }

    fn removed(name: &str) -> Reaped {
        Reaped::Removed(name.into())
    }

    const GATE: &str = ".gate.spira.spira-sp-a";

    #[test_id(tvjsxga)]
    #[test]
    fn a_container_started_by_hand_goes_by_bead_and_by_unit_with_nothing_recorded() {
        each_backend(|stand, run| {
            hand(stand, run, "by-hand", &["sp-a"]);
            let out = reaped(stand, run, &Host::default(), Who::Bead("sp-a"), None);
            assert_eq!(out, [removed("by-hand")]);
            assert!(stand.names().is_empty());

            hand(stand, run, "by-hand", &["sp-a"]);
            std::fs::write(
                run.join("dwarf-builder-sp-a.start"),
                serde_json::json!({"rune": "builder", "unit": "u-a", "bead": "sp-a", "direction": null})
                    .to_string(),
            )
            .unwrap();
            let out = reaped(stand, run, &Host::default(), Who::Unit("u-a"), None);
            assert_eq!(out, [removed("by-hand")]);
            assert!(stand.names().is_empty());
        });
    }

    #[test_id(tmopl8v)]
    #[test]
    fn a_live_gate_or_round_of_the_same_bead_spares_its_own_containers_and_not_the_sessions() {
        each_backend(|stand, run| {
            hand(stand, run, "by-hand", &["sp-a"]);
            hand(stand, run, "gates", &[GATE]);
            testenv_made(stand, run, "in-place", "sp-a");
            let mut host = Host::default();
            host.runs.insert("sp-a".into());
            host.sessions.insert("sp-a".into(), live(BEGAN));
            host.holders.insert("sp-a".into(), "me".into());
            let out = reaped(stand, run, &host, Who::Bead("sp-a"), Some("me"));
            assert!(out.contains(&removed("by-hand")), "{out:?}");
            assert!(!out.iter().any(Reaped::failed), "{out:?}");
            assert_eq!(stand.names(), ["gates", "in-place"]);
        });
    }

    #[test_id(tejcdfl)]
    #[test]
    fn with_no_gate_or_round_live_a_gates_own_container_goes_too() {
        each_backend(|stand, run| {
            hand(stand, run, "gates", &[GATE]);
            testenv_made(stand, run, "in-place", "sp-a");
            let out = reaped(stand, run, &Host::default(), Who::Bead("sp-a"), Some("me"));
            assert_eq!(out, [removed("gates"), removed("in-place")]);
        });
    }

    #[test_id(t1a8sfw)]
    #[test]
    fn what_belongs_to_another_session_another_bead_or_the_harness_survives_the_reap() {
        each_backend(|stand, run| {
            hand(stand, run, "by-hand", &["sp-a"]);
            hand(stand, run, "shared", &["sp-a", "sp-b"]);
            stand.add("later", mounting(run, "later", &["sp-a"], AFTER));
            hand(stand, run, "child", &["sp-a.1"]);
            let label =
                serde_json::json!({"Name": "label", "Config": {"Labels": {"bead": "sp-a"}}});
            stand.add("label", label);
            hand(stand, run, "spira-testenv", &["sp-a"]);
            hand(stand, run, "spira-warm-0-1-1", &["sp-a"]);
            let mut host = Host::default();
            host.sessions.insert("sp-a".into(), live(BEGAN));
            host.sessions.insert("sp-b".into(), live(BEGAN));
            let out = reaped(stand, run, &host, Who::Bead("sp-a"), Some("me"));
            assert!(out.contains(&removed("by-hand")), "{out:?}");
            assert!(!out.iter().any(Reaped::failed), "{out:?}");
            assert_eq!(
                stand.names(),
                [
                    "shared",
                    "later",
                    "child",
                    "label",
                    "spira-testenv",
                    "spira-warm-0-1-1"
                ]
            );
            let left: Vec<&str> = out
                .iter()
                .filter_map(|r| match r {
                    Reaped::Left { name, .. } => Some(name.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                left,
                ["later", "shared", "spira-testenv", "spira-warm-0-1-1"]
            );
        });
    }

    #[test_id(tw9sq9i)]
    #[test]
    fn outside_a_sessions_end_a_live_session_keeps_every_container_it_has() {
        each_backend(|stand, run| {
            hand(stand, run, "by-hand", &["sp-a"]);
            hand(stand, run, "recorded", &["sp-a"]);
            record::register(
                run,
                &Owner {
                    bead: "sp-a".into(),
                    unit: "u".into(),
                },
                "recorded",
            )
            .unwrap();
            let mut host = Host::default();
            host.sessions.insert("sp-a".into(), live(BEGAN));
            let out = reaped(stand, run, &host, Who::Bead("sp-a"), None);
            assert!(
                out.iter().all(|r| matches!(r, Reaped::Left { .. })) && out.len() == 2,
                "{out:?}"
            );
            assert_eq!(stand.names(), ["by-hand", "recorded"]);
        });
    }

    #[test_id(thrx4iy)]
    #[test]
    fn an_untold_owner_a_container_that_stays_and_a_listing_that_fails_each_exit_1_and_are_said() {
        let run_main = |stand: &dyn Stand, run: &Path, host: &Host| {
            main(&["--bead".into(), "sp-a".into()], run, stand.rt(), host)
        };
        each_backend(|stand, run| {
            hand(stand, run, "shared", &["sp-a", "sp-b"]);
            let mut host = Host::default();
            host.silent.insert("sp-b".into());
            let out = reaped(stand, run, &host, Who::Bead("sp-a"), None);
            assert!(
                matches!(&out[..], [Reaped::Unknown { name, reason }] if name == "shared" && reason.contains("sp-b")),
                "{out:?}"
            );
            assert_eq!(run_main(stand, run, &host), 1);
            assert_eq!(stand.names(), ["shared"]);
        });
        each_backend(|stand, run| {
            hand(stand, run, "stays", &["sp-a"]);
            stand.stick("stays");
            let host = Host::default();
            let out = reaped(stand, run, &host, Who::Bead("sp-a"), None);
            assert_eq!(out, [Reaped::Failed("stays".into())]);
            assert_eq!(run_main(stand, run, &host), 1);
        });
        each_backend(|stand, run| {
            stand.fail_listing();
            let host = Host::default();
            let out = reaped(stand, run, &host, Who::Bead("sp-a"), None);
            assert!(
                matches!(&out[..], [Reaped::Unlisted(e)] if !e.is_empty()),
                "{out:?}"
            );
            assert_eq!(run_main(stand, run, &host), 1);
        });
    }

    #[test_id(tzu1ooc)]
    #[test]
    fn the_ending_flag_is_taken_off_before_the_session_is_read() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (args, ending) = (a(&["--bead", "sp-a", "--ending", "h@1.2"]), Some("h@1.2"));
        assert_eq!(ending_of(&args), (&args[..2], ending));
        let bare = a(&["--bead", "sp-a", "--ending"]);
        assert_eq!(ending_of(&bare), (&bare[..2], Some("")));
        let without = a(&["--bead", "sp-a"]);
        assert_eq!(ending_of(&without), (&without[..], None));
    }
}
