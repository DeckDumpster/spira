//! `unit_start` refuses a rune only for the pause of the account it signs in on.

#[macro_use]
extern crate spira_test_id;
use spira_runtime::tasks::a::sentinel_call::{unit_start, Start, UNIT_START};

const CAPACITY_REFUSAL: &str = "the account's capacity is paused or unreadable — not calling";

/// `unit_start` for `rune` with builder on its own directory, under `pause_files` written in `$SPIRA_RUN`.
fn unit_start_with_builder_on_its_own_account(rune: &str, pause_files: &[&str]) -> Result<String, String> {
    let run = testkit::TempDir::new("sentinel-call-own-run");
    let cfg = testkit::TempDir::new("sentinel-call-own-cfg");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let own = &format!("{}/builder-account", cfg.path().display());
    let base = spira_config::process::fixture_toml(cfg.path(), &[]);
    let over = cfg.path().join("over.toml");
    std::fs::write(&over, format!("[persona.builder]\nmodel = \"claude-x\"\nclaude_config_dir = \"{own}\"\n")).unwrap();
    for f in pause_files {
        let path = run.path().join(f);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let dir_line = if f.contains(".d/") { format!("{own}\n") } else { String::new() };
        std::fs::write(path, format!("{} iso why\n{dir_line}", now + 3600)).unwrap();
    }
    let _env = testkit::env(&[("SPIRA_TOML", Some(&format!("{}:{}", base.display(), over.display())))]);
    let e = spira_runtime::Effects { world: spira_runtime::world::World { run_dir: run.path().to_path_buf(), ..Default::default() }, ..Default::default() };
    let input = serde_json::to_string(&Start { rune: rune.into(), key: format!("{rune}-1-0"), require_express: false }).unwrap();
    unit_start(&e, &runtime::event::EffectSpec::keyed(UNIT_START, "k", input, 10_000))
}

#[test_id(tgsn25y)]
#[test]
fn unit_start_refuses_a_rune_on_its_own_account_only_when_its_own_pause_is_in_force() {
    let refuses = |rune: &str, files: &[&str]| unit_start_with_builder_on_its_own_account(rune, files).unwrap_err().contains(CAPACITY_REFUSAL);
    assert!(refuses("builder", &["capacity-pause.d/builder"]), "builder's own pause refuses builder");
    assert!(!refuses("builder", &["capacity-pause"]), "the default pause does not refuse builder");
    assert!(!refuses("ops", &["capacity-pause.d/builder"]), "builder's pause does not refuse ops");
    assert!(refuses("ops", &["capacity-pause"]), "the default pause still refuses ops");
}
