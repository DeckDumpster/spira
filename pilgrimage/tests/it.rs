//! A finished walk's request, sent by the real `mail` and judged by its lint.

#[macro_use]
extern crate spira_test_id;

use pilgrimage::{Mail, Walks};
use testkit::filing_store::FilingStore;

#[test_id(tpq7m2d)]
#[test]
fn both_forms_of_a_finished_walks_request_are_delivered_naming_the_feature() {
    let box_ = testkit::TempDir::new("pilgrimage-mail");
    let mail = box_.path().join("mail");
    let kinds = testkit::manifest_dir().join("../spira/mail/kinds");
    let store = FilingStore::serving(
        "pilgrimage-mail",
        &[
            ("SPIRA_MAIL", &mail.to_string_lossy()),
            ("SPIRA_MAIL_KINDS", &kinds.to_string_lossy()),
        ],
    );
    let release = store.dir().join("release");
    std::os::unix::fs::symlink(testkit::bin_exe("mail"), release.join("bin/mail")).unwrap();
    let _env = testkit::env(&[
        (spira_config::process::TOML_ENV, store.toml().to_str()),
        (spira_config::RELEASE_ENV, release.to_str()),
        ("SPIRA_MAIL_LINT_CONSIDERED", None),
    ]);
    let walks = Walks::new(
        &box_.path().join("run"),
        spira_config::process::metrics_sink("spira-pilgrimage"),
        100,
    );
    // Ids of the length the lint reads as ids.
    let item = |id: &str, title: &str| {
        store.ok(&[
            "content",
            "create",
            title,
            "--id",
            id,
            "--silent",
            "-l",
            "repo:demo",
        ]);
        walks.start(id, 50).unwrap();
        id.to_string()
    };
    let clean = item("sp-shared", "Pilgrimage: Sharing cards with friends");
    walks.finish(&clean, &[]).unwrap();
    let missed = item("sp-trades", "Pilgrimage: Trading decks");
    // Steps reach the request as the pilgrim wrote them: an id with little around it, too.
    let steps = ["sp-abcd".to_string(), "open it\nsee sp-wxyz".to_string()];
    walks.finish(&missed, &steps).unwrap();

    let sent = walks.send_pending(&Mail);
    assert!(sent.iter().all(Result::is_ok), "{sent:#?}");
    let delivered: Vec<String> = std::fs::read_dir(mail.join("concierge/new"))
        .unwrap()
        .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
        .collect();
    assert_eq!(delivered.len(), 2, "{delivered:#?}");
    for (title, id) in [
        ("Pilgrimage: Sharing cards with friends", &clean),
        ("Pilgrimage: Trading decks", &missed),
    ] {
        let said = delivered
            .iter()
            .find(|m| m.contains(&format!("pilgrimage report {id} clean")))
            .unwrap_or_else(|| panic!("no request for {id}: {delivered:#?}"));
        let subject = said.lines().find(|l| l.starts_with("Subject: ")).unwrap();
        assert!(subject.contains(title), "{subject}");
    }
}
