//! The steps the host rows take, run as the reconciler ran them: each program bounded, a sequence
//! run whole whether or not an earlier step succeeded. A step asked for while the world is halted
//! or the remedies lane is stopped is refused, as the reconciler refused it.

use std::collections::BTreeMap;
use std::time::Duration;

use deciders::host_wire::{self as wire, UnitStep};

use spira_config::container_backend::{Backend, Cleanup, CLEANUP_KEY, THROWAWAY_LABEL};

use crate::freed::{self, Freed};
use crate::keep;
use crate::read::{self, Client, Failed, Host};

/// Kept back from the step's time: an answer later than the deadline is lost, errors and all.
const ANSWER_MARGIN_MS: u64 = 2_000;

/// The time one disk prune has, shared by its commands in the order they run.
pub struct Budget<'a> {
    host: &'a dyn Host,
    by_ms: u64,
}

impl<'a> Budget<'a> {
    fn of(host: &'a dyn Host, deadline_ms: u64) -> Self {
        let time = deadline_ms.saturating_sub(ANSWER_MARGIN_MS);
        Budget {
            host,
            by_ms: host.clock().now_ms().saturating_add(time),
        }
    }

    fn left(&self) -> Duration {
        Duration::from_millis(self.by_ms.saturating_sub(self.host.clock().now_ms()))
    }

    /// What the command printed, cut off when the prune's time runs out; the error names it.
    pub fn output(&self, program: &str, args: &[&str], scrub: &[&str]) -> Result<String, String> {
        self.within(self.left(), program, args, scrub)
    }

    fn within(
        &self,
        bound: Duration,
        program: &str,
        args: &[&str],
        scrub: &[&str],
    ) -> Result<String, String> {
        let command = || format!("{program} {}", args.join(" ")).trim().to_string();
        if bound.is_zero() {
            return Err(format!(
                "{} was not run: the prune's time ran out",
                command()
            ));
        }
        self.host
            .output(program, args, scrub, bound)
            .map_err(|why| match why {
                Failed::Cut { ms } => format!("{} was cut off after {ms} ms", command()),
                Failed::GivenUp { secs } => format!("{} was ended after {secs} s", command()),
                Failed::Said(why) => why,
            })
    }
}

/// One program a step runs, with the environment variables removed from its call.
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
    pub scrub: &'static [&'static str],
    /// The client whose offline images are kept before this command may run.
    pub keeping: Option<Client>,
}

/// What a step runs, in order, why it cannot run the part that needs the container backend, and
/// what it says of the part it leaves to others.
pub struct Plan {
    pub cmds: Vec<Cmd>,
    pub refused: Option<String>,
    pub left: Option<String>,
}

/// The programs and arguments `step` runs, in order. `cleanup` is asked only by the disk prune,
/// and `backend` only by a step that runs a container client.
pub fn argv(
    seams: &reconciler::Seams,
    cleanup: &dyn Fn() -> Result<Cleanup, String>,
    backend: &dyn Fn() -> Result<Backend, String>,
    step: &str,
    input: &str,
) -> Result<Plan, String> {
    let words = |w: &[&str]| w.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    let unit = || -> Result<UnitStep, String> {
        let u: UnitStep = serde_json::from_str(input).map_err(|e| format!("{step} input: {e}"))?;
        if u.unit.is_empty() || u.unit.starts_with('-') {
            return Err(format!("{step}: {:?} is not a unit name", u.unit));
        }
        Ok(u)
    };
    let plain = |program: &String, args: Vec<String>| Cmd {
        program: program.clone(),
        args,
        scrub: &[],
        keeping: None,
    };
    let systemctl = |args: Vec<String>| vec![plain(&seams.systemctl, args)];
    let mut refused = None;
    let mut left = None;
    let cmds = match step {
        wire::UNIT_START => systemctl(words(&["--user", "start", &unit()?.unit])),
        wire::UNIT_ENABLE => {
            let u = unit()?;
            let mut args = words(&["--user", "enable"]);
            if u.now {
                args.push("--now".into());
            }
            args.push(u.unit);
            systemctl(args)
        }
        wire::STORE_GC => systemctl(words(&[
            "--user",
            "start",
            "--no-block",
            &seams.store_gc_unit,
        ])),
        wire::DISK_PRUNE => {
            let mut cmds = vec![plain(&seams.target_reap, vec![])];
            match cleanup().and_then(|owner| match owner {
                Cleanup::External => Ok(None),
                Cleanup::Spira => backend().map(Some),
            }) {
                Ok(Some(b)) => {
                    let label = format!("label={THROWAWAY_LABEL}");
                    for verb in ["image", "volume"] {
                        let client = Client::of(b.clone(), seams);
                        let mut tail = vec![verb, "prune", "-f"];
                        if verb == "volume" {
                            tail.extend(["--filter", &label]);
                        }
                        cmds.push(Cmd {
                            program: client.program.clone(),
                            args: client.argv(&tail),
                            scrub: client.scrub(),
                            keeping: (verb == "image").then_some(client),
                        });
                    }
                }
                Ok(None) => {
                    left = Some(format!(
                        "container cleanup belongs to the deployment ({CLEANUP_KEY} = external)"
                    ))
                }
                Err(e) => refused = Some(e),
            }
            cmds
        }
        other => return Err(format!("no step {other:?}")),
    };
    Ok(Plan {
        cmds,
        refused,
        left,
    })
}

