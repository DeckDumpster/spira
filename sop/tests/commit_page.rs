//! The shelf page commit, against a real git checkout.

#[macro_use]
extern crate spira_test_id;
use testkit::{git, IndexTouch, TempDir};

fn wiki(tag: &str) -> TempDir {
    let wiki = TempDir::new(tag);
    git(&wiki, &["init", "-q", "-b", "main"]);
    git(&wiki, &["config", "user.name", "t"]);
    git(&wiki, &["config", "user.email", "t@t"]);
    std::fs::write(wiki.join("shelf.md"), "seed\n").unwrap();
    git(&wiki, &["add", "."]);
    git(&wiki, &["commit", "-q", "-m", "seed"]);
    wiki
}

#[test_id(tjah1xm)]
#[test]
fn committing_an_unchanged_stale_page_neither_takes_the_index_lock_nor_rewrites_the_index() {
    let wiki = wiki("sop-status-lock");
    let page = wiki.join("shelf.md").display().to_string();
    let control = testkit::index_touch_by(&wiki, "shelf.md", || {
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

    let read = testkit::index_touch_by(&wiki, "shelf.md", || {
        assert_eq!(sop::real::commit_page(&page, "s"), Ok(None));
    });
    assert_eq!(
        read,
        IndexTouch {
            took_lock: false,
            rewrote_index: false
        }
    );
}

#[test_id(tfhzl66)]
#[test]
fn a_changed_page_is_committed_under_the_subject() {
    let wiki = wiki("sop-commit-changed");
    let page = wiki.join("shelf.md").display().to_string();
    std::fs::write(&page, "changed\n").unwrap();
    let said = sop::real::commit_page(&page, "regenerate shelf")
        .unwrap()
        .unwrap();
    assert!(said.starts_with("sop: committed "), "{said}");
    assert_eq!(
        git(&wiki, &["log", "-1", "--format=%s"]),
        "regenerate shelf"
    );
    assert_eq!(git(&wiki, &["status", "--porcelain"]), "");
}
