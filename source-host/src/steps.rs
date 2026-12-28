//! The steps the host rows take, run as the reconciler ran them: each program bounded, a sequence
//! run whole whether or not an earlier step succeeded. A step asked for while the world is halted
//! or the remedies lane is stopped is refused, as the reconciler refused it.

use deciders::host_wire::{self as wire, UnitStep};

use spira_config::container_backend::{Backend, Cleanup, CLEANUP_KEY, THROWAWAY_LABEL};

use crate::keep;
use crate::read::{self, Client, Host};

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

/// Runs `step`; the answer names each program that ran, and a failure every one that failed.
pub fn run(host: &dyn Host, step: &str, input: &str) -> Result<String, String> {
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
    if step == wire::DISK_PRUNE {
        // The pool's service owns its space: a short disk is its cue.
        let bases = spira_config::build_dir::parse_bases(
            &host
                .cfg(spira_config::build_dir::BASE_ENV)
                .unwrap_or_default(),
        );
        if let Err(e) = spira_config::build_dir::pool::signal_low_space(&bases) {
            failed.push(format!("cannot signal the build pool: {e}"));
        }
    }
    for Cmd {
        program,
        args,
        scrub,
        keeping,
    } in &plan.cmds
    {
        if let Some(Err(e)) = keeping.as_ref().map(|c| keep::offline_images(host, c)) {
            failed.push(e);
            continue;
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        ran.push(format!("{program} {}", args.join(" ")).trim().to_string());
        if let Err(e) = host.run(program, &args, scrub) {
            failed.push(e);
        }
    }
    failed.extend(plan.refused);
    ran.extend(plan.left);
    if failed.is_empty() {
        Ok(ran.join(" ; "))
    } else {
        Err(failed.join(" ; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;

    fn ran(step: &str, input: &str) -> Vec<String> {
        let host = Fake::declaring("podman", "");
        run(&host, step, input).unwrap();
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
        let why = run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#).unwrap_err();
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

    #[test_id(tc6y2jn)]
    #[test]
    fn the_prune_signals_the_build_pool_that_a_disk_is_short() {
        let d = testkit::TempDir::new("prune-signals-pool");
        let mut host = Fake::declaring("podman", "");
        host.config.insert(
            spira_config::build_dir::BASE_ENV.into(),
            d.path().display().to_string(),
        );
        run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#).unwrap();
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
        run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#).unwrap();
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
            let why = run(&host, wire::DISK_PRUNE, r#"{"path":"var"}"#).unwrap_err();
            assert!(why.contains(key), "{why}");
            assert_eq!(host.ran(), ["target-reap"]);
        }
        let mut host = Fake::default();
        host.config
            .insert("SPIRA_CONTAINER_CLEANUP".into(), "spira".into());
        let why = run(&host, wire::DISK_PRUNE, "{}").unwrap_err();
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
        let why = run(&host, wire::DISK_PRUNE, "{}").unwrap_err();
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
    }

    #[test_id(to29koy)]
    #[test]
    fn a_unit_name_that_reads_as_an_option_is_refused_and_nothing_runs() {
        let host = Fake::default();
        assert!(run(&host, wire::UNIT_START, r#"{"unit":"--all"}"#).is_err());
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
            let why = run(&host, wire::DISK_PRUNE, "{}").unwrap_err();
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
        let why = run(&host, wire::UNIT_START, r#"{"unit":"a.service"}"#).unwrap_err();
        assert!(why.contains("halted"), "{why}");
        assert!(host.ran().is_empty());
    }
}
