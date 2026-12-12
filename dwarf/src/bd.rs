//! The bead store: every read and every write goes through the content door (`spira-lc
//! content`) over the dwarf's `LcClient`, which owns the deadline and the connection retry.
//! `SPIRA_BDJSON_FIXTURE` → bdsim is the test seam. A verb the door does not serve for the
//! dwarf is refused here, never spawned.

use serde::Deserialize;

use crate::ports::{Bd, Env};
use crate::util::{self, Out, Spec};

pub struct BdCli<'a> {
    pub fixture: Option<String>,
    pub env: &'a Env,
    pub lc: spira_store::lc_call::LcClient,
}

/// A verb the content door serves for the dwarf: its reads, `note`, `comments add`,
/// `update` carrying labels or metadata, `label add|remove` and `set-state`.
fn is_door_verb(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("show" | "list" | "state" | "memories" | "comments" | "note" | "set-state") => true,
        Some("label") => matches!(args.get(1).map(String::as_str), Some("add" | "remove")),
        Some("update") => args.iter().any(|a| {
            matches!(
                a.as_str(),
                "--set-metadata" | "--add-label" | "--remove-label"
            )
        }),
        _ => false,
    }
}

/// The write that records `new` as a claim's branch, dropping the label of `old` when it differs.
pub fn record_branch(id: &str, old: &str, new: &str) -> Vec<String> {
    let mut a = args(&["update", id, "--add-label", &format!("branch:{new}")]);
    if !old.is_empty() && old != new {
        a.extend(args(&["--remove-label", &format!("branch:{old}")]));
    }
    a
}

impl Bd for BdCli<'_> {
    fn bd(&self, args: &[String]) -> Out {
        let env = self.env.child();
        if let Some(fx) = self.fixture.as_ref().filter(|f| !f.is_empty()) {
            let mut a = vec![fx.clone()];
            a.extend(args.iter().cloned());
            return util::run(Spec {
                prog: "bdsim",
                args: a,
                env: Some(&env),
                cwd: None,
                stdin: None,
                timeout: None,
            });
        }
        if !is_door_verb(args) {
            let verb = args.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
            return Out {
                code: 1,
                stdout: String::new(),
                stderr: format!("dwarf: `{verb}` is not a verb the content door serves\n"),
            };
        }
        let mut argv = vec!["content".to_string()];
        let reply = match args.first().map(String::as_str) {
            Some("note") if args.len() == 5 => {
                argv.extend(["note".into(), args[1].clone(), "--stdin".into()]);
                argv.extend_from_slice(&args[3..]);
                self.lc.call_stdin(&argv, &args[2])
            }
            _ => {
                argv.extend(args.iter().cloned());
                self.lc.call(&argv)
            }
        };
        match reply {
            Ok(r) => Out {
                code: r.code,
                stdout: r.out,
                stderr: r.err,
            },
            Err(e) => Out {
                code: 1,
                stdout: String::new(),
                stderr: e.to_string(),
            },
        }
    }

    fn text(&self, id: &str) -> Out {
        if self.fixture.as_ref().is_some_and(|f| !f.is_empty()) {
            return self.bd(&args(&["show", id]));
        }
        match self.lc.call(&["work", id, "show"]) {
            Ok(r) => Out {
                code: r.code,
                stdout: r.out,
                stderr: r.err,
            },
            Err(e) => Out {
                code: 1,
                stdout: String::new(),
                stderr: e.to_string(),
            },
        }
    }
}

// ---- helpers every module uses -------------------------------------------------------

