//! Every provisioned alert rule's `runbook` annotation names a runbook the shelf holds.

use std::collections::BTreeMap;

use crate::logic::{self, Report};
use crate::ports::Bd;
use crate::shelf;

pub const ALERTING_DIR: &str = "spira/metrics/grafana/provisioning/alerting";
/// The fence's name, which the gate reads its proof line by.
pub const FENCE: &str = "alert-runbooks";
/// The exit code of "could not judge": never a pass, never a red.
pub const UNJUDGED: i32 = 75;

pub struct Rule {
    pub uid: String,
    pub runbook: Option<String>,
}

/// The rules of the provisioning files `(name, text)`.
pub fn rules(files: &[(String, String)]) -> Result<Vec<Rule>, String> {
    let mut out = Vec::new();
    for (name, text) in files {
        let doc: serde_yaml::Value =
            serde_yaml::from_str(text).map_err(|e| format!("{name}: {e}"))?;
        let groups = doc["groups"].as_sequence();
        for rule in groups
            .into_iter()
            .flatten()
            .flat_map(|g| g["rules"].as_sequence().into_iter().flatten())
        {
            out.push(Rule {
                uid: rule["uid"].as_str().unwrap_or("(no uid)").to_string(),
                runbook: rule["annotations"]["runbook"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string),
            });
        }
    }
    Ok(out)
}

/// One read of the store, so `show`'s resolution of each slug cannot mistake a failed read for
/// a missing runbook.
struct Snapshot {
    raw: String,
    keys: BTreeMap<String, serde_json::Value>,
}

impl Bd for Snapshot {
    fn recall(&self, key: &str) -> Option<String> {
        self.keys.get(key)?.as_str().map(str::to_string)
    }
    fn memories_json(&self) -> Option<String> {
        Some(self.raw.clone())
    }
    fn remember(&self, _: &str, _: &str) -> Result<(), String> {
        Err("the check only reads".to_string())
    }
    fn forget(&self, _: &str) -> bool {
        false
    }
    fn note(&self, _: &str, _: &str) -> bool {
        false
    }
}

fn unjudged(cause: &str) -> Report {
    Report {
        out: Vec::new(),
        err: vec![format!(
            "sop: {FENCE}: cannot read the shelf, so no runbook is judged: {cause}"
        )],
        code: UNJUDGED,
    }
}

fn read(bd: &dyn Bd) -> Result<Snapshot, String> {
    let raw = bd
        .memories_json()
        .ok_or("the content door did not answer")?;
    let held = shelf::parse(&raw).ok_or("the answer did not parse")?;
    // A shelf that can be seen to hold one runbook is one that could show another missing.
    let known = held.keys().next().ok_or("it holds no runbook at all")?;
    if bd.recall(known).is_none() {
        return Err(format!("{known} is listed and cannot be recalled"));
    }
    let keys = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    Ok(Snapshot { raw, keys })
}

/// Judges every rule of `files` against the shelf behind `bd`, resolving a slug as `sop show`
/// does.
pub fn judge(bd: &dyn Bd, files: &[(String, String)]) -> Report {
    let red = |err: Vec<String>| Report {
        out: Vec::new(),
        err,
        code: 1,
    };
    let rules = match rules(files) {
        Ok(r) if r.is_empty() => return red(vec![format!("sop: {FENCE}: no rule found to judge")]),
        Ok(r) => r,
        Err(e) => return red(vec![format!("sop: {FENCE}: {e}")]),
    };
    let shelf = match read(bd) {
        Ok(s) => s,
        Err(e) => return unjudged(&e),
    };
    let faults: Vec<String> = rules
        .iter()
        .filter_map(|r| match &r.runbook {
            None => Some(format!("rule {}: no runbook annotation", r.uid)),
            Some(slug) if logic::show(&shelf, slug).code != 0 => Some(format!(
                "rule {}: runbook {slug} is not on the shelf",
                r.uid
            )),
            Some(_) => None,
        })
        .collect();
    if !faults.is_empty() {
        return red(faults);
    }
    Report {
        out: vec![format!("fence: {FENCE} checked {} rules", rules.len())],
        err: Vec::new(),
        code: 0,
    }
}

/// The alerting directory's files under `tree`.
pub fn files(tree: &std::path::Path) -> Result<Vec<(String, String)>, String> {
    let dir = tree.join(ALERTING_DIR);
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut out = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        if !path.extension().is_some_and(|x| x == "yaml" || x == "yml") {
            continue;
        }
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        out.push((path.display().to_string(), text));
    }
    out.sort();
    Ok(out)
}

/// Whether `base...HEAD` changes the alerting directory of `tree`.
fn touched(tree: &str, base: &str) -> Result<bool, String> {
    // batch-job: one local diff
    let out = spira_config::bounded::bounded_for("git", "60")
        .args(["-C", tree, "diff", "--name-only"])
        .arg(format!("{base}...HEAD"))
        .args(["--", ALERTING_DIR])
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git diff {base}...HEAD: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(!out.stdout.is_empty())
}

