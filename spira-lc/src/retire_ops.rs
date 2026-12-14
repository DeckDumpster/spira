//! `retire-ops-items`: the one-time end of the items the retired Ops persona left unfinished,
//! run by the first `serve` of the release that retires it.

use std::path::Path;

use crate::callers::{self, Answer, Bd, Machine, APPLIED, CANNOT_TELL, REFUSED};
use crate::composed::Content;

pub const VERB: &str = "retire-ops-items";
const REASON: &str = "Ops retired";
/// Left in the run directory once every item is ended, so no later start looks again.
const DONE_MARKER: &str = "ops-retired";

/// `retire-ops-items [--actor <name>]` — every unfinished item carrying the incident label and no
/// persona's claim label is dropped.
///
/// Exit: 0 none left · 2 cannot tell · 3 an item was refused.
pub fn run(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd, content: &dyn Content) -> Answer {
    let actor = match args {
        [] => VERB,
        [flag, actor] if flag == "--actor" && !actor.is_empty() => actor,
        _ => return callers::usage("retire-ops-items [--actor <name>]"),
    };
    let ids = match unfinished(m, content) {
        Ok(ids) => ids,
        Err(e) => {
            return Answer {
                code: CANNOT_TELL,
                stderr: format!("spira-lc {VERB}: {e}\n"),
                ..Default::default()
            }
        }
    };
    let (mut lines, mut errors, mut owed) = (Vec::new(), String::new(), Vec::new());
    let mut code = APPLIED;
    for id in &ids {
        let answer = callers::drop_releasing_dependents(id, REASON, actor, m, bd);
        if answer.code == APPLIED {
            lines.push(format!("dropped {id}"));
            owed.extend(answer.owed.iter().cloned());
        } else {
            code = REFUSED;
            errors.push_str(&answer.stderr);
        }
    }
    lines.push(format!("{VERB}: {} item(s) dropped", lines.len()));
    let mut ans = Answer::out(code, lines.join("\n"));
    ans.stderr = errors;
    ans.owed = owed.into();
    ans
}

/// Every label a shipped persona claims by, less the `shared` ones. A persona whose labels do not
/// resolve refuses the whole answer: an empty one would leave its items unprotected.
pub fn claim_labels(home: &Path, shared: &[String]) -> Result<Vec<String>, String> {
    let runes = spira_config::runes::rune_names(home);
    if runes.is_empty() {
        return Err("no persona is shipped, so no claim label can be read".into());
    }
    let mut labels = Vec::new();
    for rune in &runes {
        let p = spira_config::runes::rune_predicate(home, rune).map_err(|e| e.to_string())?;
        labels.extend(
            p.labels
                .split(',')
                .map(str::to_string)
                .filter(|l| !l.is_empty() && !shared.contains(l)),
        );
    }
    Ok(labels)
}

/// The live items of the retired lane, in id order.
fn unfinished(m: &mut dyn Machine, content: &dyn Content) -> Result<Vec<String>, String> {
    let incident = content.incident_label()?;
    if incident.is_empty() {
        return Err("no incident label is set, so no item can be told from another".into());
    }
    let live: std::collections::BTreeSet<String> =
        spira_lc::list_pages(&["--live"], |a| m.call(a))?
            .iter()
            .map(|r| callers::s(r, "bead_id"))
            .collect();
    if live.is_empty() {
        return Ok(Vec::new());
    }
    let claimed = content.persona_labels()?;
    let listed = content
        .read(
            &[
                "list", "--label", &incident, "--all", "--limit", "0", "--json",
            ]
            .map(String::from),
        )
        .map_err(|e| format!("the labelled items are unreadable: {}", e.text))?;
    let rows: Vec<serde_json::Value> = serde_json::from_str(listed.trim())
        .map_err(|e| format!("the labelled items are unreadable: {e}"))?;
    let mut ids: Vec<String> = rows
        .iter()
        .filter(|r| {
            r["labels"].as_array().is_some_and(|labels| {
                !labels
                    .iter()
                    .filter_map(|l| l.as_str())
                    .any(|l| claimed.iter().any(|c| c == l))
            })
        })
        .map(|r| callers::s(r, "id"))
        .filter(|id| live.contains(id))
        .collect();
    ids.sort();
    Ok(ids)
}

/// Runs `pass` unless an earlier one ended with nothing left; a failed one is tried again at the
/// next start.
pub fn once(run_dir: &Path, pass: impl FnOnce() -> Answer) -> Option<Answer> {
    let marker = run_dir.join(DONE_MARKER);
    if marker.exists() {
        return None;
    }
    let mut answer = pass();
    if answer.code == APPLIED {
        if let Err(e) = std::fs::write(&marker, &answer.stdout) {
            answer
                .stderr
                .push_str(&format!("spira-lc {VERB}: {}: {e}\n", marker.display()));
        }
    }
    Some(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tzrptgt)]
    #[test]
    fn a_persona_whose_claim_label_does_not_resolve_refuses_rather_than_protects_nothing() {
        let home = testkit::TempDir::new("retire-ops-labels");
        std::fs::create_dir(home.join("runes")).unwrap();
        let rune = home.join("runes/mender.rune");
        std::fs::write(&rune, "RUNE_LABELS=spira,mender-failure\n").unwrap();
        let shared = ["spira".to_string()];
        assert_eq!(
            claim_labels(home.path(), &shared).unwrap(),
            ["mender-failure"]
        );
        std::fs::write(&rune, "RUNE_LABELS=\"$SPIRA_NOWHERE_LABEL\"\n").unwrap();
        let why = claim_labels(home.path(), &shared).unwrap_err();
        assert!(why.contains("SPIRA_NOWHERE_LABEL"), "{why}");
    }

    fn answered(code: i32) -> impl FnOnce() -> Answer {
        move || Answer::out(code, "x".into())
    }

    #[test_id(t6xtdpi)]
    #[test]
    fn a_pass_that_ends_is_not_run_again_and_one_that_fails_is() {
        let dir = testkit::TempDir::new("retire-ops-once");
        assert!(once(dir.path(), answered(CANNOT_TELL)).is_some());
        assert!(once(dir.path(), answered(REFUSED)).is_some());
        assert!(once(dir.path(), answered(APPLIED)).is_some());
        assert!(once(dir.path(), || panic!("run twice")).is_none());
    }
}
