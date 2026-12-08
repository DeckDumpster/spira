//! The sub-hour observes start no git over an idle hour; a moved ref wakes only what reads it.
//! This binary sets PATH, so it is its own process.

#[macro_use]
extern crate spira_test_id;

#[path = "git_idle_fixture/mod.rs"]
mod fixture;

use fixture::*;
use std::process::Command;

const SUB_HOUR: [&str; 12] = [
    "publish-backlog.observe",
    "publish.observe",
    "cockpit-tier-600s.observe",
    "trigger.mimir.observe",
    "intake.gh.observe",
    "intake.kit_bump.observe",
    "brain-dirty.observe",
    "watch.store_unit.observe",
    "roundvm.section.observe",
    "roundvm.section.publish",
    "cockpit.ensure.observe",
    "unit.start_installed",
];

fn probe_kv(f: &Fixture, probe: &str) -> String {
    let out: serde_json::Value =
        serde_json::from_str(&last_output(f, "cockpit-tier-600s.observe")).unwrap_or_default();
    out["fragments"][probe]["kv"].to_string()
}

#[test_id(trka3uo)]
#[test]
fn the_sub_hour_observes_run_no_git_over_an_idle_hour_and_a_moved_ref_wakes_only_what_reads_it() {
    let mut f = fixture(testkit::env);
    f.cockpit_input = cockpit_600s_every_probe();
    spira_config::process::with_fresh(|| {
    assert_traps_and_double_are_live(&f);
    assert_stubs_log(&f);
    let extra = spira_config::release_env::child_path_env_for_process().unwrap();
    Command::new("bash").args(["-c", "true"]).envs(extra).output().unwrap();
    assert_eq!(started(&f, "bash"), 1, "a bash started the way a probe starts one is counted");
    let warm = START + 5 * MINUTE;
    let idle = warm + HOUR;
    // The shortest gaps, in turn, after which each move has been read.
    let landed = idle + 11 * MINUTE;
    let forged = landed + 2 * MINUTE;
    let noted = forged + 2 * MINUTE;
    let end = noted + 8 * MINUTE;
    let unsent_passes = |f: &Fixture| f.seen.lock().unwrap().iter().filter(|(n, _)| n == "cockpit-tier-600s.observe").count();
    let (mut passes_at_warm, mut passes_at_idle) = (0, 0);
    let (mut shells_at_warm, mut shells_at_idle) = (0, 0);
    let mut at_new_ref = 0;
    let marks = [warm, idle, landed, forged, noted, end];
    let (mut at_warm, mut at_idle) = (0, 0);
    let ensures = |f: &Fixture| f.units.calls().iter().filter(|c| *c == &format!("start {ENSURE_UNIT}")).count();
    let (mut ensures_at_warm, mut ensures_at_idle, mut ensures_after_touch) = (0, 0, 0);
    let (mut pool_at_warm, mut pool_at_idle) = (0, 0);
    let mut unsent_before = String::new();
    let second = f.dir_path().join("second");
    run_hours_waking(&f, &SUB_HOUR, (&[], 0), &marks, true, &mut |t, _| match t {
        t if t == warm => {
            (at_warm, ensures_at_warm) = (logged(&f).len(), ensures(&f));
            passes_at_warm = unsent_passes(&f);
            pool_at_warm = vm_pool_publishes(&f);
            shells_at_warm = started(&f, "bash");
        }
        t if t == idle => {
            (at_idle, ensures_at_idle) = (logged(&f).len(), ensures(&f));
            passes_at_idle = unsent_passes(&f);
            pool_at_idle = vm_pool_publishes(&f);
            shells_at_idle = started(&f, "bash");
            commit(&f.local, "sp-cccccc landed", LANDED_S + 10);
            git(&f.local, &["branch", "-f", "local/main"], 1);
            f.say_moved("spira", &f.local, "refs/heads/local/main");
        }
        t if t == landed => {
            touch(&f.release.join("bin/lc-view"), 1_000_000_005);
            let backlog = last_output(&f, "publish-backlog.observe");
            assert!(backlog.contains("\"count\":1"), "a landing commit is one unpublished: {backlog}");
            git(f.dir_path(), &["clone", "-q", f.forge.to_str().unwrap(), second.to_str().unwrap()], 1);
            commit(&second, "someone else", LANDED_S + 20);
            git(&second, &["push", "-q", "origin", "HEAD:main"], 1);
            commit(&f.local, "sp-dddddd landed", LANDED_S + 30);
            git(&f.local, &["branch", "-f", "local/main"], 1);
            f.say_moved("spira", &f.local, "refs/heads/local/main");
        }
        t if t == forged => {
            ensures_after_touch = ensures(&f);
            let publish = last_output(&f, "publish.observe");
            assert!(publish.contains("\"diverged\":true"), "a forge moved by someone else is diverged once the landing ref moves: {publish}");
            std::fs::write(f.wiki.join("new.md"), "new").unwrap();
        }
        t if t == noted => {
            assert!(last_output(&f, "brain-dirty.observe").contains("new.md"), "{}", last_output(&f, "brain-dirty.observe"));
            unsent_before = probe_kv(&f, "cockpit.unsent");
            at_new_ref = logged(&f).len();
            git(&f.local, &["branch", "spira/sp-x"], 1);
            f.say_moved("spira", &f.local, "refs/heads/spira/sp-x");
            let client = f.proc_root.join("201");
            std::fs::create_dir_all(&client).unwrap();
            std::fs::write(client.join("stat"), format!("201 (tmux: client) S 50 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 {} 2010 0\n", ["0"; 2].join(" "))).unwrap();
        }
        _ => {}
    });
    assert_only_the_double_answered(&f);
    let all = logged(&f);
    assert_eq!(shells_at_idle, shells_at_warm, "an idle virtual hour started bash");
    for read in [" show local/main:Cargo.toml", "log --format=%ct %s --after=@"] {
        assert!(all[..at_warm].iter().any(|l| l.contains(read)), "warm-up never ran {read:?}, so the idle hour proves nothing about it");
    }
    assert_eq!(at_idle, at_warm, "an idle virtual hour logged git: {}\n{}", argv_counts(&all[at_warm..at_idle]), all[at_warm..at_idle].join("\n"));
    assert_eq!(passes_at_idle, passes_at_warm, "the 600 s tier ran in an idle hour: nothing it reads moved");
    assert!(passes_at_warm >= 1, "the 600 s tier never ran in warm-up, so the idle hour proves nothing about it");
    assert!(unsent_before.contains("SP_UNSENT"), "the unsent section carries its count: {unsent_before}");
    assert_eq!((ensures_at_warm, ensures_at_idle), (1, 1), "the cockpit is ensured once on the first tick and not over an idle hour");
    assert_eq!(ensures_after_touch, 2, "a touched bin/lc-view is one more start on the next tick");
    assert_eq!(ensures(&f), 2, "a new tmux client alone moves nothing watched, so /proc is not read again for it before the idle limit; nothing else started one after the touch");
    assert_eq!(started(&f, "tmux"), 0, "the cockpit task read /proc and started no tmux");
    assert!(pool_at_warm >= 1, "the warm-up never published VmPool/pool, so the idle hour proves nothing about it");
    let idle_publishes = vm_pool_publishes(&f) - pool_at_idle;
    let after_idle = (end - idle) / MINUTE;
    assert!((1..=after_idle as usize / 5 + 1).contains(&idle_publishes), "an idle pool is published at most once a 5-minute tick, which the store hears and does not commit: got {idle_publishes} in {after_idle} minutes");
    assert_eq!(started(&f, "round-vm"), 0, "the VmPool section is published in process, not by starting round-vm");
    assert_ne!(probe_kv(&f, "cockpit.unsent"), unsent_before, "a new spira/* branch changes the unsent section");
    assert!(!unsent_before.is_empty());
    })
    .unwrap();
}