/// `sop alert-runbooks --tree <dir> [--base <rev>]`: with a base, the shelf is read only when the
/// diff from it changes the alerting directory.
pub fn main(args: &[String], bd: &dyn Fn() -> Result<Box<dyn Bd>, String>) -> Report {
    let usage = || Report {
        out: Vec::new(),
        err: vec![format!("usage: sop {FENCE} --tree <dir> [--base <rev>]")],
        code: 2,
    };
    let (tree, base) = match args {
        [t, tree] if t == "--tree" => (tree, None),
        [t, tree, b, base] if t == "--tree" && b == "--base" && !base.is_empty() => {
            (tree, Some(base))
        }
        _ => return usage(),
    };
    let found = files(std::path::Path::new(tree)).and_then(|f| {
        let touched = base.map_or(Ok(true), |b| touched(tree, b))?;
        Ok((f, touched))
    });
    match found {
        Err(e) => Report {
            out: Vec::new(),
            err: vec![format!("sop: {FENCE}: {e}")],
            code: UNJUDGED,
        },
        Ok((f, false)) if !f.is_empty() => Report {
            out: vec![format!(
                "fence: {FENCE} checked {} files (0 touched, shelf not read)",
                f.len()
            )],
            err: Vec::new(),
            code: 0,
        },
        Ok((f, _)) => match bd() {
            Ok(bd) => judge(&*bd, &f),
            Err(e) => unjudged(&e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::real::RealBd;
    use spira_store::lc_call::{LcClient, Reply, Transport};
    use std::sync::Arc;
    use std::time::Duration;

    /// A store holding `memories`, or refusing every request.
    struct Store(Result<serde_json::Value, &'static str>);

    impl Transport for Store {
        fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
            let held = self.0.as_ref().map_err(|e| e.to_string())?;
            let (code, out) = match (argv[1].as_str(), argv.get(2)) {
                ("memories", _) => (0, held.to_string()),
                ("recall", Some(key)) => match held[key.as_str()].as_str() {
                    Some(text) => (0, text.to_string()),
                    None => (1, String::new()),
                },
                other => panic!("{other:?}"),
            };
            Ok(Reply {
                code,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    fn judged(store: Store, runbooks: &[(&str, &str)]) -> Report {
        let rules: String = runbooks
            .iter()
            .map(|(uid, slug)| {
                format!("      - uid: {uid}\n        annotations: {{ runbook: {slug} }}\n")
            })
            .collect();
        let file = (
            "r.yaml".to_string(),
            format!("groups:\n  - rules:\n{rules}"),
        );
        let bd = RealBd::over(LcClient::over(Arc::new(store), true)).pausing(|_| {});
        judge(&bd, &[file])
    }

    fn shelf() -> Store {
        let retired = shelf::Retired {
            by: "a".into(),
            at: "t".into(),
            epoch: 1,
            reason: "renamed".into(),
            text: "SYMPTOM: s".into(),
            replaced_by: Some("sop-alarm-held".into()),
        };
        Store(Ok(serde_json::json!({
            "sop-alarm-held": "SYMPTOM: s",
            "retired-sop-alarm-old": retired.to_json(),
        })))
    }

    #[test_id(tuetuyv)]
    #[test]
    fn a_runbook_the_shelf_does_not_hold_fails_naming_each_rule_and_slug() {
        let r = judged(
            shelf(),
            &[
                ("spira-planted", "alarm-planted-not-on-the-shelf"),
                ("spira-fine", "alarm-held"),
                ("spira-other", "alarm-gone"),
            ],
        );
        assert_eq!(r.code, 1);
        assert_eq!(
            r.err,
            [
                "rule spira-planted: runbook alarm-planted-not-on-the-shelf is not on the shelf",
                "rule spira-other: runbook alarm-gone is not on the shelf",
            ]
        );
    }

    #[test_id(t34ww3c)]
    #[test]
    fn every_slug_resolving_passes_and_a_renamed_one_is_followed() {
        let r = judged(shelf(), &[("a", "alarm-held"), ("b", "alarm-old")]);
        assert_eq!((r.code, r.err), (0, Vec::<String>::new()));
        assert_eq!(r.out, ["fence: alert-runbooks checked 2 rules"]);
    }

    #[test_id(tpc7bru)]
    #[test]
    fn a_shelf_that_cannot_be_read_is_a_refusal_naming_the_cause() {
        for (store, cause) in [
            (Store(Err("the socket is gone")), "did not answer"),
            (Store(Ok(serde_json::json!({}))), "no runbook at all"),
        ] {
            let r = judged(store, &[("a", "alarm-held")]);
            assert_eq!(r.code, UNJUDGED);
            assert!(r.out.is_empty());
            assert!(r.err[0].contains(cause), "{:?}", r.err);
        }
    }

    #[test_id(thmba4x)]
    #[test]
    fn a_directory_with_no_rule_is_no_pass() {
        assert_eq!(judged(shelf(), &[]).code, 1);
    }
}