/// Runs `step`, which has `deadline_ms` to answer. The disk prune answers what it freed and the store's collection that it cannot
/// say; another step names each program that ran. A failure names every one that failed.
pub fn run(host: &dyn Host, step: &str, input: &str, deadline_ms: u64) -> Result<String, String> {
    if let Some(why) = host.held() {
        return Err(why);
    }
    let cleanup = || Cleanup::parse(&host.cfg(CLEANUP_KEY)?);
    let plan = argv(
        &host.seams()?,
        &cleanup,
        &|| read::declared(host),
        step,
        input,
    )?;
    let mut ran = vec![];
    let mut failed = vec![];
    let prune = step == wire::DISK_PRUNE;
    let mut freed = Freed::default();
    let mut sizes = BTreeMap::new();
    let mut notes = vec![];
    let budget = Budget::of(host, deadline_ms);
    if prune {
        // The pool's service owns its space: a short disk is its cue.
        let bases = spira_config::build_dir::parse_bases(
            &host
                .cfg(spira_config::build_dir::BASE_ENV)
                .unwrap_or_default(),
        );
        match spira_config::build_dir::pool::signal_low_space(&bases) {
            Err(e) => failed.push(format!("cannot signal the build pool: {e}")),
            Ok(()) if !bases.is_empty() => {
                notes.push("what the build pool frees is not counted".to_string())
            }
            Ok(()) => {}
        }
        let podman = plan.cmds.iter().find(|c| {
            c.keeping
                .as_ref()
                .is_some_and(|k| matches!(k.backend, Backend::Podman))
        });
        if let Some(c) = podman {
            // Unlisted sizes cost the amount, never the prune: the listing gets a share only.
            let share = budget.left() / 3;
            let listed = budget.within(share, &c.program, &["system", "df", "-v"], c.scrub);
            sizes = freed::sizes(&listed.unwrap_or_default());
        }
    }
    for Cmd {
        program,
        args,
        scrub,
        keeping,
    } in &plan.cmds
    {
        if let Some(Err(e)) = keeping
            .as_ref()
            .map(|c| keep::offline_images(host, c, &budget))
        {
            failed.push(e);
            continue;
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        ran.push(format!("{program} {}", args.join(" ")).trim().to_string());
        if !prune {
            if let Err(e) = host.run(program, &args, scrub) {
                failed.push(e);
            }
            continue;
        }
        match budget.output(program, &args, scrub) {
            Ok(said) if args.contains(&"prune") => freed.pruned(&said, &sizes),
            Ok(said) => freed.reaped(&said),
            Err(e) => failed.push(e),
        }
    }
    failed.extend(plan.refused);
    notes.extend(plan.left);
    // A failed step never says there was nothing to free: it does not know.
    if prune && (failed.is_empty() || freed.removed_something()) {
        notes.insert(0, freed.said());
    }
    if step == wire::STORE_GC {
        ran = vec!["started the store's collection; amount freed not known".to_string()];
    }
    if !failed.is_empty() {
        failed.extend(notes);
        Err(failed.join(" ; "))
    } else if prune {
        Ok(notes.join(" ; "))
    } else {
        ran.extend(notes);
        Ok(ran.join(" ; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;
    use deciders::host_wire::STEP_DEADLINE_MS as TIME;

    fn ran(step: &str, input: &str) -> Vec<String> {
        let host = Fake::declaring("podman", "");
        run(&host, step, input, TIME).unwrap();
        host.ran()
    }

    #[test_id(tmkzx2c)]
    #[test]
    fn a_unit_is_started_and_enabled_with_now_only_when_asked() {
        assert_eq!(
            ran(wire::UNIT_START, r#"{"unit":"a.service"}"#),
            ["systemctl --user start a.service"]
        );
        assert_eq!(
            ran(wire::UNIT_ENABLE, r#"{"unit":"a.service","now":false}"#),
            ["systemctl --user enable a.service"]
        );
        assert_eq!(
            ran(wire::UNIT_ENABLE, r#"{"unit":"t.timer","now":true}"#),
            ["systemctl --user enable --now t.timer"]
        );
    }

    #[test_id(tpglno0)]
    #[test]
    fn the_prune_runs_every_step_whether_or_not_one_failed() {
        let host = Fake {
            failing: Some("target-reap".into()),
            ..Fake::declaring("podman", "")
        };
        let why = run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#, TIME).unwrap_err();
        assert!(why.contains("target-reap"), "{why}");
        assert_eq!(
            host.ran(),
            [
                "target-reap",
                "podman image prune -f",
                "podman volume prune -f --filter label=spira.throwaway=1"
            ]
        );
    }

    fn pruned(host: &Fake) -> Result<String, String> {
        run(host, wire::DISK_PRUNE, r#"{"path":"var"}"#, TIME)
    }

    fn printing(backend: &str, printed: &[(&str, &str)]) -> Fake {
        let mut host = Fake::declaring(backend, "unix:///run/docker.sock");
        for (command, said) in printed {
            host.prints.insert(command.to_string(), said.to_string());
        }
        host
    }

    const DF: &str = "Images space usage:

REPOSITORY  TAG     IMAGE ID      CREATED  SIZE    SHARED SIZE  UNIQUE SIZE  CONTAINERS
<none>      <none>  0123456789ab  2 days   9GB     7GB          2GB          0

Containers space usage:

CONTAINER ID  IMAGE  COMMAND  LOCAL VOLUMES  SIZE  CREATED  STATUS  NAMES

Local Volumes space usage:

VOLUME NAME  LINKS  SIZE
scratch-a    0      1.5GB
kept         1      40GB
";

    #[test_id(tq1c8vd)]
    #[test]
    fn the_prune_answers_the_size_of_what_it_removed_as_listed_before_it_ran() {
        let host = printing(
            "podman",
            &[
                ("podman system df -v", DF),
                (
                    "podman volume prune -f --filter label=spira.throwaway=1",
                    "scratch-a\n",
                ),
            ],
        );
        assert_eq!(pruned(&host).unwrap(), "freed 1.5GB");
    }

    #[test_id(tw4n0hs)]
    #[test]
    fn a_removed_image_counts_its_own_layers_and_the_amount_is_said_to_be_a_floor() {
        let id = "0123456789ab".repeat(6);
        let host = printing(
            "podman",
            &[("podman system df -v", DF), ("podman image prune -f", &id)],
        );
        assert_eq!(pruned(&host).unwrap(), "freed at least 2.0GB");
    }

    #[test_id(tk9r2me)]
    #[test]
    fn a_removal_whose_size_was_not_listed_is_not_said_to_be_nothing() {
        let host = printing(
            "podman",
            &[(
                "podman volume prune -f --filter label=spira.throwaway=1",
                "late\n",
            )],
        );
        assert_eq!(
            pruned(&host).unwrap(),
            "removed something; amount freed not known"
        );
    }

    #[test_id(tb6x5jq)]
    #[test]
    fn a_prune_that_removed_nothing_says_there_was_nothing_to_free() {
        let host = printing(
            "podman",
            &[(
                "target-reap",
                "target-reap: removed 0 target dir(s), 0 MiB; kept 2 unlanded\n",
            )],
        );
        assert_eq!(pruned(&host).unwrap(), "nothing to free");
    }

    #[test_id(th3f7az)]
    #[test]
    fn dockers_totals_and_target_reaps_are_added() {
        let docker = "docker -H unix:///run/docker.sock";
        let host = printing(
            "docker",
            &[
                (
                    "target-reap",
                    "idle: target-reap: removed 1 target dir(s), 1000 MiB (sp-a); kept 0 unlanded\n",
                ),
                (
                    &format!("{docker} image prune -f"),
                    "Total reclaimed space: 2GB\n",
                ),
                (
                    &format!("{docker} volume prune -f --filter label=spira.throwaway=1"),
                    "Total reclaimed space: 0B\n",
                ),
            ],
        );
        assert_eq!(pruned(&host).unwrap(), "freed 3.0GB");
    }

    #[test_id(tn8d4wc)]
    #[test]
    fn a_failed_prune_names_its_failure_and_what_the_rest_freed_and_never_nothing_to_free() {
        let mut host = printing("podman", &[("podman system df -v", DF)]);
        host.failing = Some("target-reap".into());
        assert_eq!(pruned(&host).unwrap_err(), "target-reap failed");

        host.prints.insert(
            "podman volume prune -f --filter label=spira.throwaway=1".into(),
            "scratch-a\n".into(),
        );
        assert_eq!(
            pruned(&host).unwrap_err(),
            "target-reap failed ; freed 1.5GB"
        );
    }

    #[test_id(tc6y2jn)]
    #[test]
    fn the_prune_signals_the_build_pool_that_a_disk_is_short() {
        let d = testkit::TempDir::new("prune-signals-pool");
        let mut host = Fake::declaring("podman", "");
        host.config.insert(
            spira_config::build_dir::BASE_ENV.into(),
            d.path().display().to_string(),
        );
        run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#, TIME).unwrap();
        assert!(d
            .path()
            .join(spira_config::build_dir::pool::RELEASED_DIR)
            .join("low-space")
            .exists());
    }

    #[test_id(tm9esm0)]
    #[test]
    fn docker_declared_prunes_through_docker_at_its_endpoint_after_target_reap() {
        let host = Fake::declaring("docker", "unix:///run/docker.sock");
        run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#, TIME).unwrap();
        assert_eq!(
            host.ran(),
            [
                "target-reap",
                "docker -H unix:///run/docker.sock image prune -f",
                "docker -H unix:///run/docker.sock volume prune -f --filter label=spira.throwaway=1"
            ]
        );
    }

    #[test_id(tzs2q0b)]
    #[test]
    fn a_refused_declaration_runs_target_reap_only_and_answers_the_refusal() {
        for (backend, key) in [
            ("docker", "SPIRA_DOCKER_HOST"),
            ("containerd", "SPIRA_CONTAINER_BACKEND"),
        ] {
            let host = Fake::declaring(backend, "");
            let why = run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#, TIME).unwrap_err();
            assert!(why.contains(key), "{why}");
            assert_eq!(host.ran(), ["target-reap"]);
        }
        let mut host = Fake::default();
        host.config
            .insert("SPIRA_CONTAINER_CLEANUP".into(), "spira".into());
        let why = run(&host, wire::DISK_PRUNE, "{}", TIME).unwrap_err();
        assert!(why.contains("SPIRA_CONTAINER_BACKEND"), "{why}");
        assert_eq!(host.ran(), ["target-reap"]);
    }

    #[test_id(tgxa97l)]
    #[test]
    fn unresolvable_seams_run_nothing_and_answer_the_refusal() {
        let host = Fake {
            seams_refused: Some("target-reap is not in SPIRA_RELEASE".into()),
            ..Fake::declaring("podman", "")
        };
        let why = run(&host, wire::DISK_PRUNE, "{}", TIME).unwrap_err();
        assert!(why.contains("SPIRA_RELEASE"), "{why}");
        assert!(host.ran().is_empty());
    }

    #[test_id(txbokfk)]
    #[test]
    fn the_stores_collection_runs_its_own_program() {
        assert_eq!(
            ran(wire::STORE_GC, r#"{"path":"dolt"}"#),
            ["systemctl --user start --no-block dolt-store-gc.service"]
        );
        let said = run(&Fake::default(), wire::STORE_GC, r#"{"path":"dolt"}"#, TIME).unwrap();
        assert!(said.contains("not known"), "{said}");
    }

    #[test_id(to29koy)]
    #[test]
    fn a_unit_name_that_reads_as_an_option_is_refused_and_nothing_runs() {
        let host = Fake::default();
        assert!(run(&host, wire::UNIT_START, r#"{"unit":"--all"}"#, TIME).is_err());
        assert!(host.ran().is_empty());
    }

    #[test_id(t0a2elb)]
    #[test]
    fn a_missing_or_unknown_cleanup_owner_is_refused_naming_the_key_and_prunes_nothing() {
        for owner in [None, Some("deployment")] {
            let mut host = Fake::declaring("podman", "");
            host.config.remove("SPIRA_CONTAINER_CLEANUP");
            if let Some(owner) = owner {
                host.config
                    .insert("SPIRA_CONTAINER_CLEANUP".into(), owner.into());
            }
            let why = run(&host, wire::DISK_PRUNE, "{}", TIME).unwrap_err();
            assert!(why.contains("SPIRA_CONTAINER_CLEANUP"), "{why}");
            assert_eq!(host.ran(), ["target-reap"]);
            assert!(host.client_calls().is_empty());
        }
    }

    #[test_id(thxlaqz)]
    #[test]
    fn a_step_asked_while_the_world_is_halted_is_refused_and_nothing_runs() {
        let dir = testkit::TempDir::new("source-host-halted-step");
        std::fs::write(dir.path().join("world.halted"), "").unwrap();
        let host = Fake {
            run: dir.path().to_path_buf(),
            held_from_run: true,
            ..Fake::default()
        };
        let why = run(&host, wire::UNIT_START, r#"{"unit":"a.service"}"#, TIME).unwrap_err();
        assert!(why.contains("halted"), "{why}");
        assert!(host.ran().is_empty());
    }

    const LIST: &str = "podman images --all --quiet --no-trunc";
    const SIZES: &str = "podman system df -v";
    const IMAGE_PRUNE: &str = "podman image prune -f";
    const VOLUME_PRUNE: &str = "podman volume prune -f --filter label=spira.throwaway=1";

    fn taking(command: &str, ms: u64) -> Fake {
        let mut host = Fake::declaring("podman", "");
        host.takes.insert(command.into(), ms);
        host
    }

    #[test_id(tsl0w1m)]
    #[test]
    fn a_list_of_images_slower_than_the_general_limit_still_ends_in_a_prune() {
        let general: u64 = spira_config::bounded::CALL_TIMEOUT_SECS.parse().unwrap();
        let host = taking(LIST, general * 1000 + 1);
        assert_eq!(pruned(&host).unwrap(), "nothing to free");
        assert_eq!(host.ran(), ["target-reap", IMAGE_PRUNE, VOLUME_PRUNE]);
    }

    #[test_id(tsl0w2c)]
    #[test]
    fn a_prune_that_runs_out_of_time_fails_naming_the_command_it_was_cut_in() {
        let host = taking(LIST, TIME);
        let why = pruned(&host).unwrap_err();
        let cut = format!("{LIST} was cut off after {} ms", TIME - ANSWER_MARGIN_MS);
        assert!(
            why.contains(&format!("keeping the offline images: {cut}")),
            "the answer is inside the deadline: {why}"
        );
        assert!(
            why.contains(&format!("{VOLUME_PRUNE} was not run")),
            "{why}"
        );
        assert_eq!(host.ran(), ["target-reap"]);
    }

    #[test_id(tsl0w3s)]
    #[test]
    fn a_size_listing_that_is_slow_or_fails_does_not_stop_the_prunes() {
        let slow = taking(SIZES, TIME);
        assert_eq!(pruned(&slow).unwrap(), "nothing to free");
        assert_eq!(slow.ran(), ["target-reap", IMAGE_PRUNE, VOLUME_PRUNE]);
        let failing = Fake {
            failing: Some("podman".into()),
            ..Fake::declaring("podman", "")
        };
        pruned(&failing).unwrap_err();
        assert!(failing.ran().contains(&VOLUME_PRUNE.to_string()));
    }
}
