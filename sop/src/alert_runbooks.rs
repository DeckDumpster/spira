//! Every provisioned alert rule's `runbook` annotation names a runbook the shelf holds.

use std::collections::{BTreeMap, BTreeSet};

use spira_config::gate_input::Input;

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
    /// Every SOP slug a firing label set of the rule can name; empty when it names none.
    pub runbooks: BTreeSet<String>,
    /// A `by label` rule has a query branch whose label sets would fire naming no SOP.
    pub unlabelled_branch: bool,
}

/// The annotation of a rule whose label sets name different SOPs: each branch of its query
/// sets the `runbook` label, so the slugs are read from there.
pub const BY_LABEL: &str = "{{ $labels.runbook }}";

/// The operands of a query's top-level `or`s.
fn branches(expr: &str) -> Vec<&str> {
    let token =
        regex::Regex::new(r#""(?:\\.|[^"\\])*"|[({\[]|[)}\]]|\bor\b"#).expect("a fixed pattern");
    let (mut out, mut depth, mut from) = (Vec::new(), 0i32, 0);
    for t in token.find_iter(expr) {
        match t.as_str() {
            "(" | "{" | "[" => depth += 1,
            ")" | "}" | "]" => depth -= 1,
            "or" if depth == 0 => {
                out.push(&expr[from..t.start()]);
                from = t.end();
            }
            _ => {}
        }
    }
    out.push(&expr[from..]);
    out
}

/// The rule's slugs, and whether a branch of a `by label` query sets none.
fn runbooks(rule: &serde_yaml::Value) -> (BTreeSet<String>, bool) {
    let annotation = rule["annotations"]["runbook"].as_str().unwrap_or("").trim();
    if annotation != BY_LABEL {
        let one = Some(annotation.to_string()).filter(|s| !s.is_empty());
        return (one.into_iter().collect(), false);
    }
    let set = regex::Regex::new(r#""runbook",\s*"([^"]+)""#).expect("a fixed pattern");
    let (mut slugs, mut unlabelled) = (BTreeSet::new(), false);
    let data = rule["data"].as_sequence().into_iter().flatten();
    for branch in data
        .filter_map(|d| d["model"]["expr"].as_str())
        .flat_map(branches)
    {
        let mut named = set
            .captures_iter(branch)
            .map(|c| c[1].to_string())
            .peekable();
        unlabelled |= named.peek().is_none();
        slugs.extend(named);
    }
    (slugs, unlabelled)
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
            let (runbooks, unlabelled_branch) = runbooks(rule);
            out.push(Rule {
                uid: rule["uid"].as_str().unwrap_or("(no uid)").to_string(),
                runbooks,
                unlabelled_branch,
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

/// Whether each slug resolves, one line each: all a verdict takes from the shelf.
fn resolved(shelf: &Snapshot, slugs: &BTreeSet<&str>) -> Vec<String> {
    slugs
        .iter()
        .map(|slug| {
            let held = logic::show(shelf, slug).code == 0;
            format!("{slug} {}", if held { "held" } else { "missing" })
        })
        .collect()
}

/// The line telling the gate how to ask again what `slugs` resolved to.
fn gate_input(shelf: &Snapshot, slugs: &BTreeSet<&str>) -> Vec<String> {
    if slugs.is_empty() {
        return Vec::new();
    }
    // This program's own name, which the gate finds on the release's PATH.
    let argv = [env!("CARGO_PKG_NAME"), FENCE, "--shelf"]
        .into_iter()
        .chain(slugs.iter().copied())
        .map(str::to_string)
        .collect();
    vec![Input::answered(&resolved(shelf, slugs).join("\n"), argv).line()]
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
        .flat_map(|r| {
            if r.unlabelled_branch {
                return vec![format!(
                    "rule {}: a branch of its query sets no runbook label",
                    r.uid
                )];
            }
            if r.runbooks.is_empty() {
                return vec![format!("rule {}: no runbook annotation", r.uid)];
            }
            r.runbooks
                .iter()
                .filter(|slug| logic::show(&shelf, slug).code != 0)
                .map(|slug| format!("rule {}: runbook {slug} is not on the shelf", r.uid))
                .collect()
        })
        .collect();
    let slugs = rules
        .iter()
        .flat_map(|r| r.runbooks.iter().map(String::as_str))
        .collect();
    let mut out = gate_input(&shelf, &slugs);
    if !faults.is_empty() {
        return Report { out, ..red(faults) };
    }
    out.push(format!("fence: {FENCE} checked {} rules", rules.len()));
    Report {
        out,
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

/// `sop alert-runbooks --shelf <slug>...`: what a kept verdict of the fence is checked against.
fn asked(slugs: &[String], bd: &dyn Fn() -> Result<Box<dyn Bd>, String>) -> Report {
    match bd().and_then(|bd| read(&*bd)) {
        Ok(shelf) => Report {
            out: resolved(&shelf, &slugs.iter().map(String::as_str).collect()),
            err: Vec::new(),
            code: 0,
        },
        Err(e) => unjudged(&e),
    }
}

/// `sop alert-runbooks --tree <dir> [--base <rev>]`: with a base, the shelf is read only when the
/// diff from it changes the alerting directory.
pub fn main(args: &[String], bd: &dyn Fn() -> Result<Box<dyn Bd>, String>) -> Report {
    let usage = || Report {
        out: Vec::new(),
        err: vec![format!(
            "usage: sop {FENCE} --tree <dir> [--base <rev>] | --shelf <slug>..."
        )],
        code: 2,
    };
    if let [s, slugs @ ..] = args {
        if s == "--shelf" && !slugs.is_empty() {
            return asked(slugs, bd);
        }
    }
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

    #[test_id(tn8m57t)]
    #[test]
    fn a_runbook_set_by_label_is_judged_for_every_branch_of_the_query() {
        let file = (
            "r.yaml".to_string(),
            r#"groups:
  - rules:
      - uid: spira-by-label
        data:
          - model:
              expr: |-
                label_replace(up, "runbook", "alarm-held", "", "")
                or label_replace(up, "runbook", "alarm-gone", "", "")
        annotations: { runbook: '{{ $labels.runbook }}' }
      - uid: spira-unset
        data: [{ model: { expr: up } }]
        annotations: { runbook: '{{ $labels.runbook }}' }
      - uid: spira-half-set
        data:
          - model:
              expr: |-
                label_replace(up{a="x or y"} or up, "runbook", "alarm-held", "", "")
                or up
        annotations: { runbook: '{{ $labels.runbook }}' }
"#
            .to_string(),
        );
        let bd = RealBd::over(LcClient::over(Arc::new(shelf()), true)).pausing(|_| {});
        assert_eq!(
            judge(&bd, &[file]).err,
            [
                "rule spira-by-label: runbook alarm-gone is not on the shelf",
                "rule spira-unset: a branch of its query sets no runbook label",
                "rule spira-half-set: a branch of its query sets no runbook label",
            ]
        );
    }

    #[test_id(t34ww3c)]
    #[test]
    fn every_slug_resolving_passes_and_a_renamed_one_is_followed() {
        let r = judged(shelf(), &[("a", "alarm-held"), ("b", "alarm-old")]);
        assert_eq!((r.code, r.err), (0, Vec::<String>::new()));
        assert_eq!(r.out[1..], ["fence: alert-runbooks checked 2 rules"]);
    }

    #[test_id(tsh3lfq)]
    #[test]
    fn what_a_verdict_declares_is_what_the_shelf_answers_until_a_named_runbook_changes() {
        let asked_of = |store: Store| {
            let r = judged(shelf(), &[("a", "alarm-held"), ("b", "alarm-gone")]);
            let declared = spira_config::gate_input::declared(&r.out.join("\n"));
            let args: Vec<String> = declared[0].argv[2..].to_vec();
            let bd = move || {
                let store = Store(store.0.clone());
                let bd = RealBd::over(LcClient::over(Arc::new(store), true)).pausing(|_| {});
                Ok(Box::new(bd) as Box<dyn Bd>)
            };
            let now = main(&args, &bd);
            (now.code, declared[0].matches(&now.out.join("\n")))
        };
        let with = |more: &str| {
            let mut held = shelf().0.unwrap();
            held[more] = "SYMPTOM: s".into();
            Store(Ok(held))
        };

        assert_eq!(asked_of(shelf()), (0, true));
        assert_eq!(asked_of(with("sop-unnamed")), (0, true));
        assert_eq!(asked_of(with("sop-alarm-gone")), (0, false));
        assert_eq!(asked_of(Store(Err("down"))).0, UNJUDGED);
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
