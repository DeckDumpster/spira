//! What `steward-departure`'s observe and act do: which recorded departures still owe the brief an
//! entry, read from the store and git, and `steward depart` for one of them.

use std::collections::BTreeMap;
use std::time::Duration;

use spira_config::change_pass;
use spira_config::fact_kind::{STEWARD_DEPARTURE, STEWARD_DEPARTURE_ENTRY};
use spira_config::{brief, upkeep};
use spira_store::lc_state;
use steward::departure::{is_dead, unentered, HANDED};

pub use deciders::steward_departure::{Action, Owed, Snapshot, ACT, NAME, OBSERVE};

use crate::env::Env;

/// Under the decider's deadline for an act.
const ACT_BOUND: Duration = Duration::from_secs(240);

fn json(env: &Env, argv: &[&str]) -> Result<serde_json::Value, String> {
    let text = env.lc.answer(argv).map_err(|e| e.to_string())?;
    let at = text
        .find(['[', '{'])
        .ok_or_else(|| format!("{argv:?}: no JSON"))?;
    serde_json::from_str(&text[at..]).map_err(|e| format!("{argv:?}: {e}"))
}

#[derive(Default)]
struct Departed {
    /// The item that carried the last entry handed to the queue.
    carrier: Option<String>,
    /// A departure was recorded after that hand-over.
    again: bool,
}

fn departed(env: &Env) -> Result<BTreeMap<String, Departed>, String> {
    let kinds = format!(
        "{},{}",
        STEWARD_DEPARTURE.as_str(),
        STEWARD_DEPARTURE_ENTRY.as_str()
    );
    let listed = json(env, &["fact", "list", "--kinds", &kinds])?;
    let rows = listed.as_array().ok_or("fact list: not a list")?;
    let mut out: BTreeMap<String, Departed> = BTreeMap::new();
    let mut handed: BTreeMap<String, Departed> = BTreeMap::new();
    for row in rows {
        let text = |k: &str| row[k].as_str().unwrap_or_default();
        let id = text("bead_id").to_string();
        if text("event_type") == STEWARD_DEPARTURE.as_str() {
            out.entry(id.clone()).or_default();
            if let Some(last) = handed.get_mut(&id) {
                last.again = true;
            }
        } else if let Some(carrier) = text("new_value")
            .strip_prefix(HANDED)
            .and_then(|c| c.strip_prefix(' '))
        {
            let carrier = Some(carrier.to_string());
            handed.insert(
                id,
                Departed {
                    carrier,
                    again: false,
                },
            );
        }
    }
    for (id, last) in handed {
        if let Some(entry) = out.get_mut(&id) {
            *entry = last;
        }
    }
    Ok(out)
}