pub fn args(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// `bdjson`: the call with `--json`, stderr dropped, output through json_only.
pub fn json(bd: &dyn Bd, a: &[&str]) -> String {
    let mut v = args(a);
    v.push("--json".into());
    let o = bd.bd(&v);
    util::json_only(&o.stdout)
}

/// A bd row, only the fields read. `bd show` and `bd list` spell the dependency type
/// differently (`dependency_type` vs `type`); both are accepted.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct BeadRow {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub issue_type: Option<String>,
    #[serde(default)]
    pub dependencies: Option<Vec<Dep>>,
    #[serde(default)]
    pub close_reason: Option<String>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Dep {
    #[serde(default)]
    pub dependency_type: Option<String>,
    #[serde(default, rename = "type")]
    pub typ: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub depends_on_id: Option<String>,
}

impl Dep {
    /// Either spelling `bd show`/`bd list` use for the dependency type.
    pub fn kind(&self) -> Option<&str> {
        self.dependency_type
            .as_deref()
            .filter(|s| !s.is_empty())
            .or(self.typ.as_deref())
    }
}

impl BeadRow {
    pub fn labels(&self) -> &[String] {
        self.labels.as_deref().unwrap_or(&[])
    }
    pub fn has_label(&self, l: &str) -> bool {
        self.labels().iter().any(|x| x == l)
    }
    pub fn label_value(&self, prefix: &str) -> Option<String> {
        self.labels()
            .iter()
            .find_map(|l| l.strip_prefix(prefix).map(|v| v.to_string()))
    }
    pub fn superseded(&self) -> bool {
        self.dependencies
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .any(|d| d.kind() == Some("supersedes"))
    }
    /// Every `delivers:TYPE` joined with `;` (the verdict's `delivers`).
    pub fn delivers(&self) -> String {
        self.labels()
            .iter()
            .filter_map(|l| l.strip_prefix("delivers:"))
            .collect::<Vec<_>>()
            .join(";")
    }
}

/// The first row of a JSON blob that is either one object or a list of them.
pub fn first_row(json: &str) -> Option<BeadRow> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    let row = match v {
        serde_json::Value::Array(mut a) => {
            if a.is_empty() {
                return None;
            }
            a.remove(0)
        }
        o @ serde_json::Value::Object(_) => o,
        _ => return None,
    };
    serde_json::from_value(row).ok()
}

/// `bd show <id> --json`, first row.
pub fn show(bd: &dyn Bd, id: &str) -> Option<BeadRow> {
    first_row(&json(bd, &["show", id]))
}

/// `delivers:beads`' own check: how many of `bd children <id> --json`'s rows are real work,
/// not a bare event record (a dwarf's own state-change log is not a deliverable). Unparseable
/// or empty input counts as zero, never an error — the caller treats zero as "not satisfied".
pub fn child_work_count(json: &str) -> i64 {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json.trim()) else {
        return 0;
    };
    let rows: Vec<serde_json::Value> = match v {
        serde_json::Value::Array(a) => a,
        o @ serde_json::Value::Object(_) => vec![o],
        _ => return 0,
    };
    rows.iter()
        .filter(|r| {
            r.get("id")
                .and_then(|i| i.as_str())
                .is_some_and(|s| !s.is_empty())
                && r.get("issue_type").and_then(|t| t.as_str()) != Some("event")
        })
        .count() as i64
}

/// The writer dwarf records on its own notes: they are never the session's, whatever claim
/// writes them.
pub const WRITER: &str = "dwarf";

