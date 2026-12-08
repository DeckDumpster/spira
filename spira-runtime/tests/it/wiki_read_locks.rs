//! The wiki reads run under a deadline that SIGKILLs git, so none may hold `.git/index.lock`.

use spira_runtime::watchers::brain_dirty::Snapshot;
use spira_runtime::world::World;
use testkit::{git, IndexTouch, TempDir};

#[test_id(tj83hxn)]
#[test]
fn the_brain_dirty_read_of_a_stale_wiki_neither_takes_the_index_lock_nor_rewrites_the_index() {
    let wiki = TempDir::new("wiki-read-lock");
    git(&wiki, &["init", "-q"]);
    std::fs::write(wiki.join("tracked.md"), "t\n").unwrap();
    git(&wiki, &["add", "."]);
    git(&wiki, &["commit", "-q", "-m", "seed"]);
    std::fs::write(wiki.join("new.md"), "n\n").unwrap();
    let control = testkit::index_touch_by(&wiki, "tracked.md", || {
        git(&wiki, &["status", "--porcelain"]);
    });
    assert_eq!(
        control,
        IndexTouch {
            took_lock: true,
            rewrote_index: true
        },
        "the probe must see a plain status take the lock"
    );

    let world = World {
        wiki: wiki.to_path_buf(),
        ..World::default()
    };
    let read = testkit::index_touch_by(&wiki, "tracked.md", || {
        let snap: Snapshot = serde_json::from_str(&world.brain_dirty_snapshot().unwrap()).unwrap();
        assert_eq!(
            snap.dirty
                .iter()
                .map(|(p, _)| p.as_str())
                .collect::<Vec<_>>(),
            ["new.md"]
        );
    });
    assert_eq!(
        read,
        IndexTouch {
            took_lock: false,
            rewrote_index: false
        }
    );
}
