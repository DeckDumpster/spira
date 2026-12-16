//! `work submit` and `work issue-match`, served: a tip of an item naming its issue's images is
//! held, one pass is filed for it, and only that pass's verdict moves it.

use std::path::Path;
use std::process::{Command, Output};

use testkit::filing_store::FilingStore;

const IMAGE: &str = "https://github.com/user-attachments/assets/1a2b";

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn demo(tag: &str) -> FilingStore {
    let store = FilingStore::serving(tag, &[("SPIRA_RUNES", r#"["builder","issue-match"]"#)]);
    let repo = store.dir().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("base"), "base\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    git(&repo, &["update-ref", "refs/remotes/local/main", "HEAD"]);
    // Lint is not under test: the fixture's repository has nothing to compile.
    testkit::write_exe(
        store.dir().join("release/bin/testenv"),
        "#!/bin/sh\nexit 0\n",
    );
    store
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn work(store: &FilingStore, bead: &str, args: &[&str]) -> Output {
    store
        .command(&testkit::bin_exe("spira-lc"))
        .args(["work", bead])
        .args(args)
        .output()
        .expect("spira-lc runs")
}

/// A claimed item of `body`, filed from an operator's issue, with one commit on its own branch.
fn submitted(store: &FilingStore, title: &str, body: &str) -> (String, String) {
    let out = store.ok(&[
        "content",
        "create",
        title,
        "--silent",
        "-d",
        body,
        "-l",
        "repo:demo,plan",
        "--external-ref",
        &format!("github:o/r#{}", title.len()),
    ]);
    let item = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    store.ok(&[
        "event",
        "bead",
        &item,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "builder",
        "--kind",
        r#"{"Claim":{"holder":"builder","lease_until":4102444800,"persona":"builder"}}"#,
    ]);
    let repo = store.dir().join("repo");
    git(
        &repo,
        &[
            "checkout",
            "-q",
            "-B",
            title.split(' ').next().unwrap(),
            "main",
        ],
    );
    std::fs::write(repo.join(&item), "change\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &["commit", "-q", "-m", &format!("{item}: the change")],
    );
    let tip = git(&repo, &["rev-parse", "HEAD"]);
    let out = work(
        store,
        &item,
        &["submit", "--tip", &tip, "--actor", "builder"],
    );
    assert!(out.status.success(), "{}", said(&out));
    (item, tip)
}

fn row(store: &FilingStore, id: &str) -> serde_json::Value {
    let out = store.ok(&["list", "--ids", id]);
    let rows: serde_json::Value = serde_json::from_str(&out).expect("json");
    rows[0].clone()
}

fn passes(store: &FilingStore) -> Vec<serde_json::Value> {
    let out = store.ok(&["content", "list", "--all", "--limit", "0", "--json"]);
    let all: Vec<serde_json::Value> =
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list");
    all.into_iter()
        .filter(|b| {
            b["labels"]
                .as_array()
                .is_some_and(|l| l.iter().any(|l| l == "issue-match"))
        })
        .collect()
}

#[test_id(t2n16dm)]
#[test]
fn submitting_a_tip_files_one_match_pass_only_for_an_item_naming_an_image() {
    let store = demo("issue-match-filed");
    let (plain, _) = submitted(&store, "words only", "The page, in words.");
    assert!(passes(&store).is_empty(), "{:?}", passes(&store));
    assert_eq!(row(&store, &plain)["state"], "SUBMITTED");
    assert!(!row(&store, &plain).to_string().contains("issue-match"));

    let (item, tip) = submitted(&store, "shown page", &format!("The page\n![view]({IMAGE})"));
    let filed = passes(&store);
    assert_eq!(filed.len(), 1, "{filed:?}");
    let body = filed[0]["description"].as_str().unwrap();
    assert!(
        body.contains(&format!("Item: {item}")) && body.contains(&tip),
        "{body}"
    );
    assert!(row(&store, &item)["holds"]
        .to_string()
        .contains("issue-match"));

    let again = work(
        &store,
        &item,
        &["submit", "--tip", &tip, "--actor", "builder"],
    );
    assert!(again.status.success(), "{}", said(&again));
    assert_eq!(passes(&store).len(), 1);
}

#[test_id(tokn0ku)]
#[test]
fn a_difference_returns_the_item_with_the_list_and_a_miscount_is_refused() {
    let store = demo("issue-match-differs");
    let (item, tip) = submitted(&store, "shown page", &format!("The page\n![view]({IMAGE})"));
    let pass = passes(&store)[0]["id"].as_str().unwrap().to_string();
    let dir = store
        .dir()
        .join(format!("run/shots/match.{item}.a-390/{tip}"));
    std::fs::create_dir_all(&dir).unwrap();
    let render = dir.join("a-390.png");
    std::fs::write(&render, "png").unwrap();
    let render = render.display();
    let rows = format!(
        "image 1 | {render} | the title is left\nimage 1 | {render} | the button is blue\n"
    );
    let say = |n: &str| {
        work(
            &store,
            &pass,
            &[
                "issue-match",
                "differences",
                n,
                "--stdin",
                &rows,
                "--actor",
                "issue-match",
            ],
        )
    };
    let short = say("1");
    assert_eq!(short.status.code(), Some(3), "{}", said(&short));
    assert_eq!(row(&store, &item)["state"], "SUBMITTED");

    let listed = say("2");
    assert!(listed.status.success(), "{}", said(&listed));
    assert_eq!(row(&store, &item)["state"], "REWORK");
    let shown = store.ok(&["content", "show", &item, "--json"]);
    assert!(shown.contains("the button is blue"), "{shown}");
}

/// The verbs a branch with no `work submit` behind it arrives by: the queue's submit and the
/// landing pass's re-tip.
#[test_id(tossvgd)]
#[test]
fn a_tip_taken_by_a_served_verb_is_held_for_its_images() {
    let store = demo("issue-match-served");
    let out = store.ok(&[
        "content",
        "create",
        "shown page",
        "--silent",
        "-d",
        &format!("![view]({IMAGE})"),
        "-l",
        "repo:demo,plan",
        "--external-ref",
        "github:o/r#7",
    ]);
    let item = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    let (first, second) = ("a".repeat(40), "b".repeat(40));
    store.ok(&["certify", &item, &first, "submit", "queue-submit", "queue"]);
    assert_eq!(row(&store, &item)["tip"], first);
    assert!(row(&store, &item)["holds"]
        .to_string()
        .contains("issue-match"));
    store.ok(&["resubmit-submitted", &item, &second, "landing-pass"]);
    assert_eq!(row(&store, &item)["tip"], second);
    assert!(row(&store, &item)["holds"]
        .to_string()
        .contains("issue-match"));

    assert!(passes(&store).is_empty(), "the verb filed nothing itself");
    for _ in 0..2 {
        let filed = work(
            &store,
            &item,
            &["issue-match", "file", "--actor", "reconciler"],
        );
        assert!(filed.status.success(), "{}", said(&filed));
        assert_eq!(passes(&store).len(), 1);
    }
}

#[test_id(t5pohmy)]
#[test]
fn filing_again_files_a_new_pass_however_recently_the_last_was_filed() {
    let store = demo("issue-match-again");
    let (item, _) = submitted(&store, "shown page", &format!("The page\n![view]({IMAGE})"));
    let first = passes(&store)[0]["id"].as_str().unwrap().to_string();
    let again = || {
        let out = work(
            &store,
            &item,
            &["issue-match", "file", "--again", "--actor", "concierge"],
        );
        assert!(out.status.success(), "{}", said(&out));
        said(&out)
    };
    for count in [2, 3] {
        let told = again();
        let filed = passes(&store);
        assert_eq!(filed.len(), count, "{told}");
        assert!(
            filed
                .iter()
                .any(|p| p["id"] != first && told.contains(p["id"].as_str().unwrap())),
            "{told}"
        );
    }

    for pass in passes(&store) {
        let id = pass["id"].as_str().unwrap().to_string();
        let dropped = store
            .command(&store.dir().join("release/spira/bead.sh"))
            .args(["drop", &id, "--reason", "finished for the test"])
            .output()
            .expect("bead.sh runs");
        assert!(dropped.status.success(), "{}", said(&dropped));
        store.close_content_row(&id);
    }
    again();
    assert_eq!(passes(&store).len(), 4);
}

/// `show` through the served verb, the registry and a real checkout: the branch holds a slash and
/// the folder link lists its pages. The forge is the checkout itself, under the forge's push URL.
#[test_id(trxs0zq)]
#[test]
fn show_lists_the_pages_of_a_linked_folder_from_the_repositorys_own_checkout() {
    let store = demo("issue-match-sources");
    let repo = store.dir().join("repo");
    git(&repo, &["checkout", "-q", "-b", "design/system"]);
    std::fs::create_dir_all(repo.join("docs/system/data")).unwrap();
    for file in ["cube.html", "card.html", "parts.js", "data/x.html"] {
        std::fs::write(repo.join("docs/system").join(file), file).unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "design"]);
    git(&repo, &["checkout", "-q", "main"]);
    let here = repo.display().to_string();
    let forge = "https://github.com/o/r.git";
    git(&repo, &["remote", "add", "origin", &here]);
    git(&repo, &["remote", "set-url", "--push", "origin", forge]);
    let body = "![view](https://images.invalid/view.png)\n\n\
                [source](https://github.com/o/r/tree/design/system/docs/system)";
    submitted(&store, "shown page", body);
    let pass = passes(&store)[0]["id"].as_str().unwrap().to_string();

    let args = ["issue-match", "show", "--actor", "issue-match"];
    let out = work(&store, &pass, &args);
    assert!(out.status.success(), "{}", said(&out));
    let shown = said(&out);
    let base = "https://github.com/o/r/blob/design/system/docs/system";
    for page in ["card.html", "cube.html"] {
        assert!(shown.contains(&format!("### {base}/{page}")), "{shown}");
    }
    assert!(
        !shown.contains("parts.js") && !shown.contains("x.html"),
        "{shown}"
    );
}

/// The Markdown beside linked source is what says where the mock stands in for the product, so
/// `show` prints it whether the issue links the folder or a page in it.
#[test_id(t47wkow)]
#[test]
fn show_prints_the_markdown_held_beside_a_linked_folder_or_page() {
    let store = demo("issue-match-stand-ins");
    let repo = store.dir().join("repo");
    git(&repo, &["checkout", "-q", "-b", "design/system"]);
    std::fs::create_dir_all(repo.join("docs/system/data")).unwrap();
    for (file, text) in [
        ("index.html", "<p>page</p>"),
        ("api-gaps.md", "# Gaps\n\n9. The count is invented.\n"),
        ("data/deeper.md", "held deeper\n"),
    ] {
        std::fs::write(repo.join("docs/system").join(file), text).unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "design"]);
    git(&repo, &["checkout", "-q", "main"]);
    let here = repo.display().to_string();
    let forge = "https://github.com/o/r.git";
    git(&repo, &["remote", "add", "origin", &here]);
    git(&repo, &["remote", "set-url", "--push", "origin", forge]);

    for (title, link) in [
        ("folder page", "tree/design/system/docs/system"),
        (
            "file shown page",
            "blob/design/system/docs/system/index.html",
        ),
    ] {
        let body = format!(
            "![view](https://images.invalid/view.png)\n\n[source](https://github.com/o/r/{link})"
        );
        let (item, _) = submitted(&store, title, &body);
        let pass = passes(&store)
            .into_iter()
            .find(|p| p["description"].as_str().unwrap().contains(&item))
            .expect("a pass");
        let args = ["issue-match", "show", "--actor", "issue-match"];
        let out = work(&store, pass["id"].as_str().unwrap(), &args);
        assert!(out.status.success(), "{}", said(&out));
        let shown = said(&out);
        let gaps = "### https://github.com/o/r/blob/design/system/docs/system/api-gaps.md\n\
                    # Gaps\n\n9. The count is invented.";
        assert!(shown.contains(gaps), "{link}: {shown}");
        assert!(!shown.contains("held deeper"), "{link}: {shown}");
    }
}
