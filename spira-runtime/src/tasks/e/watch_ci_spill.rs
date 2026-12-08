//! # watch.ci_spill — contract
//!
//! Replaced the watchd row `ci-spill-guard`, target `@SPIRA_HOME@/ci-spill-guard.sh watch --interval 900`; pattern P1 (§3 of [[scheduler-consolidation-2026-11-03]]).
//!
//! Catalogue differs: the children of the deleted `cmd_pass`/`_csg_once` of `spira/ci-spill-guard.sh` were `lib.sh`, `git rev-parse`, `git archive | tar -x` and `awk`, not `gh`. The guard read each repo's landing ref from git, never the forge.
//!
//! ## Tick
//!
//! - Cadence 900 s, the interval of the deleted loop. A landing on any registered repo is the natural extra wake (the landing ref moved) (unverified: no such event on the bus yet). Single-flight.
//!
//! ## Observe
//!
//! `watch.ci_spill.observe` (git class) takes the carried per-repo seen SHAs and returns:
//!
//! ```text
//! Snapshot { repos: Vec<Repo> }
//! Repo { name, ref_: Option<String>, sha: Option<String>, workflows: Option<Vec<(path, text)>> }  // workflows only when sha != seen
//! ```
//!
//! - Repo set and roots from the repo map, as `repo_names` / `repo_root` gave them — in-process from `Settings` (S10).
//! - `ref_` is the landing component's own answer, as `spira_landref` gave it; `None` → the "no resolvable landing ref" finding.
//! - `sha` = `git rev-parse <ref>`; `workflows` = the `.github/workflows/*.y{a,}ml` blobs at that ref — the deleted loop ran `git archive <ref> .github/workflows | tar -x` into a tmpdir; in-process a `git show`/tree read, no tmpdir.
//!
//! ## Decide
//!
//! - Pure scan: the awk in `_csg_file` becomes a Rust function `violations(path, text) -> Vec<String>` — a `uses: …/provision@…` step whose `spill:` is absent or not `ec2-only`. The same function serves `ci-spill-guard.sh --gate` (gate fence, `gate.steps`) once the gate moves; until then both exist.
//! - Carry `watch.ci_spill.state` = `{ seen: BTreeMap<repo, sha>, watch }`.
//! - For each repo with a new sha: its violations replace what its topic holds; then `seen[repo] = sha`. A repo with no ref holds one `noref` condition.
//! - Fixtures: none in the release (unverified: no `test-ci-spill-guard*.sh`). New: compliant workflow; missing `spill:`; `spill: ec2` (wrong); quoted value; nested step indentation; repo with no ref; unchanged sha skipped.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.ci_spill.observe` | git | 30 s | (probe) | a repo whose root does not exist → omitted, as the deleted loop's `repo_root … || continue` |
//! | `watch.publish` (shared) | host | 10 s | pass + input | — |
//!
//! The deleted loop's health mode → S13 `scheduler status`.
//!
//! ## Topics
//!
//! A `CI SPILL` line is a condition, retained on `watch/ci-spill-guard/<repo>` while the
//! violation is in the repo's workflows at its landing ref, or the repo has no such ref.
//!
//! ## Silence
//!
//! No repo's sha moved → probe only (the snapshot carries no workflows), no `Emit`. A moved sha with no new violation emits the `seen` update only — one `state` event per landing, not per tick.
//!
//! ## Replaces
//!
//! - The `ci-spill-guard` watcher row and its unit.
//! - Children: `bash lib.sh`, `git rev-parse`, `git archive` + `tar`, `mktemp`/`rm -rf`, `awk`.
//! - Files retired: `run/watchd/ci-spill-guard.{said,health,log,restarts}`, `run/watchd/ci-spill-guard.refs/`.
//! - Config pinned: the repo map behind `repo_names`/`repo_root`/`spira_landref`.
//!
//! ## Reverse
//!
//! A release rollback restores the old script and unit, and the row; `Observe` mode shadows the publish. The script now holds only `scan`/`--gate`.

use std::collections::BTreeMap;
use std::time::Duration;

use runtime::event::*;
use runtime::ports::{Proc, ProcSpec, SysProc};
use serde::{Deserialize, Serialize};
use spira_config::process::cfg;
use spira_config::repos::Registry;

