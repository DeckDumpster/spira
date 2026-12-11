//! One effect, run whole: the runner each of the nine tasks ran in the scheduler, with the store
//! calls and in-runner refusals it made there.

use tasks_sentinel::sweep_target;
use deciders::{hel_reap_stale, hel_reap_terminal};
use tasks_sweeps::{lc_ship, mail_tidy, sweep_archive, sweep_reclaim, sweep_tsd};

use crate::env::Env;
use crate::{hel_reap, hel_sweep};

fn part_bytes(env: &Env) -> Result<u64, String> {
    let key = "SPIRA_LC_BACKUP_PART_BYTES";
    let text = env.pin(key)?;
    text.trim()
        .parse()
        .map_err(|_| format!("{key} must be a whole number, got {text:?}"))
}

/// One effect's runner: the environment and the request's input in, the reply out.
pub type Runner = fn(&Env, &str) -> Result<String, String>;

/// Every effect the program runs, by name.
pub const TABLE: &[(&str, Runner)] = &[
    (hel_sweep::OBSERVE, |env, input| {
        hel_sweep::observe(
            &env.sweep_world()?,
            &env.lc,
            &env.refs,
            &hel_sweep::Pinned::read(&*env.pins)?,
            input,
            store_view::shared().and_then(|v| v.claim_rev()),
        )
    }),
    (hel_sweep::PR_TIP, |env, input| {
        hel_sweep::pr_tip(&env.sweep_world()?, input)
    }),
    (hel_sweep::SEND, |env, input| {
        hel_sweep::send(
            &env.sweep_world()?,
            &env.lc,
            env.units.as_deref(),
            &hel_sweep::Pinned::read(&*env.pins)?,
            &env.pin("SPIRA_RELEASE")?,
            input,
        )
    }),
    (hel_sweep::ARCHIVE, |env, input| {
        hel_sweep::archive(&env.sweep_world()?, input)
    }),
    (hel_sweep::FREE_WORKTREE, |env, input| {
        hel_sweep::destroy_worktree(&env.sweep_world()?, hel_sweep::FREE_WORKTREE, input)
    }),
    (hel_sweep::ORPHAN_WORKTREE, |env, input| {
        hel_sweep::destroy_worktree(&env.sweep_world()?, hel_sweep::ORPHAN_WORKTREE, input)
    }),
    (hel_sweep::PRUNE, |env, input| {
        hel_sweep::prune(&env.sweep_world()?, input)
    }),
    (hel_sweep::CONTENT_ON_BASE, |env, input| {
        hel_sweep::content_on_base(&env.sweep_world()?, &env.lc, input)
    }),
    (hel_sweep::CLOSE_ON_LAND, |env, input| {
        hel_sweep::close_on_land(&env.sweep_world()?, &env.lc, input)
    }),
    (hel_reap_terminal::OBSERVE, |env, input| {
        hel_reap::terminal_observe(&env.world()?, input)
    }),
    (hel_reap_terminal::DESTROY_WORKTREE, |env, input| {
        hel_reap::terminal_destroy(&env.world()?, input)
    }),
    (hel_reap_terminal::REMOVE_SCRATCH, |env, input| {
        hel_reap::remove_scratch(&env.world()?, input)
    }),
    (hel_reap_terminal::PRUNE, |env, input| {
        hel_reap::terminal_prune(&env.world()?, input)
    }),
    (hel_reap_stale::OBSERVE, |env, input| {
        hel_reap::stale_observe(&env.world()?, input)
    }),
    (hel_reap_stale::DESTROY_WORKTREE, |env, input| {
        hel_reap::destroy(&env.world()?, hel_reap_stale::DESTROY_WORKTREE, input)
    }),
    (hel_reap_stale::PRUNE, |env, _input| {
        hel_reap::stale_prune(&env.world()?)
    }),
    (sweep_target::OBSERVE, |env, _input| {
        sweep_target::observe(env.run_dir())
    }),
    (sweep_target::REMOVE_TARGET, |env, input| {
        sweep_target::remove_target_in(env.run_dir(), input)
    }),
    (sweep_target::REMOVE_FOREIGN_RUN, |_env, input| {
        sweep_target::remove_foreign_run(input)
    }),
    (sweep_target::REMOVE_HAND_TARGET, |_env, input| {
        sweep_target::remove_hand_target(input)
    }),
    (sweep_reclaim::OBSERVE, |env, _input| {
        sweep_reclaim::observe(
            &sweep_reclaim::Pinned::read(&*env.pins)?,
            sweep_reclaim::with_wiki((env.repos)(), &env.pin("SPIRA_WIKI")?),
        )
    }),
    (sweep_reclaim::REMOVE_TMP, |env, input| {
        sweep_reclaim::remove_tmp(&sweep_reclaim::Pinned::read(&*env.pins)?, input)
    }),
    (sweep_reclaim::TRIM_CACHE, |env, input| {
        sweep_reclaim::trim_cache(&sweep_reclaim::Pinned::read(&*env.pins)?, input)
    }),
    (sweep_reclaim::CAP_LOG, |env, input| {
        sweep_reclaim::cap_log(&sweep_reclaim::Pinned::read(&*env.pins)?, input)
    }),
    (sweep_reclaim::MAINTAIN, |env, input| {
        sweep_reclaim::maintain(&*env.proc, input)
    }),
    (sweep_tsd::OBSERVE, |env, _input| {
        sweep_tsd::observe(
            env.run_dir(),
            &env.pin(sweep_tsd::KEEP_DAYS_KEY)?,
            &env.pin(sweep_tsd::BY_FAMILY_KEY)?,
        )
    }),
    (sweep_tsd::PRUNE, |env, input| {
        sweep_tsd::prune(env.run_dir(), input)
    }),
    (sweep_archive::OBSERVE, |env, _input| {
        sweep_archive::observe(&(env.archive_paths)()?)
    }),
    (sweep_archive::STORE, |env, input| {
        sweep_archive::store(
            &(env.archive_paths)()?,
            &*env.proc,
            input,
            env.metrics_endpoint.as_deref(),
        )
    }),
    (sweep_archive::INDEX, |env, _input| {
        sweep_archive::index(&(env.archive_paths)()?, env.metrics_endpoint.as_deref())
    }),
    (sweep_archive::RECLAIM, |env, input| {
        sweep_archive::reclaim(&(env.archive_paths)()?, input)
    }),
    (mail_tidy::OBSERVE, |env, input| {
        serde_json::to_string(&mail_tidy::observe(&env.lc, input, mail_tidy::wall_secs()))
            .map_err(|e| e.to_string())
    }),
    (mail_tidy::ARCHIVE, |_env, input| mail_tidy::archive(input)),
    (lc_ship::OBSERVE, |env, _input| {
        lc_ship::observe(
            env.run_dir(),
            &env.pin(lc_ship::URL_KEY)?,
            &env.pin(lc_ship::DIR_KEY)?,
        )
    }),
    (lc_ship::DRAIN, |env, input| {
        lc_ship::drain(
            &env.pin(lc_ship::URL_KEY)?,
            input,
            &*env.vars,
            part_bytes(env)?,
        )
    }),
    (lc_ship::DRAIN_SNAPSHOT, |env, input| {
        lc_ship::drain_snapshot(
            &env.pin(lc_ship::URL_KEY)?,
            input,
            &*env.vars,
            part_bytes(env)?,
        )
    }),
];

