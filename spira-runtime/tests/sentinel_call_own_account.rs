//! `unit_start` refuses a rune only for the pause of the account it signs in on.

#[macro_use]
extern crate spira_test_id;
use spira_runtime::tasks::a::sentinel_call::{unit_start, Start, UNIT_START};

const CAPACITY_REFUSAL: &str = "the account's capacity is paused or unreadable — not calling";

/// `unit_start` for `rune` with builder on `accounts` own directories, under `pause_files` written in
/// `$SPIRA_RUN`: `capacity-pause`, or `@<n>` for builder's pause on its n-th directory.
fn unit_start_with_builder_on(
    rune: &str,
    accounts: usize,
    pause_files: &[&str],
) -> Result<String, String> {
    let run = testkit::TempDir::new("sentinel-call-own-run");
    let cfg = testkit::TempDir::new("sentinel-call-own-cfg");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let own: Vec<std::path::PathBuf> = (0..accounts)
        .map(|i| cfg.path().join(format!("builder-account-{i}")))
        .collect();
    let base = spira_config::process::fixture_toml(cfg.path(), &[]);
    let over = cfg.path().join("over.toml");
    let listed = own
        .iter()
        .map(|d| format!("\"{}\"", d.display()))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        &over,
        format!("[persona.builder]\nmodel = \"claude-x\"\nclaude_config_dir = [{listed}]\n"),
    )
    .unwrap();
    for f in pause_files {
        let (path, dir_line) = match f.strip_prefix('@').and_then(|n| n.parse::<usize>().ok()) {
            Some(n) => (
                spira_config::claude_usage::pause_file(
                    &run.path().join("capacity-pause"),
                    "builder",
                    &own[n],
                ),
                format!("{}\n", own[n].display()),
            ),
            None => (run.path().join(f), String::new()),
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("{} iso why\n{dir_line}", now + 3600)).unwrap();
    }
    let _env = testkit::env(&[(
        "SPIRA_TOML",
        Some(&format!("{}:{}", base.display(), over.display())),
    )]);
    let e = spira_runtime::Effects {
        world: spira_runtime::world::World {
            run_dir: run.path().to_path_buf(),
            ..Default::default()
        },
        ..Default::default()
    };
    let input = serde_json::to_string(&Start {
        rune: rune.into(),
        key: format!("{rune}-1-0"),
        require_express: false,
    })
    .unwrap();
    unit_start(
        &e,
        &runtime::event::EffectSpec::keyed(UNIT_START, "k", input, 10_000),
    )
}

#[test_id(tgsn25y)]
#[test]
fn unit_start_refuses_a_rune_on_its_own_account_only_when_its_own_pause_is_in_force() {
    let refuses = |rune: &str, files: &[&str]| {
        unit_start_with_builder_on(rune, 1, files)
            .unwrap_err()
            .contains(CAPACITY_REFUSAL)
    };
    assert!(
        refuses("builder", &["@0"]),
        "builder's own pause refuses builder"
    );
    assert!(
        !refuses("builder", &["capacity-pause"]),
        "the default pause does not refuse builder"
    );
    assert!(
        !refuses("ops", &["@0"]),
        "builder's pause does not refuse ops"
    );
    assert!(
        refuses("ops", &["capacity-pause"]),
        "the default pause still refuses ops"
    );
}

#[test_id(t13ur6l)]
#[test]
fn unit_start_refuses_a_rune_on_two_accounts_only_when_both_are_paused() {
    let refuses = |files: &[&str]| {
        unit_start_with_builder_on("builder", 2, files).is_err_and(|e| e.contains(CAPACITY_REFUSAL))
    };
    assert!(
        !refuses(&["@0"]),
        "one paused account leaves builder callable"
    );
    assert!(!refuses(&["@1"]));
    assert!(refuses(&["@0", "@1"]), "both paused refuses builder");
}