/// `note <id> <text>`, the answer dropped.
pub fn note(bd: &dyn Bd, id: &str, text: &str) {
    let _ = bd.bd(&args(&["note", id, text, "--writer", WRITER]));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn door(
        rows: Vec<serde_json::Value>,
    ) -> (
        BdCli<'static>,
        std::sync::Arc<spira_store::lc_call::fake::Content>,
    ) {
        let env: &'static Env =
            Box::leak(Box::new(Env::new(Default::default(), Default::default())));
        let fake = std::sync::Arc::new(spira_store::lc_call::fake::Content::new(rows));
        let lc = spira_store::lc_call::LcClient::over(fake.clone(), true);
        (
            BdCli {
                fixture: None,
                env,
                lc,
            },
            fake,
        )
    }

    #[test_id(t6sdn5q)]
    #[test]
    fn reads_go_through_the_door_and_spawn_no_bdq() {
        let (bd, fake) = door(vec![serde_json::json!({"id":"sp-a","status":"open"})]);
        for a in [
            &["show", "sp-a", "--json"][..],
            &["list", "--type", "decision", "--label", "x", "--json"],
            &["memories", "--json"],
        ] {
            assert_eq!(bd.bd(&args(a)).code, 0, "{a:?}");
        }
        let seen = fake.requests();
        assert_eq!(seen[0], args(&["content", "show", "sp-a", "--json"]));
        assert_eq!(seen[1][..2], args(&["content", "list"])[..]);
        assert_eq!(seen[2], args(&["content", "memories", "--json"]));
    }

    #[test_id(to72o1v)]
    #[test]
    fn the_bead_text_is_one_work_show_through_the_door() {
        let (bd, fake) = door(vec![]);
        assert_eq!(bd.text("sp-a").code, 0);
        assert_eq!(fake.requests(), vec![args(&["work", "sp-a", "show"])]);
    }

    #[test_id(tbyrkls)]
    #[test]
    fn writes_go_through_the_door_and_spawn_no_bdq() {
        let (bd, fake) = door(vec![]);
        for a in [
            &["note", "sp-a", "- leading dash", "--writer", "dwarf"][..],
            &["update", "sp-a", "--set-metadata", "k=v"],
            &["set-state", "sp-a", "branch=spira/sp-a"],
            &["label", "add", "sp-a", "overseer"],
        ] {
            assert_eq!(bd.bd(&args(a)).code, 0, "{a:?}");
        }
        let seen = fake.requests();
        assert_eq!(
            seen[0],
            args(&["content", "note", "sp-a", "--stdin", "--writer", "dwarf"])
        );
        assert_eq!(
            seen[1],
            args(&["content", "update", "sp-a", "--set-metadata", "k=v"])
        );
        assert_eq!(
            seen[2],
            args(&["content", "set-state", "sp-a", "branch=spira/sp-a"])
        );
        assert_eq!(
            seen[3],
            args(&["content", "label", "add", "sp-a", "overseer"])
        );
    }

    #[test_id(t01jxkg)]
    #[test]
    fn a_note_dwarf_writes_is_recorded_as_dwarfs() {
        let (bd, fake) = door(vec![]);
        note(&bd, "sp-a", "Released by dwarf: x");
        assert_eq!(
            fake.requests(),
            vec![args(&[
                "content", "note", "sp-a", "--stdin", "--writer", "dwarf"
            ])]
        );
    }

    #[test_id(tfmhx7z)]
    #[test]
    fn recording_a_branch_adds_its_label_and_drops_the_one_it_replaces() {
        assert_eq!(
            record_branch("sp-a", "", "spira/sp-a"),
            args(&["update", "sp-a", "--add-label", "branch:spira/sp-a"])
        );
        assert_eq!(
            record_branch("sp-a", "spira/sp-b", "spira/sp-a"),
            args(&[
                "update",
                "sp-a",
                "--add-label",
                "branch:spira/sp-a",
                "--remove-label",
                "branch:spira/sp-b"
            ])
        );
        let (bd, fake) = door(vec![]);
        assert_eq!(bd.bd(&record_branch("sp-a", "", "spira/sp-a")).code, 0);
        assert_eq!(
            fake.requests()[0],
            args(&[
                "content",
                "update",
                "sp-a",
                "--add-label",
                "branch:spira/sp-a"
            ])
        );
    }

    #[test_id(t63wtp2)]
    #[test]
    fn a_verb_the_door_does_not_serve_is_refused_and_named() {
        let (bd, fake) = door(vec![]);
        let o = bd.bd(&args(&["dep", "add", "sp-a", "sp-b"]));
        assert_ne!(o.code, 0);
        assert!(o.stderr.contains("dep add"), "{}", o.stderr);
        assert!(fake.requests().is_empty());
    }

    #[test_id(txl3rqt)]
    #[test]
    fn dwarf_main_resolves_no_bdq() {
        let main = include_str!("main.rs");
        assert!(!main.contains(concat!("tool(\"", "bdq", "\")")));
    }

    #[test_id(t76nl6n)]
    #[test]
    fn first_row_accepts_object_or_list() {
        assert_eq!(
            first_row(r#"[{"id":"sp-a","status":"open"}]"#).unwrap().id,
            "sp-a"
        );
        assert_eq!(first_row(r#"{"id":"sp-b"}"#).unwrap().id, "sp-b");
        assert!(first_row("[]").is_none());
        assert!(first_row("not json").is_none());
    }

    #[test_id(tsdm4bz)]
    #[test]
    fn supersedes_in_either_spelling() {
        let a =
            first_row(r#"{"id":"a","dependencies":[{"dependency_type":"supersedes"}]}"#).unwrap();
        let b = first_row(r#"{"id":"b","dependencies":[{"type":"supersedes"}]}"#).unwrap();
        let c = first_row(r#"{"id":"c","dependencies":[{"type":"blocks"}]}"#).unwrap();
        assert!(a.superseded() && b.superseded() && !c.superseded());
    }

    #[test_id(to5r8vh)]
    #[test]
    fn delivers_joins_types() {
        let r = first_row(r#"{"id":"a","labels":["delivers:note","x","delivers:beads"]}"#).unwrap();
        assert_eq!(r.delivers(), "note;beads");
        assert_eq!(r.label_value("delivers:").as_deref(), Some("note"));
    }

    #[test_id(tgqyl00)]
    #[test]
    fn child_work_count_excludes_event_records() {
        let j = r#"[{"id":"sp-a","issue_type":"task"},{"id":"sp-b","issue_type":"event"},{"id":"","issue_type":"task"}]"#;
        assert_eq!(child_work_count(j), 1);
        assert_eq!(child_work_count("[]"), 0);
        assert_eq!(child_work_count(""), 0);
        assert_eq!(child_work_count("not json"), 0);
        assert_eq!(child_work_count(r#"{"id":"sp-a","issue_type":"task"}"#), 1);
    }
}