use crate::tasks::d::pattern;
use crate::watch_topics::{self, Standing, Watched};
use crate::watchers::{carried, WATCH_PUBLISH};
use crate::Effects;

pub const NAME: &str = "watch.ci_spill";
pub const STREAM: &str = "watch.ci_spill";
pub const TICK: EventKindTag = "watch.ci_spill.tick";
pub const STATE: EventKindTag = "watch.ci_spill.state";
pub const OBSERVE: &str = "watch.ci_spill.observe";
pub const EFFECTS: &[&str] = &[OBSERVE, WATCH_PUBLISH];
pub const KEYS: &[&str] = &["SPIRA_REPO_MAP"];
/// The row's topic name.
pub const ROW: &str = "ci-spill-guard";
/// `--interval 900`.
pub const CADENCE_MS: u64 = 900_000;
const OBSERVE_DEADLINE_MS: u64 = 30_000;
const GIT_DEADLINE_MS: u64 = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub repo_map: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            repo_map: cfg("SPIRA_REPO_MAP")?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    #[serde(rename = "ref")]
    pub ref_: Option<String>,
    pub sha: Option<String>,
    /// `(path, text)` of each workflow; only when `sha` differs from the carried one.
    pub workflows: Option<Vec<(String, String)>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: Vec<Repo>,
}

/// `seen` maps a repo to the sha its workflows were last read at.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub seen: BTreeMap<String, String>,
    pub watch: Watched,
}