/// What `id` still owes, if anything.
fn owes(env: &Env, id: &str, departed: &Departed) -> Result<Option<Owed>, String> {
    let mut state = "-".to_string();
    let mut sent_back = None;
    if let Some(carrier) = departed.carrier.as_deref() {
        let rows = json(env, &["list", "--ids", carrier])?;
        let Some(row) = rows.as_array().and_then(|r| r.first()) else {
            return Err(format!("{carrier} has no row"));
        };
        state = lc_state::row_of(row)?.state;
        let landed_before_it = state == "LANDED" && departed.again;
        if lc_state::past_builder(&state) && !is_dead(&state) && !landed_before_it {
            return Ok(None);
        }
        if !landed_before_it {
            sent_back = Some(format!("{carrier}, which carried it, is {state}"));
        }
    }
    let content = json(env, &["content", "show", id, "--json"])?;
    let content = content
        .as_array()
        .and_then(|a| a.first())
        .unwrap_or(&content);
    let Some(repo) = content["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|l| l.as_str()?.strip_prefix("repo:"))
    else {
        return Ok(None);
    };
    let Some((checkout, land_ref)) = (env.checkout_of)(repo)? else {
        return Ok(None);
    };
    let bound = spira_config::bounded::CALL_TIMEOUT_SECS
        .parse()
        .map(Duration::from_secs)
        .map_err(|e| format!("CALL_TIMEOUT_SECS: {e}"))?;
    let git = |args: &[&str]| env.git(&checkout, args, bound);
    let Some(text) = change_pass::read_brief(&land_ref, git)? else {
        return Ok(None);
    };
    let title = content["title"].as_str().unwrap_or_default();
    let entered = match content["metadata"]
        .as_object()
        .and_then(|m| unentered(&text, id, title, m))
    {
        Some(lines) => lines.is_empty(),
        None => brief::departures(&text)
            .iter()
            .any(|d| upkeep::introduces(&d.entry, id)),
    };
    if entered {
        return Ok(None);
    }
    let head = git(&["rev-parse", &land_ref])?.trim().to_string();
    Ok(Some(Owed {
        id: id.to_string(),
        inputs: format!("{head} {state}"),
        sent_back,
    }))
}

pub fn observe(env: &Env) -> Result<String, String> {
    let mut snap = Snapshot::default();
    for (id, departed) in departed(env)? {
        match owes(env, &id, &departed) {
            Ok(Some(owed)) => snap.owed.push(owed),
            Ok(None) => {}
            Err(_) => snap.unreadable.push(id),
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// `steward depart <item>`; a refusal or a failure is this request's failure, in its own words.
pub fn act(env: &Env, input: &str) -> Result<String, String> {
    act_with(env, &spira_config::release_env::tool("steward")?, input)
}

fn act_with(env: &Env, steward: &str, input: &str) -> Result<String, String> {
    let action: Action =
        serde_json::from_str(input).map_err(|e| format!("steward-departure input: {e}"))?;
    let ran = env.proc.run(&runtime::ports::ProcSpec {
        prog: steward.to_string(),
        args: vec!["depart".into(), action.id],
        stdin: vec![],
        deadline: ACT_BOUND,
    })?;
    if ran.code == Some(0) {
        return Ok("done".into());
    }
    let said = String::from_utf8_lossy(&ran.stderr).trim().to_string();
    Err(format!("steward depart exited {:?}: {said}", ran.code))
}

/// `steward surfaces`, the corrected brief on stdin; the carrier item it prints last.
pub fn surfaces(
    env: &Env,
    steward: &str,
    s: &crate::steward_upkeep::Surfaces,
) -> Result<String, String> {
    let ran = env.proc.run(&runtime::ports::ProcSpec {
        prog: steward.to_string(),
        args: bead::steward::surfaces_argv(s.repo, s.head, s.items),
        stdin: s.brief.as_bytes().to_vec(),
        deadline: ACT_BOUND,
    })?;
    if ran.code != Some(0) {
        let said = String::from_utf8_lossy(&ran.stderr).trim().to_string();
        return Err(format!("steward surfaces exited {:?}: {said}", ran.code));
    }
    String::from_utf8_lossy(&ran.stdout)
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "steward surfaces named no carrier".to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use runtime::ports::{Proc, ProcOutput, ProcSpec};

    use super::*;

    struct Store;

    impl spira_store::lc_call::Transport for Store {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            let fact = |id: &str, kind: &str, value: &str| serde_json::json!({"bead_id": id, "event_type": kind, "new_value": value});
            let out = match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["fact", "list", ..] => serde_json::json!([
                    fact("sp-new", "steward-departure", "d t"),
                    fact("sp-sent", "steward-departure", "d t"),
                    fact("sp-sent", "steward-departure-entry", "handed sp-carry1"),
                    fact("sp-back", "steward-departure", "d t"),
                    fact("sp-back", "steward-departure-entry", "handed sp-carry2"),
                    fact("sp-done", "steward-departure", "d t"),
                    fact("sp-dead", "steward-departure", "d t"),
                    fact("sp-dead", "steward-departure-entry", "handed sp-carry3"),
                    fact("sp-once", "steward-departure", "d t"),
                    fact("sp-once", "steward-departure-entry", "handed sp-carry4"),
                    fact("sp-twice", "steward-departure", "d t"),
                    fact("sp-twice", "steward-departure-entry", "handed sp-carry4"),
                    fact("sp-twice", "steward-departure", "e t"),
                ])
                .to_string(),
                ["list", "--ids", "sp-carry1"] => {
                    r#"[{"bead_id":"sp-carry1","state":"SUBMITTED"}]"#.into()
                }
                ["list", "--ids", "sp-carry2"] => {
                    r#"[{"bead_id":"sp-carry2","state":"REWORK"}]"#.into()
                }
                ["list", "--ids", "sp-carry3"] => {
                    r#"[{"bead_id":"sp-carry3","state":"DROPPED"}]"#.into()
                }
                ["list", "--ids", "sp-carry4"] => {
                    r#"[{"bead_id":"sp-carry4","state":"LANDED"}]"#.into()
                }
                ["content", "show", ..] => r#"[{"labels":["repo:app"]}]"#.into(),
                _ => return Err(format!("no such store read: {argv:?}")),
            };
            Ok(spira_store::lc_call::Reply {
                out,
                ..Default::default()
            })
        }
    }

    /// The checkout of `app`, whose brief already names `sp-done`'s departure.
    struct Git;

    impl Proc for Git {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            let asked = spec.args.join(" ");
            let out = if asked.contains("ls-tree") {
                ".spira/product.md\n".to_string()
            } else if asked.contains("show local/main:") {
                format!(
                    "## Known departures\n- {}\n",
                    upkeep::departure_entry("sp-done", None, "a line")
                )
            } else if asked.contains("rev-parse") {
                "head1\n".to_string()
            } else if spec.prog.ends_with("steward") {
                return Ok(ProcOutput {
                    code: Some(3),
                    stdout: vec![],
                    stderr: b"refused: Exit: mend it".to_vec(),
                });
            } else {
                return Err(format!("no such read: {asked}"));
            };
            Ok(ProcOutput {
                code: Some(0),
                stdout: out.into_bytes(),
                stderr: vec![],
            })
        }
    }

    fn env(run: &std::path::Path) -> Env {
        let mut env = crate::run::tests::env(run, &Default::default());
        env.proc = Arc::new(Git);
        env.lc = spira_store::lc_call::LcClient::over(Arc::new(Store), true);
        env
    }

    #[test_id(t5p6g76)]
    #[test]
    fn a_departure_is_owed_until_the_brief_names_it_or_its_carrier_is_on_its_way() {
        let root = testkit::TempDir::new("git-departure-observe");
        let snap: Snapshot = serde_json::from_str(&observe(&env(root.path())).unwrap()).unwrap();
        let ids: Vec<&str> = snap.owed.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(
            ids,
            ["sp-back", "sp-dead", "sp-new", "sp-twice"],
            "{snap:?}"
        );
        assert_eq!(snap.owed[3].sent_back, None);
        assert!(snap.owed[0]
            .sent_back
            .as_deref()
            .is_some_and(|w| w.contains("sp-carry2")));
        assert_eq!(snap.owed[2].inputs, "head1 -");
    }

    #[test_id(trnagfg)]
    #[test]
    fn a_refused_depart_fails_the_act_in_its_own_words() {
        let root = testkit::TempDir::new("git-departure-act");
        let why = act_with(&env(root.path()), "bin/steward", r#"{"id":"sp-new"}"#).unwrap_err();
        assert!(why.contains("Exit: mend it"), "{why}");
    }

    /// Answers as `steward surfaces` does, and keeps what it was run with.
    struct Surfacing(std::sync::Mutex<Vec<ProcSpec>>, i32);

    impl Proc for Surfacing {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            self.0.lock().unwrap().push(spec.clone());
            Ok(ProcOutput {
                code: Some(self.1),
                stdout: b"corrected: submitted on spira/sp-c\nsp-c\n".to_vec(),
                stderr: b"refused: Exit: mend it".to_vec(),
            })
        }
    }

    #[test_id(t2nf7qa)]
    #[test]
    fn a_correction_runs_steward_surfaces_with_the_brief_on_stdin_and_names_its_carrier() {
        let root = testkit::TempDir::new("git-surfaces-act");
        let items = ["sp-a".to_string(), "sp-b".to_string()];
        let correction = crate::steward_upkeep::Surfaces {
            repo: "app",
            head: "h1",
            items: &items,
            brief: "the brief\n",
        };
        let ran = |code| {
            let proc = Arc::new(Surfacing(Default::default(), code));
            let mut env = env(root.path());
            env.proc = proc.clone();
            let said = surfaces(&env, "bin/steward", &correction);
            let spec = proc.0.lock().unwrap().remove(0);
            (said, spec)
        };
        let (said, spec) = ran(0);
        assert_eq!(said, Ok("sp-c".to_string()));
        assert_eq!(spec.stdin, b"the brief\n");
        let parsed = bead::steward::surfaces_args(&spec.args[1..]).expect("accepted");
        assert_eq!(
            (
                spec.args[0].as_str(),
                parsed.repo.as_str(),
                parsed.head.as_str()
            ),
            ("surfaces", "app", "h1")
        );
        assert_eq!((parsed.landed, parsed.file.as_str()), (items.to_vec(), "-"));
        assert!(ran(3).0.unwrap_err().contains("Exit: mend it"));
    }
}
