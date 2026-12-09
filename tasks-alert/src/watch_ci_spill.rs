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

use task_kernel::answers::{carried, WATCH_PUBLISH};
use task_kernel::pattern;
use task_kernel::watch_topics::{self, Standing, Watched};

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
pub fn observe(e: &(impl crate::Host + Needs), input: &str) -> Result<String, String> {
    let seen = asked_seen(input);
    let home = spira_config::resolve::locate_home_for_process().unwrap_or_default();
    let map = std::fs::read_to_string(e.repo_map()).ok();
    let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), e.home_repo().to_string())]);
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

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn repo_map(&self) -> &std::path::Path;
    fn home_repo(&self) -> &str;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: WatchCiSpill::boot,
        cadence_ms: |_| CADENCE_MS,
        files: task_kernel::dirs::repo_map_files,
        units: |_| vec![],
        forge: &[],
        topics: &[task_kernel::topics::LAND_REF_TOPICS],
        period: None,
        effects: EFFECTS,
        runners: &[(OBSERVE, |e, _, s| {
            e.watch_track(&s.input);
            observe(e, &s.input)
        })],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchCiSpill::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] =
    &[("watch.ci_spill.observe", runtime::pools::EffectClass::Git)];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use std::sync::{Arc, Mutex};

    const OK: &str = "jobs:\n  b:\n    steps:\n      - uses: o/provision@v1\n        with:\n          spill: ec2-only\n";

    fn step(extra: &str) -> String {
        format!("jobs:\n  b:\n    steps:\n      - uses: o/provision@v1\n        with:\n{extra}")
    }

    #[test_id(tvehi3k)]
    #[test]
    fn a_provision_step_with_spill_ec2_only_is_compliant() {
        assert!(violations("w.yml", OK).is_empty());
    }

    #[test_id(tp8buz5)]
    #[test]
    fn a_provision_step_with_no_spill_is_one_finding_at_the_uses_line() {
        let text = step("          size: big\n");
        assert_eq!(
            violations("w.yml", &text),
            ["w.yml:4: provision has no spill: input; override: spill: ec2-only"]
        );
    }

    #[test_id(t7vqnkq)]
    #[test]
    fn a_wrong_spill_value_is_a_finding_at_the_spill_line_naming_the_value() {
        let text = step("          spill: ec2\n");
        assert_eq!(
            violations("w.yml", &text),
            ["w.yml:6: provision spill: ec2; override: spill: ec2-only"]
        );
    }

    #[test_id(t4y2k05)]
    #[test]
    fn quotes_and_a_trailing_comment_do_not_make_ec2_only_wrong() {
        for v in [
            "\"ec2-only\"",
            "'ec2-only'",
            "ec2-only # why",
            "\"ec2-only\"  # why",
        ] {
            let text = step(&format!("          spill: {v}\n"));
            assert!(violations("w.yml", &text).is_empty(), "{v}");
        }
    }

    #[test_id(tj067b3)]
    #[test]
    fn a_uses_line_with_a_comment_after_the_action_is_still_a_provision_step() {
        let text = "      - uses: o/provision@v2 # pinned\n        with:\n          x: 1\n";
        assert_eq!(violations("w.yml", text).len(), 1);
    }

    #[test_id(t2ws9zx)]
    #[test]
    fn a_step_that_is_not_provision_is_ignored() {
        let text =
            "steps:\n  - uses: o/checkout@v4\n  - uses: o/provisioner@v1\n  - run: provision@\n";
        assert!(violations("w.yml", text).is_empty());
    }

    #[test_id(tdrkmwp)]
    #[test]
    fn a_spill_in_the_next_step_does_not_satisfy_the_previous_one() {
        let text = "steps:\n  - uses: o/provision@v1\n  - uses: o/provision@v1\n    with:\n      spill: ec2-only\n";
        assert_eq!(
            violations("w.yml", text),
            ["w.yml:2: provision has no spill: input; override: spill: ec2-only"]
        );
    }

    #[test_id(t40dneh)]
    #[test]
    fn each_noncompliant_step_is_its_own_finding_in_file_order() {
        let text = "steps:\n  - uses: o/provision@v1\n    with:\n      spill: ec2\n  - uses: o/provision@v1\n    with:\n      spill: ec2-only\n  - uses: o/provision@v1\n";
        let found = violations("w.yml", text);
        assert_eq!(found.len(), 2);
        assert!(found[0].starts_with("w.yml:4: provision spill: ec2;"));
        assert!(found[1].starts_with("w.yml:8: provision has no spill"));
    }

    #[test_id(tfa6kfd)]
    #[test]
    fn a_top_level_key_ends_the_step_so_a_later_spill_is_not_its_own() {
        let text = "steps:\n  - uses: o/provision@v1\nenv:\n  spill: ec2-only\n";
        assert_eq!(violations("w.yml", text).len(), 1);
    }

    #[test_id(tl03a2a)]
    #[test]
    fn deeper_indentation_and_dashed_values_inside_with_do_not_end_the_step() {
        let text = "      steps:\n        - uses: o/provision@v1\n          with:\n            args:\n              - one\n            spill: ec2-only\n";
        assert!(violations("w.yml", text).is_empty());
    }

    fn repo(name: &str, sha: &str, wf: Option<&str>) -> Repo {
        Repo {
            name: name.into(),
            ref_: Some("refs/landing".into()),
            sha: Some(sha.into()),
            workflows: wf.map(|t| vec![(".github/workflows/a.yml".into(), t.into())]),
        }
    }

    fn noref(name: &str) -> Repo {
        Repo {
            name: name.into(),
            ..Repo::default()
        }
    }

    fn bad() -> String {
        step("          spill: ec2\n")
    }

    fn snap(repos: Vec<Repo>) -> Snapshot {
        Snapshot { repos }
    }

    #[test_id(ty3imld)]
    #[test]
    fn a_repo_with_no_landing_ref_holds_one_noref_condition() {
        let held = standing(&Watched::default(), &snap(vec![noref("r1")]));
        assert_eq!(held.len(), 1);
        assert_eq!(
            (held[0].id.as_str(), held[0].subject.as_str()),
            ("noref", "r1")
        );
        assert!(held[0].line.contains("no resolvable landing ref"));
    }

    #[test_id(t4xltud)]
    #[test]
    fn a_violation_read_is_held_on_its_repo_with_the_ref_it_was_read_at() {
        let held = standing(
            &Watched::default(),
            &snap(vec![repo("r1", "s1", Some(&bad()))]),
        );
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].subject, "r1");
        assert!(held[0].line.starts_with("CI SPILL: "));
        assert!(held[0].line.contains("provision spill: ec2;"));
        assert!(held[0].line.ends_with("(at refs/landing)"));
    }

    #[test_id(tpsoncr)]
    #[test]
    fn a_repo_not_read_this_time_keeps_what_it_held_and_one_read_replaces_it() {
        let first = standing(
            &Watched::default(),
            &snap(vec![repo("r1", "s1", Some(&bad()))]),
        );
        let watch = Watched {
            held: first.clone(),
            ..Watched::default()
        };
        assert_eq!(standing(&watch, &snap(vec![repo("r1", "s1", None)])), first);
        assert!(standing(&watch, &snap(vec![repo("r1", "s2", Some(OK))])).is_empty());
    }

    #[test_id(t1tiexs)]
    #[test]
    fn gaining_a_ref_drops_the_noref_condition_and_a_noref_repo_keeps_its_violations() {
        let watch = Watched {
            held: vec![
                Standing {
                    id: "noref".into(),
                    subject: "r1".into(),
                    line: "old".into(),
                },
                Standing {
                    id: "v".into(),
                    subject: "r2".into(),
                    line: "kept".into(),
                },
            ],
            ..Watched::default()
        };
        let held = standing(&watch, &snap(vec![repo("r1", "s1", None), noref("r2")]));
        let ids: Vec<_> = held
            .iter()
            .map(|h| (h.id.as_str(), h.subject.as_str()))
            .collect();
        assert_eq!(ids, [("noref", "r2"), ("v", "r2")]);
    }

    #[test_id(t579fhp)]
    #[test]
    fn the_line_a_violation_was_first_held_with_is_not_rebuilt() {
        let watch = Watched {
            held: standing(
                &Watched::default(),
                &snap(vec![repo("r1", "s1", Some(&bad()))]),
            ),
            ..Watched::default()
        };
        let moved = Repo {
            ref_: Some("refs/other".into()),
            ..repo("r1", "s2", Some(&bad()))
        };
        let held = standing(&watch, &snap(vec![moved]));
        assert!(held[0].line.ends_with("(at refs/landing)"));
    }

    #[test_id(tgw0w1m)]
    #[test]
    fn with_seen_records_a_sha_only_for_a_repo_whose_workflows_were_read() {
        let carry = Carry {
            seen: BTreeMap::from([("r2".to_string(), "old".to_string())]),
            ..Carry::default()
        };
        let next = with_seen(
            &carry,
            &snap(vec![
                repo("r1", "s1", Some(OK)),
                repo("r2", "s2", None),
                noref("r3"),
            ]),
        );
        assert_eq!(
            next.seen,
            BTreeMap::from([
                ("r1".to_string(), "s1".to_string()),
                ("r2".to_string(), "old".to_string())
            ])
        );
    }

    #[test_id(tlkbzg6)]
    #[test]
    fn the_seen_shas_are_read_from_a_bare_map_and_garbage_asks_for_everything() {
        assert_eq!(
            asked_seen(r#"{"r1":"s1"}"#),
            BTreeMap::from([("r1".to_string(), "s1".to_string())])
        );
        assert!(asked_seen("not json").is_empty());
        assert!(asked_seen("").is_empty());
    }

    fn rig(answer: Arc<Mutex<String>>) -> TaskRig {
        let cfg = Config {
            repo_map: "m".into(),
        };
        TaskRig::new(1, WatchCiSpill::new(cfg).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(answer.lock().unwrap().clone()))
            .double(WATCH_PUBLISH, |_| Ok(String::new()))
    }

    fn json(repos: Vec<Repo>) -> Arc<Mutex<String>> {
        Arc::new(Mutex::new(serde_json::to_string(&snap(repos)).unwrap()))
    }

    fn tick(rig: &mut TaskRig) {
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    }

    fn pages(rig: &TaskRig) -> Vec<String> {
        rig.requested()
            .iter()
            .filter(|q| q.name == WATCH_PUBLISH)
            .map(|q| q.input.clone())
            .collect()
    }

    fn states(rig: &TaskRig) -> Vec<Carry> {
        rig.journaled()
            .iter()
            .filter(|e| e.kind.tag == STATE)
            .map(|e| serde_json::from_str(&e.kind.body).unwrap())
            .collect()
    }

    fn observes(rig: &TaskRig) -> Vec<String> {
        rig.requested()
            .iter()
            .filter(|q| q.name == OBSERVE)
            .map(|q| q.input.clone())
            .collect()
    }

    #[test_id(ttth3ge)]
    #[test]
    fn a_tick_asks_the_observe_with_nothing_seen_and_the_next_tick_one_cadence_on() {
        let mut r = rig(json(vec![]));
        tick(&mut r);
        assert_eq!(observes(&r), ["{}"]);
        r.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(observes(&r).len(), 1);
        r.advance(1).unwrap();
        assert_eq!(observes(&r).len(), 2);
    }

    #[test_id(t4bb109)]
    #[test]
    fn a_new_violation_is_paged_once_and_its_sha_is_taken_as_seen() {
        let said = json(vec![repo("r1", "s1", Some(&bad()))]);
        let mut r = rig(said);
        tick(&mut r);
        assert_eq!(pages(&r).len(), 1);
        assert!(pages(&r)[0].contains("CI SPILL"));
        let carry = &states(&r)[0];
        assert_eq!(carry.seen.get("r1").map(String::as_str), Some("s1"));
        assert!(carry.watch.seeded);
        assert_eq!(carry.watch.held.len(), 1);
    }

    #[test_id(tx6dfb0)]
    #[test]
    fn an_unchanged_sha_is_silent_no_page_and_no_state_event() {
        let said = json(vec![repo("r1", "s1", Some(&bad()))]);
        let mut r = rig(said.clone());
        tick(&mut r);
        *said.lock().unwrap() = serde_json::to_string(&snap(vec![repo("r1", "s1", None)])).unwrap();
        r.advance(CADENCE_MS * 3).unwrap();
        assert_eq!(pages(&r).len(), 1);
        assert_eq!(states(&r).len(), 1);
        assert!(observes(&r)[1].contains("s1"));
    }

    #[test_id(t8tn4j1)]
    #[test]
    fn a_fixed_violation_clears_its_condition_once() {
        let said = json(vec![repo("r1", "s1", Some(&bad()))]);
        let mut r = rig(said.clone());
        tick(&mut r);
        *said.lock().unwrap() =
            serde_json::to_string(&snap(vec![repo("r1", "s2", Some(OK))])).unwrap();
        r.advance(CADENCE_MS).unwrap();
        assert_eq!(pages(&r).len(), 2);
        let last = states(&r).pop().unwrap();
        assert_eq!(last.seen.get("r1").map(String::as_str), Some("s2"));
        assert!(last.watch.held.is_empty());
        r.advance(CADENCE_MS * 3).unwrap();
        assert_eq!(pages(&r).len(), 2);
    }

    #[test_id(tnxdgep)]
    #[test]
    fn a_moved_sha_with_no_violation_writes_the_seen_update_and_pages_nothing() {
        let mut r = rig(json(vec![repo("r1", "s1", Some(OK))]));
        tick(&mut r);
        assert!(pages(&r).is_empty());
        assert_eq!(states(&r).len(), 1);
        assert_eq!(states(&r)[0].seen.len(), 1);
    }

    #[test_id(tm96xlt)]
    #[test]
    fn a_repo_with_no_landing_ref_is_paged_once_and_not_marked_seen() {
        let mut r = rig(json(vec![noref("r1")]));
        tick(&mut r);
        r.advance(CADENCE_MS * 3).unwrap();
        assert_eq!(pages(&r).len(), 1);
        assert!(pages(&r)[0].contains("no resolvable landing ref"));
        assert!(states(&r).iter().all(|c| c.seen.is_empty()));
    }

    #[test_id(t488jgq)]
    #[test]
    fn a_repo_whose_workflows_could_not_be_read_is_asked_for_again() {
        let mut r = rig(json(vec![repo("r1", "s1", None)]));
        tick(&mut r);
        r.advance(CADENCE_MS).unwrap();
        assert!(states(&r).is_empty());
        assert_eq!(observes(&r), ["{}", "{}"]);
    }

    #[test_id(t1pe1mf)]
    #[test]
    fn a_failed_observe_changes_nothing_and_the_tick_is_still_rearmed() {
        let mut r = TaskRig::new(
            1,
            WatchCiSpill::new(Config {
                repo_map: "m".into(),
            })
            .registration(),
        )
        .unwrap()
        .double(OBSERVE, |_| Err("git failed".into()));
        tick(&mut r);
        r.advance(CADENCE_MS).unwrap();
        assert_eq!(observes(&r).len(), 2);
        assert!(states(&r).is_empty());
        assert!(pages(&r).is_empty());
    }
}
