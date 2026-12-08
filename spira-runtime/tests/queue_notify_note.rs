//! `queue.step.notify` and `publish.notify` on a real `Effects`, delivering through the `note`
//! kind's lint into a maildir. Its own binary because it edits `SPIRA_TOML`.

#[macro_use]
extern crate spira_test_id;

use std::sync::Arc;

use runtime::host::EffectRunner;
use runtime::EffectSpec;
use serde_json::json;
use spira_runtime::tasks::a::{publish, queue_step};
use spira_runtime::Effects;

const FAILURE: &str = "Synthetic Git push failure.";

fn the_notice_is_delivered(effect: &str) {
    let dir = testkit::TempDir::new("queue-notify-note");
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[("SPIRA_MAIL_SESSION_MAILBOX", "session-box")],
    );
    let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
    let root = dir.path().join("mail").display().to_string();
    let kinds = testkit::manifest_dir()
        .join("../spira/mail/kinds")
        .display()
        .to_string();
    let source = |key: &str| {
        Ok(match key {
            "SPIRA_MAIL" => root.clone(),
            "SPIRA_MAIL_KINDS" => kinds.clone(),
            "SPIRA_MAIL_INDEX" => dir.path().join("index").display().to_string(),
            "SPIRA_RUN" => dir.path().join("run").display().to_string(),
            "SPIRA_LOOM_BUDGET_MS" | "SPIRA_MAIL_REPEAT_WINDOW" | "SPIRA_MAIL_TIDY_FRESH" => {
                "1".into()
            }
            _ => String::new(),
        })
    };
    let env = mail::env::Env::from_config(dir.path().to_path_buf(), &source).unwrap();
    let effects = Effects {
        mail: Some(Arc::new(env)),
        ..Default::default()
    };
    let input = json!({"repo": "demo", "subject": "Synthetic publish push failed", "body": FAILURE});
    let spec = EffectSpec::keyed(effect, "k", input.to_string(), 10_000);

    let delivered = spira_config::process::with_fresh(|| effects.run(&spec.key, &spec))
        .unwrap()
        .unwrap_or_else(|e| panic!("{effect}: {e}"));

    let delivered = std::path::PathBuf::from(delivered);
    assert!(
        delivered.starts_with(dir.path().join("mail/session-box")),
        "{delivered:?}"
    );
    let sent = std::fs::read_to_string(delivered).unwrap();
    let (head, body) = sent.split_once("\n\n").unwrap();
    assert!(head.contains("queue <queue@spira>"), "{head}");
    assert!(head.contains("Synthetic publish push failed"), "{head}");
    assert!(head.contains("X-Spira-Kind: note"), "{head}");
    for want in ["## Note", "demo", FAILURE] {
        assert!(body.contains(want), "no {want:?} in {body:?}");
    }
}

#[test_id(t0s8pfy)]
#[test]
fn a_publish_notice_is_delivered_with_its_repository_and_failure() {
    the_notice_is_delivered(publish::NOTIFY);
}

#[test_id(t94ausk)]
#[test]
fn a_queue_step_notice_is_delivered_with_its_repository_and_failure() {
    the_notice_is_delivered(queue_step::NOTIFY);
}