/// One line's indentation: its leading spaces, as the awk's `ind()`.
fn ind(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// `/^[ ]*-[ ]/`: a list item.
fn is_item(line: &str) -> bool {
    line.trim_start_matches(' ').starts_with("- ")
}

/// `/uses:[ ]*[^ #]*\/provision@/`: some `uses:` whose value, up to a space or `#`, names a
/// `provision` action at a ref.
fn uses_provision(line: &str) -> bool {
    line.match_indices("uses:").any(|(i, _)| {
        let rest = line[i + 5..].trim_start_matches(' ');
        rest.split([' ', '#'])
            .next()
            .is_some_and(|v| v.contains("/provision@"))
    })
}

/// The value of a `spill:` line as the awk cleans it: the key, a trailing comment and one quote
/// at either end removed.
fn spill_value(line: &str) -> String {
    let v = line
        .trim_start_matches(' ')
        .trim_start_matches("spill:")
        .trim_start_matches(' ');
    // `sub(/[ ]+#.*$/, "")`: from the spaces before the first `#` that follows a space.
    let v = match v.match_indices(" #").next() {
        Some((i, _)) => v[..i].trim_end_matches(' '),
        None => v,
    };
    let v = v.strip_prefix(['"', '\'']).unwrap_or(v);
    v.strip_suffix(['"', '\'']).unwrap_or(v).to_string()
}

/// The awk of `_csg_file` as Rust: a `uses: …/provision@…` step whose `spill:` is absent or not
/// `ec2-only`, one finding per step, each `<path>:<line>: …` as the awk printed it.
pub fn violations(path: &str, text: &str) -> Vec<String> {
    #[derive(Default)]
    struct Step {
        line: usize,
        indent: usize,
        spill: Option<(usize, String)>,
    }
    fn flush(step: &mut Option<Step>, path: &str, out: &mut Vec<String>) {
        match step.take() {
            Some(Step {
                line, spill: None, ..
            }) => out.push(format!(
                "{path}:{line}: provision has no spill: input; override: spill: ec2-only"
            )),
            Some(Step {
                spill: Some((at, v)),
                ..
            }) if v != "ec2-only" => out.push(format!(
                "{path}:{at}: provision spill: {v}; override: spill: ec2-only"
            )),
            _ => {}
        }
    }
    let (mut out, mut step, mut cur) = (vec![], None::<Step>, 0);
    for (i, line) in text.lines().enumerate() {
        let n = i + 1;
        if is_item(line) && step.as_ref().is_some_and(|s| ind(line) <= s.indent) {
            flush(&mut step, path, &mut out);
        }
        if is_item(line) {
            cur = ind(line);
        }
        if line.chars().next().is_some_and(|c| c != ' ' && c != '#') {
            flush(&mut step, path, &mut out);
        }
        if uses_provision(line) {
            flush(&mut step, path, &mut out);
            step = Some(Step {
                line: n,
                indent: cur,
                spill: None,
            });
            continue;
        }
        if let Some(s) = step.as_mut() {
            if line.trim_start_matches(' ').starts_with("spill:") {
                s.spill = Some((n, spill_value(line)));
            }
        }
    }
    flush(&mut step, path, &mut out);
    out
}

fn noref_line(repo: &str) -> String {
    format!("CI SPILL: {repo} has no resolvable landing ref; its workflows are unchecked")
}

fn violation_line(violation: &str, ref_: &str) -> String {
    format!("CI SPILL: law-buy-capacity-rather-than-wait: {violation} (at {ref_})")
}

const NOREF: &str = "noref";

/// What the topics hold after a snapshot taken against `seen`. Workflows are read only when a
/// repo's sha moved, so a repo not read this time keeps what it held.
fn standing(watch: &Watched, snap: &Snapshot) -> Vec<Standing> {
    let mut held = vec![];
    // Conditions counted past the byte bound across repos may be any unread repo's.
    if snap
        .repos
        .iter()
        .any(|r| r.ref_.is_some() && r.workflows.is_none())
    {
        held.extend(
            watch
                .held
                .iter()
                .filter(|h| h.subject == "all" && watch_topics::counted(h).is_some())
                .cloned(),
        );
    }
    for repo in &snap.repos {
        let violations_held = || {
            watch
                .held
                .iter()
                .filter(|h| h.subject == repo.name && h.id != NOREF)
                .cloned()
        };
        let Some(ref_) = &repo.ref_ else {
            held.push(watch.kept(NOREF, &repo.name, || noref_line(&repo.name)));
            held.extend(violations_held());
            continue;
        };
        match &repo.workflows {
            Some(workflows) => {
                let found = workflows
                    .iter()
                    .flat_map(|(path, text)| violations(&format!("{}:{path}", repo.name), text));
                held.extend(found.map(|v| watch.kept(&v, &repo.name, || violation_line(&v, ref_))));
            }
            None => held.extend(violations_held()),
        }
    }
    held
}

/// `carry` with each read repo's sha taken into `seen`. A repo whose workflows were not read (the
/// archive failed) keeps its old `seen`, as the script's stamp did.
pub fn with_seen(carry: &Carry, snap: &Snapshot) -> Carry {
    let mut next = carry.clone();
    for repo in &snap.repos {
        if repo.ref_.is_some() && repo.workflows.is_some() {
            if let Some(sha) = &repo.sha {
                next.seen.insert(repo.name.clone(), sha.clone());
            }
        }
    }
    next
}

/// One git read in `root`, bounded; its stdout when git exited 0.
fn git(root: &str, args: &[&str]) -> Option<String> {
    let mut argv = vec!["-C".to_string(), root.to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let out = SysProc
        .run(&ProcSpec {
            prog: "git".into(),
            args: argv,
            stdin: vec![],
            deadline: Duration::from_millis(GIT_DEADLINE_MS),
        })
        .ok()?;
    (out.code == Some(0)).then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The `.github/workflows/*.yml` then `*.yaml` blobs at `ref_`, each glob sorted as bash expands
/// it; `None` when the tree could not be read.
fn workflows(root: &str, ref_: &str) -> Option<Vec<(String, String)>> {
    let listing = git(
        root,
        &["ls-tree", "--name-only", ref_, ".github/workflows/"],
    )?;
    let mut names: Vec<&str> = listing.lines().filter(|l| !l.is_empty()).collect();
    names.sort();
    let mut out = vec![];
    for ext in [".yml", ".yaml"] {
        for path in names.iter().filter(|p| p.ends_with(ext)) {
            out.push((
                path.to_string(),
                git(root, &["show", &format!("{ref_}:{path}")])?,
            ));
        }
    }
    Some(out)
}

/// The carried shas in an observe's input: the bare map, or its `seen` beside carried topics.
fn asked_seen(input: &str) -> BTreeMap<String, String> {
    let mut asked: serde_json::Value = serde_json::from_str(input).unwrap_or_default();
    if watch_topics::carries(input) {
        asked = asked["seen"].take();
    }
    serde_json::from_value(asked).unwrap_or_default()
}

/// The observe runner: every registered repo whose checkout exists, its landing ref and sha, and
/// its workflows when the sha differs from `input`'s carried `seen`.
pub fn observe(e: &Effects, input: &str) -> Result<String, String> {
    let seen = asked_seen(input);
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
    let map = std::fs::read_to_string(&e.world.repo_map).ok();
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), e.world.home_repo.clone())]);
    let reg = Registry::new(map.as_deref(), &env, &home);
    let mut repos = vec![];
    for name in reg.names() {
        let Some(root) = reg.root(&name).filter(|r| std::path::Path::new(r).exists()) else {
            continue;
        };
        let Some(ref_) = spira_config::repos::landref(&reg, &name) else {
            repos.push(Repo {
                name,
                ..Repo::default()
            });
            continue;
        };
        let sha =
            spira_config::git_refs::sha_of(std::path::Path::new(&root), &ref_).or_else(|| {
                git(&root, &["rev-parse", &ref_])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });
        let workflows = if sha.is_some() && sha.as_ref() == seen.get(&name) {
            None
        } else {
            workflows(&root, &ref_)
        };
        repos.push(Repo {
            name,
            ref_: Some(ref_),
            sha,
            workflows,
        });
    }
    serde_json::to_string(&Snapshot { repos }).map_err(|e| e.to_string())
}

