//! What Spira tells the agent reaches the saga: a session run through the hook commands dwarf
//! registers, with a stand-in that runs them as Claude Code does.

use std::collections::BTreeMap;

use dwarf::session::{RealLauncher, SessionSpec, Stop, WallClock};
use saga::{Body, Told2Agent};
use testkit::TempDir;

#[test_id(t1rmujo)]
#[test]
fn mail_an_amendment_and_a_fence_refusal_are_from_spira_entries_between_their_calls() {
    let d = TempDir::new("dwarf-from-spira");
    let inbox = d.join("mail/dwarf-sp-x");
    for folder in ["new", "cur", "tmp"] {
        std::fs::create_dir_all(inbox.join(folder)).unwrap();
    }
    std::fs::write(
        inbox.join("new/1.msg"),
        "From: Operator <op@spira>\nSubject: s\n\nAlso cover the empty case.\n",
    )
    .unwrap();
    std::fs::write(
        d.join("amendment.json"),
        r#"{"id":"am-1f","state":"pending","amender":"concierge","text":"Name it saga."}"#,
    )
    .unwrap();
    std::fs::write(d.join("task"), "work").unwrap();
    // The fences read their call through the release's adapter.
    let adapter = testkit::bin_exe("saga-adapter");
    let bin = adapter.parent().unwrap();
    let home = testkit::manifest_dir().join("../spira");
    let settings = dwarf::run::dwarf_settings(&home, d.path(), None, false, None, None, None);
    let env = BTreeMap::from(
        [
            (
                "PATH",
                format!("{}:{}", std::env::var("PATH").unwrap(), bin.display()),
            ),
            ("HOME", d.path().display().to_string()),
            ("SPIRA_MAIL", d.join("mail").display().to_string()),
            ("BEAD_ID", "sp-x".to_string()),
            ("SPIRA_DWARF", "builder".to_string()),
            ("AMEND_DIR", inbox.join("amend").display().to_string()),
            ("AMENDMENT", d.join("amendment.json").display().to_string()),
        ]
        .map(|(k, v)| (k.to_string(), v)),
    );
    let stand_in = testkit::manifest_dir().join("../saga-claude/tests/fixtures/stand-in-claude.py");
    let spec = SessionSpec {
        prog: "python3".into(),
        args: vec![
            "-I".into(),
            stand_in.display().to_string(),
            "--settings".into(),
            settings,
        ],
        stdin_file: d.join("task"),
        log: d.join("sp-x.log"),
        cwd: d.path().to_path_buf(),
        env,
        timeout: None,
        halted: None,
        boxed: None,
    };
    let saga_path = saga::saga_path(&spec.log);
    let mut pump = saga_claude::Pump::new(spec.log.clone(), saga_path.clone());
    let rc = RealLauncher.run_on(&spec, &Stop::default(), &WallClock::default());
    let delivered = 1_000;
    pump.step(delivered, true).unwrap();
    let log = std::fs::read_to_string(&spec.log).unwrap();
    assert_eq!(rc, 0, "{log}");

    let saga = saga::read_attempt(&saga_path, "=== spira attempt")
        .unwrap()
        .unwrap();
    let story: Vec<String> = saga
        .iter()
        .filter_map(|e| match &e.body {
            Body::CallStarted { id, .. } => Some(format!("start {id}")),
            Body::CallEnded { id, outcome, .. } => Some(format!("end {id} {outcome:?}")),
            Body::FromSpira { kind, text } => {
                assert_eq!(e.at, delivered, "the delivery time");
                let said = match kind {
                    Told2Agent::Mail => "Also cover the empty case.",
                    Told2Agent::Amendment => "Name it saga.",
                    Told2Agent::Refusal => "may not run bd/bdq directly",
                };
                assert!(text.contains(said), "{kind:?}: {text}");
                Some(format!("{kind:?}"))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        story,
        [
            "start mailed",
            "Mail",
            "end mailed Done",
            "start amended",
            "Amendment",
            "end amended Refused",
            "start fenced",
            "Refusal",
            "end fenced Refused",
        ],
        "{log}"
    );
}