/// The effect `name` on `input`; an effect the program does not run is refused by name.
pub fn run(env: &Env, name: &str, input: &str) -> Result<String, String> {
    match TABLE.iter().find(|(n, _)| *n == name) {
        Some((_, runner)) => runner(env, input),
        None => Err(format!("{} runs no effect {name:?}", crate::NAME)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::Arc;

    use super::*;

    struct NoProc;

    impl runtime::ports::Proc for NoProc {
        fn run(
            &self,
            spec: &runtime::ports::ProcSpec,
        ) -> Result<runtime::ports::ProcOutput, String> {
            Err(format!(
                "a unit test starts no program, asked for {}",
                spec.prog
            ))
        }
    }

    fn env(root: &Path, pins: &[(&str, &str)]) -> Env {
        let pins: BTreeMap<String, String> = pins
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let (home, run) = (root.join("home"), root.join("run"));
        Env {
            run_dir: run.clone(),
            lc: spira_store::lc_call::LcClient::socket(root.join("no-store.sock")),
            pins: Box::new(move |k| {
                pins.get(k)
                    .cloned()
                    .ok_or_else(|| format!("{k} is not pinned"))
            }),
            vars: Box::new(|_| None),
            proc: Arc::new(NoProc),
            units: None,
            refs: spira_pub::refs::RefBus::off(),
            metrics_endpoint: None,
            reap_world: Box::new(move || {
                Ok(hel::real::Real::minimal(home.clone(), run.clone(), None))
            }),
            archive_paths: Box::new(|| Err("no archive".into())),
            repos: Box::new(Vec::new),
        }
    }

    #[test_id(tn6f0qa)]
    #[test]
    fn a_worktree_outside_the_run_directorys_worktree_root_is_refused_and_named_with_the_reap_log()
    {
        let root = testkit::TempDir::new("housekeeping-destroy");
        let stray = root.path().join("stray");
        std::fs::create_dir_all(&stray).unwrap();
        let input = serde_json::json!({
            "id": "sp-x", "path": stray, "root": root.path(), "why": "test"
        })
        .to_string();
        let said = run(
            &env(root.path(), &[]),
            hel_reap_stale::DESTROY_WORKTREE,
            &input,
        )
        .unwrap_err();
        assert!(said.starts_with("sp-x not removed, see "), "{said}");
        assert!(stray.exists());
    }

    #[test_id(t0vjy2d)]
    #[test]
    fn a_target_whose_worktree_is_gone_is_refused_as_no_longer_idle_and_a_malformed_request_as_bad_input(
    ) {
        let root = testkit::TempDir::new("housekeeping-target");
        let e = env(root.path(), &[]);
        let gone = root.path().join("worktree/sp-gone/target");
        let input = serde_json::json!({
            "candidate": { "id": "sp-gone", "target": gone, "idle_secs": 9, "busy": false, "bytes": 1 },
            "idle_secs_min": 1
        })
        .to_string();
        let refused = run(&e, sweep_target::REMOVE_TARGET, &input).unwrap_err();
        assert!(refused.contains("no longer idle — refused"), "{refused}");
        let bad = run(&e, sweep_target::REMOVE_TARGET, "{").unwrap_err();
        assert!(
            bad.starts_with("sweep.target.remove_target: bad input"),
            "{bad}"
        );
    }

    #[test_id(t8mq1ws)]
    #[test]
    fn the_messages_a_mail_batch_names_are_moved_into_the_archive_and_counted() {
        let root = testkit::TempDir::new("housekeeping-mail");
        let inbox = root.path().join("operator/new");
        std::fs::create_dir_all(&inbox).unwrap();
        let message = inbox.join("1.eml");
        std::fs::write(&message, "m").unwrap();
        let input = serde_json::json!({ "mail": root.path(), "paths": [message] }).to_string();
        let said = run(&env(root.path(), &[]), mail_tidy::ARCHIVE, &input).unwrap();
        assert_eq!(said, "archived 1");
        assert!(!message.exists());
    }

    #[test_id(tbc4h1x)]
    #[test]
    fn a_drain_of_an_empty_queue_uploads_nothing_and_says_so_and_a_missing_pin_is_refused_by_name()
    {
        let root = testkit::TempDir::new("housekeeping-ship");
        let (to, dir) = (root.path().join("to"), root.path().join("ship"));
        std::fs::create_dir_all(&to).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("file://{}", to.display());
        let pins = [
            (lc_ship::URL_KEY, url.as_str()),
            ("SPIRA_LC_BACKUP_PART_BYTES", "8388608"),
        ];
        let said = run(
            &env(root.path(), &pins),
            lc_ship::DRAIN,
            &dir.display().to_string(),
        );
        assert_eq!(said, Ok("0 object(s) uploaded".into()));
        let unpinned = run(&env(root.path(), &[]), lc_ship::DRAIN, "x").unwrap_err();
        assert!(unpinned.contains(lc_ship::URL_KEY), "{unpinned}");
    }

    #[test_id(tkr7p3z)]
    #[test]
    fn the_effects_the_declaration_names_are_the_table_and_any_other_is_refused_by_name() {
        let root = testkit::TempDir::new("housekeeping-declared");
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let mut named: Vec<&str> = ours.effects.iter().map(String::as_str).collect();
        let mut table: Vec<&str> = TABLE.iter().map(|(n, _)| *n).collect();
        named.sort_unstable();
        table.sort_unstable();
        assert_eq!(named, table);
        let other = run(&env(root.path(), &[]), "hel.sweep.not_an_effect", "").unwrap_err();
        assert!(other.contains("runs no effect"), "{other}");
    }
}
