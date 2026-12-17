use super::Content;
use crate::callers::world::World;
use spira_test_id::test_id;

fn unanswered(stderr: &str) -> bool {
    stderr.contains("is not a composed verb") || stderr.contains("unknown caller verb")
}

/// A listed verb is fed to what serves it: routing alone accepts a table entry with no arm.
#[test_id(trha3mq)]
#[test]
fn every_listed_verb_has_a_handler_behind_it() {
    let _env = testkit::env_read();
    let world = World::new();
    let content = Content::default();
    let argv = |v: &str| vec![v.to_string()];
    let stored = |v: &str| {
        let no_run_dir = || Err("no run dir here".to_string());
        crate::control::served::dispatch_on(
            &world.store,
            &argv(v),
            &no_run_dir,
            &crate::control::served::Wall,
        )
    };
    let composed = |v: &str| {
        let (mut m, mut bd) = (&world, &world);
        crate::composed::run(
            &argv(v),
            crate::composed::Ports {
                m: &mut m,
                bd: &mut bd,
                content: &content,
                stdin: &mut || Ok(String::new()),
                run_dir: &|| Err("no run dir here".to_string()),
                now: 0,
                caller: &Default::default(),
            },
        )
    };
    let caller = |v: &str| crate::callers::run(v, &[], &mut &world);

    for v in crate::verbs() {
        use crate::control::served::{route, Route};
        if matches!(route(v), Some(Route::Store | Route::Sections)) {
            let (_, out) = stored(v).unwrap_or_else(|| panic!("{v}: not served from a store"));
            assert!(!out.contains("is not a control-store verb"), "{v}: {out}");
        }
        let answers = [
            crate::composed::is_served(v).then(|| composed(v)),
            crate::callers::is_verb(v).then(|| caller(v)),
        ];
        for a in answers.into_iter().flatten() {
            assert!(!unanswered(&a.stderr), "{v}: {}", a.stderr);
        }
    }
    assert!(unanswered(&composed("no-such-verb").stderr));
    assert!(unanswered(&caller("no-such-verb").stderr));
    assert!(stored("no-such-verb").is_none());
}
