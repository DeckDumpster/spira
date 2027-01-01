//! `work issue` through the built `work` client and a served store, with a stand-in for gh.

use std::path::{Path, PathBuf};

use testkit::filing_store::FilingStore;

const GH: &str = r#"#!/bin/sh
case "$2" in
  repos/acme/app/issues/3) printf 'Broken thing [open]\nOWNER\nsomeone\nIt breaks.\n' ;;
  repos/acme/app/issues/3/comments*) echo "other (NONE): me too, says $0" ;;
  *) echo "unexpected $*" >&2; exit 1 ;;
esac
"#;

/// Where `program` goes in `home`'s pinned tools: on the service's `PATH`, outside the release.
fn pinned(home: &Path, program: &str) -> PathBuf {
    let bin = home.join(".local/lib/spira-env/bin");
    // A Mac's fixture links the host's folder here; writing through the link would change it.
    if let Ok(host) = std::fs::read_link(&bin) {
        std::fs::remove_file(&bin).unwrap();
        std::fs::create_dir(&bin).unwrap();
        for tool in std::fs::read_dir(host).unwrap().flatten() {
            if tool.file_name() != program {
                std::os::unix::fs::symlink(tool.path(), bin.join(tool.file_name())).unwrap();
            }
        }
    }
    std::fs::create_dir_all(&bin).unwrap();
    bin.join(program)
}

/// What `work issue '#3'` answers with `spira.gh` set to `key` and `program` on `PATH`.
fn read_issue(key: &str, program: &str) {
    let store = FilingStore::serving("issue", &[("SPIRA_GH", key)]);
    let stand_in = pinned(&store.dir().join("home"), program);
    testkit::write_exe(&stand_in, GH);
    let repo = store.dir().join("repo");
    testkit::git(&repo, &["init", "-q", "-b", "main"]);
    let origin = "https://github.com/acme/app.git";
    testkit::git(&repo, &["remote", "add", "origin", origin]);
    let made = store.ok(&[
        "content",
        "create",
        "An item",
        "--silent",
        "-l",
        "repo:demo",
    ]);
    let id = made.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);

    let out = store
        .command(Path::new(&testkit::bin_exe("work")))
        .args(["issue", "#3"])
        .env("SPIRA_WORK_BEAD_ID", &id)
        .env("SPIRA_RUNE", "builder")
        .output()
        .expect("work runs");
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    assert!(out.status.success(), "{said}");
    let comment = format!("me too, says {}", stand_in.display());
    for part in ["Broken thing [open]", "It breaks.", &comment] {
        assert!(said.contains(part), "{part} not in {said}");
    }
}

#[test_id(tw4nk8r)]
#[test]
fn an_empty_gh_key_reads_the_issue_and_its_comments_through_the_gh_on_path() {
    read_issue("", "gh");
}

#[test_id(tm3xv6d)]
#[test]
fn a_named_gh_program_reads_the_issue_and_its_comments() {
    read_issue("stand-in-gh", "stand-in-gh");
}

#[test_id(th7wq3n)]
#[test]
fn a_stand_in_leaves_a_linked_host_tool_folder_as_it_was() {
    let dir = testkit::TempDir::new("issue-linked-tools");
    let (host, env) = (dir.join("host"), dir.join("home/.local/lib/spira-env"));
    std::fs::create_dir_all(&host).unwrap();
    std::fs::create_dir_all(&env).unwrap();
    testkit::write_exe(host.join("gh"), "host gh");
    testkit::write_exe(host.join("other"), "host other");
    std::os::unix::fs::symlink(&host, env.join("bin")).unwrap();

    testkit::write_exe(pinned(&dir.join("home"), "gh"), GH);

    let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
    assert_eq!(read(host.join("gh")), "host gh");
    assert_eq!(read(env.join("bin/other")), "host other");
}
