//! The write verbs, through the entry the binary uses, against a real broker.

#[macro_use]
extern crate spira_test_id;

use spira_pub::report::Bus;
use spira_pub::topics::DENY_LIST;
use test_registry::cli::{run_seeded, HOLD_KEY, PATH_KEY};
use testkit::broker::Broker;

#[test_id(t70bfru)]
#[test]
fn a_write_that_changes_the_deny_list_publishes_it_and_one_that_does_not_publishes_nothing() {
    let broker = Broker::up();
    let dir = testkit::TempDir::new("test-registry-publish");
    let path = dir.join("registry.db").display().to_string();
    let call = |now: i64, line: &str| {
        let cfg = |k: &str| -> Result<String, String> {
            Ok(match k {
                PATH_KEY => path.clone(),
                HOLD_KEY => "600".into(),
                _ => "1".into(),
            })
        };
        let argv: Vec<String> = line.split(' ').map(str::to_string).collect();
        let o = run_seeded(
            &argv,
            now,
            &cfg,
            &|p| test_registry::open(p),
            &|_| Err("no stamp here".into()),
            &|| Ok(1),
            &Bus::At(broker.socket().to_path_buf()),
        );
        assert_eq!((o.code, o.stderr.as_str()), (0, ""), "{line}: {}", o.stdout);
    };
    let published = || broker.retained(DENY_LIST);

    call(100, "list");
    call(100, "clear-landed --bead sp-none --actor a");
    assert_eq!(
        published(),
        vec![],
        "a verb that left the list as it was says nothing"
    );

    call(
        100,
        "disable --test test:t0aaaaa --bead sp-a --reason r --actor a",
    );
    let disabled = published();
    assert_eq!(disabled.len(), 1, "{disabled:?}");

    call(101, "repoint --from sp-a --to sp-b --actor a");
    let repointed = published();
    assert_ne!(
        repointed, disabled,
        "a row's new owner is a change to the list"
    );

    call(102, "activate --test test:t0aaaaa --reason r --actor a");
    assert_ne!(published(), repointed);
}