pub struct WatchCiSpill {
    pub config: Result<Config, String>,
}

impl WatchCiSpill {
    pub fn new(config: Config) -> Self {
        WatchCiSpill { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchCiSpill {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.ci_spill/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "seen",
        drop: &[],
    },
    runtime::rows::Part::Field("watch"),
];

impl Handler for WatchCiSpill {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            let carry = carried::<Carry>(view, &ev.stream, STATE);
            // Until the topics have been read from every repo once, none counts as seen.
            let seen = if carry.watch.seeded {
                carry.seen
            } else {
                BTreeMap::new()
            };
            let input = if carry.watch.published.is_empty() {
                serde_json::to_string(&seen).unwrap_or_default()
            } else {
                watch_topics::asked_with(
                    serde_json::json!({ "seen": seen }),
                    ROW,
                    &carry.watch.published,
                )
            };
            return pattern::tick(ev, OBSERVE, input, OBSERVE_DEADLINE_MS, ev.at + CADENCE_MS);
        }
        if let Some(again) = watch_topics::again(
            view,
            ev,
            &carried::<Carry>(view, &ev.stream, STATE).watch.published,
        ) {
            return vec![Command::Effect(again)];
        }
        pattern::on_answer(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &self.config,
            |carry: &Carry, snap: &Snapshot, now, _: &Config| {
                let mut next = with_seen(carry, snap);
                let held = standing(&carry.watch, snap);
                let acts: Vec<EffectSpec> = next.watch.pass(ROW, held, now).into_iter().collect();
                next.watch.seeded |= snap
                    .repos
                    .iter()
                    .all(|r| r.ref_.is_none() || r.workflows.is_some());
                (next, acts)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: &str = ".github/workflows/ci.yml";

    #[test_id(tznjvha)]
    #[test]
    fn the_scan_reads_each_provision_step_as_the_awk_did() {
        let ok = "jobs:\n  a:\n    steps:\n      - uses: o/a/provision@v1\n        with:\n          spill: ec2-only # pinned\n";
        assert!(
            violations(W, ok).is_empty(),
            "a trailing comment is not part of the value"
        );
        let quoted = "jobs:\n  a:\n    steps:\n      - uses: o/a/provision@v1\n        with:\n          spill: \"ec2-only\"\n";
        assert!(violations(W, quoted).is_empty(), "quotes are stripped");
        let wrong = "jobs:\n  a:\n    steps:\n      - uses: o/a/provision@v1\n        with:\n          spill: ec2\n";
        assert_eq!(
            violations(W, wrong),
            [format!(
                "{W}:6: provision spill: ec2; override: spill: ec2-only"
            )]
        );
        let named = "jobs:\n  a:\n    steps:\n      - name: boot\n        uses: o/a/provision@v1\n      - name: next\n        with:\n          spill: ec2-only\n";
        assert_eq!(
            violations(W, named),
            [format!(
                "{W}:5: provision has no spill: input; override: spill: ec2-only"
            )],
            "a sibling step's spill: does not count"
        );
        let two = "jobs:\n  a:\n    steps:\n      - uses: o/a/provision@v1\njobs2:\n  - uses: o/a/provision@v2\n";
        assert_eq!(violations(W, two).len(), 2, "a top-level key ends the step");
        assert!(violations(
            W,
            "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@v4\n"
        )
        .is_empty());
    }

    #[test_id(trdv75y)]
    #[test]
    fn an_unreadable_tree_keeps_its_old_seen() {
        let snap = Snapshot {
            repos: vec![
                Repo {
                    name: "r".into(),
                    ref_: Some("main".into()),
                    sha: Some("b".into()),
                    workflows: None,
                },
                Repo {
                    name: "d".into(),
                    ..Repo::default()
                },
            ],
        };
        assert!(with_seen(&Carry::default(), &snap).seen.is_empty());
        let read = Snapshot {
            repos: vec![Repo {
                name: "r".into(),
                ref_: Some("main".into()),
                sha: Some("b".into()),
                workflows: Some(vec![]),
            }],
        };
        assert_eq!(
            with_seen(&Carry::default(), &read)
                .seen
                .get("r")
                .map(String::as_str),
            Some("b")
        );
    }

    #[test_id(tf8iulk)]
    #[test]
    fn a_repo_with_no_landing_ref_publishes_the_condition_on_its_topic() {
        let snap = Snapshot {
            repos: vec![Repo {
                name: "d".into(),
                ..Repo::default()
            }],
        };
        let task = WatchCiSpill::new(Config {
            repo_map: String::new(),
        });
        let mut rig = watch_topics::fired(
            task.registration(),
            WatchCiSpill::boot(),
            OBSERVE,
            serde_json::to_string(&snap).unwrap(),
        );
        let [change] = &watch_topics::asked(&rig)[..] else {
            panic!("one publish")
        };
        assert_eq!(
            (
                change.prefix.as_str(),
                change.set.keys().map(String::as_str).collect::<Vec<_>>()
            ),
            (&*format!("watch/{ROW}"), vec!["d"])
        );
        assert_eq!(change.set["d"].text, noref_line("d"));
        watch_topics::assert_next_observe_carries(&mut rig, OBSERVE, change);
    }

    #[test_id(t777bix)]
    #[test]
    fn a_ref_that_goes_and_comes_back_at_the_same_sha_keeps_the_violations() {
        let spilling = "jobs:\n  a:\n    steps:\n      - uses: o/a/provision@v1\n";
        let read = Snapshot {
            repos: vec![Repo {
                name: "r".into(),
                ref_: Some("main".into()),
                sha: Some("a".into()),
                workflows: Some(vec![(W.into(), spilling.into())]),
            }],
        };
        let mut watch = Watched::default();
        watch.pass(ROW, standing(&watch, &read), 1);
        let blind = Snapshot {
            repos: vec![Repo {
                name: "r".into(),
                ..Repo::default()
            }],
        };
        watch.pass(ROW, standing(&watch, &blind), 2);
        let back = Snapshot {
            repos: vec![Repo {
                name: "r".into(),
                ref_: Some("main".into()),
                sha: Some("a".into()),
                workflows: None,
            }],
        };
        watch.pass(ROW, standing(&watch, &back), 3);
        assert!(
            watch.published["r"].text.contains("provision has no spill"),
            "{watch:?}"
        );
        assert!(
            !watch.published["r"]
                .text
                .contains("no resolvable landing ref"),
            "{watch:?}"
        );
    }

    #[test_id(tcfh8mm)]
    #[test]
    fn a_repo_whose_workflows_could_not_be_read_is_read_again_until_it_is() {
        let task = WatchCiSpill::new(Config {
            repo_map: String::new(),
        });
        let unread = Snapshot {
            repos: vec![Repo {
                name: "r".into(),
                ref_: Some("main".into()),
                sha: Some("a".into()),
                workflows: None,
            }],
        };
        let rig = watch_topics::fired(
            task.registration(),
            WatchCiSpill::boot(),
            OBSERVE,
            serde_json::to_string(&unread).unwrap(),
        );
        let seeded = rig
            .journaled()
            .iter()
            .rev()
            .find(|e| e.kind.tag == STATE)
            .is_some_and(|e| {
                serde_json::from_str::<Carry>(&e.kind.body)
                    .unwrap()
                    .watch
                    .seeded
            });
        assert!(!seeded);
    }
}
