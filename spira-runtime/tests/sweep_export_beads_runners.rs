//! `sweep.export_beads`' registered runners on one `Effects`: what the probe renders is what the
//! write finds. Its own binary because it edits `SPIRA_TOML`.

#[macro_use]
extern crate spira_test_id;

use runtime::host::EffectRunner;
use spira_runtime::tasks::c::sweep_export_beads::{self as task, Snapshot};
use spira_runtime::Effects;

#[test_id(tsuvb2t)]
#[test]
fn the_probe_runner_leaves_the_render_where_the_write_runner_reads_it() {
    let dir = testkit::TempDir::new("export-beads-runners");
    let wiki = dir.path().join("wiki");
    std::fs::create_dir_all(&wiki).unwrap();
    let toml = spira_config::process::fixture_toml(&dir, &[("SPIRA_WIKI", wiki.to_str().unwrap())]);
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    let socket = dir.path().join("lc.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        runtime::socket::answer(&listener, &|argv| {
            Ok(match argv.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["list", ..] => r#"[{"bead_id":"sp-a","state":"OPEN"}]"#.into(),
                ["content", "list", ..] => r#"[{"id":"sp-a"}]"#.into(),
                ["event-seq", ..] => r#"{"seq":7,"keys":[]}"#.into(),
                _ => "{}".into(),
            })
        })
    });
    let effects = Effects { world: spira_runtime::world::World { lc_socket: socket, run_dir: dir.path().to_path_buf(), ..Default::default() }, ..Default::default() };

    let probe = runtime::EffectSpec::probe(task::OBSERVE, "", 10_000);
    let snap: Snapshot = serde_json::from_str(&effects.run(&probe.key, &probe).unwrap()).unwrap();
    let write = runtime::EffectSpec::keyed(task::WRITE, "export", snap.render_sha.clone(), 30_000);
    assert_eq!(effects.run(&write.key, &write), Ok(snap.render_sha.clone()));
    assert_eq!(task::sha_hex(&std::fs::read(wiki.join(task::REL)).unwrap()), snap.render_sha);
}
