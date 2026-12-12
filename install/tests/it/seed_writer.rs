//! The instance name install seeds, through the real `spira-config`.

use spira_config::writers::{writer_of, Writer};

#[test_id(tnfdfzf)]
#[test]
fn the_seeded_instance_is_recorded_as_installs_write() {
    let d = testkit::TempDir::new("install-seed-writer");
    let toml = spira_config::process::fixture_toml(d.path(), &[]);
    let program = testkit::bin_exe("spira-config");

    install::seed_instance::seed_prod_instance_with(program.to_str().unwrap(), &toml, "acc")
        .expect("the instance is seeded");

    assert_eq!(
        writer_of(std::slice::from_ref(&toml), "spira.instance").unwrap(),
        Some(Writer::Install)
    );
}
