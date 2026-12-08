//! Every task row that declares its store reads is held to them before it lands: its effects, looks
//! and acts, run against spira-lc's request door over an in-memory store, which records each
//! task's read prefixes as the served door does, and what was recorded is compared with the row by
//! the comparison the field's wake audit makes (`World::undeclared_in`). An act the handler does
//! not request from that store is run on its own with the input in `ACT_INPUTS`.
//!
//! Its own test target: the config door names one lifecycle socket for the whole process.

#[macro_use]
extern crate spira_test_id;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use runtime::taskrig::TaskRig;
use spira_runtime::tasks::{self, Reads, Task};
use spira_runtime::watchers::wake_audit::Undeclared;
use spira_runtime::{settings::Settings, Effects};

/// An effect that looks at the world and changes nothing: the ones that run against the door.
fn looks(effect: &str) -> bool {
    [".observe", ".look", ".reads"]
        .iter()
        .any(|s| effect.ends_with(s))
}

/// Effects that are not run, looks and acts alike, each with the reason.
const NOT_RUN: &[(&str, &str)] = &[
    (
        "deploy.verdict.observe",
        "asks GitHub for each queued commit's deploy run",
    ),
    ("publish.observe", "asks GitHub for the open pull requests"),
    (
        "queue.step.observe",
        "asks GitHub for the open pull requests",
    ),
    ("landing.observe", "asks GitHub for the open pull requests"),
    (
        "batcher.forge.observe",
        "asks GitHub for the open pull requests",
    ),
    ("intake.gh.observe", "asks GitHub for issues"),
];

/// Acts that are not run, by the effects that share a reason. `ACT_INPUTS` names the acts that are.
const ACTS_NOT_RUN: &[(&[&str], &str)] = &[
    (
        &["flow.watch.mail"],
        "sends mail, and the rig builds no mail environment",
    ),
    (
        &[
            "reconciler.pass",
            "hold-sweep.record",
            "suspension-reminders.mail",
        ],
        "needs the reconciler host or sends mail, which the rig does not build",
    ),
    (
        &[
            "sentinel-call.unit_start",
            "sentinel-call.preempt",
            "sentinel-call.preempt_log",
            "sentinel-call.metric",
            "sentinel-call.hold_lift",
        ],
        "starts and stops units and reads the rune roster, which the rig does not build",
    ),
    (
        &[
            "sentinel-pass.lc_hold",
            "sentinel-pass.lc_unhold",
            "sentinel-pass.lc_close",
            "sentinel-pass.content_label",
            "sentinel-pass.recompute_blocked",
            "sentinel-pass.stop_holder",
            "sentinel-pass.watchtower",
            "sentinel-pass.strand",
            "sentinel-pass.pilgrimage_close",
            "sentinel-pass.ask",
            "sentinel-pass.incident_event",
            "sentinel-pass.reflect",
            "sentinel-pass.phase_metric",
        ],
        "acts through units, mail, release binaries or composed verbs the door does not serve",
    ),
    (
        &["sift.fetch_base"],
        "judges a branch in a repository the fixture does not hold",
    ),
    (
        &[
            "batcher.local.fetch",
            "batcher.local.assemble",
            "batcher.local.round_open",
            "batcher.local.corpus",
            "batcher.local.stage",
            "batcher.local.stage_test",
            "batcher.local.note_left_out",
            "batcher.local.eject",
            "batcher.local.eject_red",
            "batcher.local.withdraw",
            "batcher.local.rebase_stale",
            "batcher.local.certify",
            "batcher.local.lc_certify",
            "batcher.local.land",
            "batcher.local.abandon",
            "batcher.local.promote",
            "batcher.local.redrive",
            "batcher.local.file",
            "batcher.local.supersede_reds",
            "batcher.local.clear_landed",
            "batcher.local.pause",
            "batcher.local.pause_ask",
            "batcher.local.pause_alarm",
            "batcher.local.pause_clear",
            "batcher.local.keep_certify_output",
            "batcher.local.stop_scopes",
            "batcher.local.image_build",
            "batcher.local.image_clean",
            "batcher.local.image_rework",
            "batcher.forge.arm",
            "batcher.forge.fetch",
            "batcher.forge.assemble",
            "batcher.forge.withdraw",
            "batcher.forge.shots",
            "batcher.forge.batch_open",
            "batcher.forge.file",
            "batcher.forge.verdict_write",
            "batcher.forge.note_left_out",
        ],
        "launches tsd-write, a release binary, which a unit test does not",
    ),
    (
        &[
            "queue.step.push",
            "queue.step.land",
            "queue.step.close_bead",
            "queue.step.pr_close",
            "queue.step.cancel_runs",
            "queue.step.rerun",
            "queue.step.judgement",
            "queue.step.eject",
            "queue.step.reconcile",
            "queue.step.sweep",
            "queue.step.file_bug",
            "queue.step.notify",
            "queue.step.record",
            "publish.push_branch",
            "publish.push_forge",
            "publish.pr_create",
            "publish.pr_close",
            "publish.cancel_runs",
            "publish.retire",
            "publish.rerun",
            "publish.record",
            "publish.notify",
            "publish.settle",
            "publish.start_ci",
            "landing.fetch",
            "landing.deliver_pr_merged",
            "landing.deliver_by_content",
            "landing.reopen",
            "landing.event",
            "landing.note",
            "landing.bump_requeue",
            "landing.ask",
            "landing.rebase",
            "landing.confine",
            "landing.force_push",
            "landing.pr_create",
            "landing.pr_automerge",
        ],
        "pushes, merges or asks GitHub through the forge",
    ),
    (
        &["queue.step.pr_topic", "publish.pr_topic"],
        "publishes a pull-request topic to the bus, which the rig does not host",
    ),
    (
        &["content.close.skew_check"],
        "calls a verb the door does not serve",
    ),
    (
        &[
            "heimdall.watch.raise",
            "heimdall.watch.clear",
            "heimdall.watch.refresh",
            "heimdall.watch.fallback",
            "heimdall.watch.alarms",
        ],
        "writes the broker alarm table, which the rig does not host",
    ),
    (
        &["asks.verify.check"],
        "runs a shell predicate and closes through a composed verb the door does not serve",
    ),
    (
        &[
            "incident.settle.note",
            "incident.settle.label",
            "incident.settle.log",
        ],
        "closes and notes through bd and verbs the door does not serve",
    ),
    (
        &[
            "incident.alarms.page",
            "incident.alarms.floor_ask",
            "incident.alarms.attempt",
        ],
        "pages or mails through hosts the rig does not build",
    ),
    (
        &[
            "hel.sweep.pr_tip",
            "hel.sweep.send",
            "hel.sweep.content_on_base",
            "hel.sweep.close_on_land",
            "hel.sweep.archive",
            "hel.sweep.free_worktree",
            "hel.sweep.orphan_worktree",
            "hel.sweep.prune",
            "hel.reap_terminal.destroy_worktree",
            "hel.reap_terminal.remove_scratch",
            "hel.reap_terminal.prune",
            "hel.reap_stale.destroy_worktree",
            "hel.reap_stale.prune",
        ],
        "removes worktrees and prunes checkouts the fixture does not hold",
    ),
    (
        &["mail.tidy.archive"],
        "archives mail, and the rig builds no mail environment",
    ),
    (
        &["duties.mail"],
        "mails the operator, and the rig builds no mail environment",
    ),
    (
        &["asks.moot.check", "asks.moot.resolve"],
        "resolves through the cockpit database, which the rig does not hold",
    ),
    (
        &["broker.exec.run"],
        "runs through the broker journal, which the door does not serve",
    ),
    (
        &[
            "watch.mend.log_append",
            "watch.mend.lift_stop",
            "watch.runtime.file_bump",
            "watch.runtime.metrics",
            "watch.runtime.log",
            "watch.tower.prompt",
            "watch.tower.alarm",
            "watch.tower.clear",
            "watch.tower.drain_check",
            "watch.tower.log",
            "watch.throughput.clear",
        ],
        "launches a release binary, which a unit test does not",
    ),
    (
        &[
            "intake.gh.file_work",
            "intake.gh.file_untrusted",
            "intake.gh.note_seen",
            "intake.gh.close_promoted",
            "intake.gh.digest",
            "intake.gh.unverifiable",
            "intake.gh.publish",
            "intake.gh_closeout.drain",
            "incident.file.run",
            "trigger.groom.file",
            "trigger.warden.file",
            "trigger.mimir.file",
            "intake.filings.file",
            "intake.filings.append",
            "intake.filings.ack",
            "intake.kit_bump.file",
            "intake.kit_bump.amend",
        ],
        "files through the incident library, which launches spira-lc",
    ),
];

/// A look or act that ran and failed before it finished its reads, by a fragment of its error.
const UNREACHED: &[(&str, &str, &str)] = &[
    (
        "asks.observe",
        "plan is not served",
        "its plan verb is not served by the door",
    ),
    (
        "bead-sweep.observe",
        "composed verb",
        "reads the content store, which the door does not hold",
    ),
    (
        "asks.verify.observe",
        "composed verb",
        "reads the content store, which the door does not hold",
    ),
    (
        "asks.moot.observe",
        "composed verb",
        "reads the content store, which the door does not hold",
    ),
    (
        "content.close.observe",
        "composed verb",
        "its second pass reads the content store, which the door does not hold",
    ),
    (
        "hold-sweep.observe",
        "no reconciler configured",
        "needs the reconciler's host, which the rig does not build",
    ),
    (
        "suspension-reminders.observe",
        "no reconciler configured",
        "needs the reconciler's host, which the rig does not build",
    ),
    (
        "sift.observe",
        "spira_landref",
        "reads each repository's land ref, and the fixture holds no repository",
    ),
    (
        "batcher.local.observe",
        "tsd-write",
        "launches a release binary, which a unit test does not",
    ),
    (
        "hel.reap_terminal.observe",
        "cannot read",
        "reads a worktree directory the fixture does not hold",
    ),
    (
        "watch.mend.observe",
        "cannot resolve spira-lc",
        "launches a release binary, which a unit test does not",
    ),
    (
        "watch.refusals.observe",
        "cannot resolve spira-lc",
        "launches a release binary, which a unit test does not",
    ),
    (
        "watch.runtime.observe",
        "cannot resolve spira-lc",
        "launches a release binary, which a unit test does not",
    ),
    (
        "watch.tower.observe",
        "cannot resolve spira-lc",
        "launches a release binary, which a unit test does not",
    ),
    (
        "trigger.mimir.observe",
        "cannot resolve spira-lc",
        "launches a release binary, which a unit test does not",
    ),
    (
        "incident.settle.observe",
        "content list",
        "its content list is not served by the door",
    ),
    (
        "sentinel-pass.stop_doomed",
        "no longer working stacked",
        "the seeded bead is not stacked on a known-red prerequisite",
    ),
    (
        "readiness-dependents.run",
        "SPIRA_LC_STORE_PATH is unset",
        "publishes through the control store's file, which the door does not hold",
    ),
    (
        "sentinel-pass.landing_start",
        "cannot resolve landing-pass",
        "launches a release binary, which a unit test does not",
    ),
    (
        "content.close.close",
        "composed verb",
        "its reconcile-content verb is composed, which the door does not serve",
    ),
    (
        "asks.moot.withdraw",
        "composed verb",
        "its withdraw-ask verb is composed, which the door does not serve",
    ),
    (
        "watch.throughput.close",
        "cannot resolve spira-lc",
        "closes through the incident library, which launches spira-lc",
    ),
    (
        "watch.refusals.file",
        "cannot resolve spira-lc",
        "files through the incident library, which launches spira-lc",
    ),
    (
        "watch.throughput.file",
        "cannot resolve spira-lc",
        "files through the incident library, which launches spira-lc",
    ),
    (
        "cockpit-tier-5s.publish",
        "XDG_RUNTIME_DIR is unset",
        "writes the cockpit document into a runtime directory the fixture does not set",
    ),
    (
        "sift.note",
        "not served by the memory door",
        "its work verb is not served by the door",
    ),
    (
        "sift.supersede",
        "composed verb",
        "its close verb is composed, which the door does not serve",
    ),
    (
        "asks.verify.close",
        "composed verb",
        "its close verb is composed, which the door does not serve",
    ),
    (
        "incident.settle.close",
        "composed verb",
        "its close verb is composed, which the door does not serve",
    ),
    (
        "asks.verify.withdraw",
        "cannot resolve spira-lc",
        "its withdraw-ask verb launches spira-lc, a release binary",
    ),
    (
        "sentinel-pass.content_note",
        "not served by the memory door",
        "its work verb is not served by the door",
    ),
    (
        "lifecycle.section.publish",
        "no run directory",
        "writes to a run directory the door does not hold",
    ),
    (
        "watch.sop_lint.close_incident",
        "cannot resolve spira-lc",
        "closes through the incident library, which launches spira-lc",
    ),
    (
        "watch.sop_lint.file_incident",
        "cannot resolve spira-lc",
        "files through the incident library, which launches spira-lc",
    ),
];

/// Acts run on their own, because the handler requests them only from a state the fixture does not hold. The input is made from the three seeded beads: submitted, working, filed.
type Beads = [String; 3];
type ActInput = fn(&Beads) -> serde_json::Value;
const ACT_INPUTS: &[(&str, ActInput)] = &[
    (
        "supersede-duty.act",
        |b| serde_json::json!({"id": b[1], "succ": b[2], "verb": "Supersede", "note": "n", "done": "d", "fail": "f"}),
    ),
    (
        "readiness-dependents.run",
        |b| serde_json::json!({"through": 1, "keys": [b[0], b[1]]}),
    ),
    ("bead-sweep.repair", |b| serde_json::json!({"ids": [b[2]]})),
    (
        "steward-change.act",
        |b| serde_json::json!({"Landed": {"id": b[0], "tip": "t1", "repo": "spira"}}),
    ),
    (
        "sentinel-pass.lc_event",
        |b| serde_json::json!({"id": b[1], "expect": "WORKING", "version": 1, "kind": r#"{"Submit":{"tip":"0123456789abcdef0123456789abcdef01234567"}}"#}),
    ),
    (
        "sentinel-pass.stop_doomed",
        |b| serde_json::json!({"id": b[1], "label": b[0], "cause": "0123456789abcdef0123456789abcdef01234567"}),
    ),
    (
        "sentinel-pass.lc_fact",
        |b| serde_json::json!({"id": b[1], "kind": "reclaimed", "cause": "stale-lease"}),
    ),
    (
        "asks.moot.withdraw",
        |b| serde_json::json!({"ask": "ask-1", "works": [b[1]]}),
    ),
    (
        "content.close.close",
        |b| serde_json::json!({"id": b[2], "reason": "r", "why": "w"}),
    ),
    (
        "watch.sop_lint.close_incident",
        |b| serde_json::json!({"reference": b[2], "evidence": "moot: e"}),
    ),
    (
        "watch.throughput.close",
        |b| serde_json::json!({"reference": b[2], "evidence": "moot: e"}),
    ),
    (
        "watch.throughput.file",
        |b| serde_json::json!({"repo": "spira", "last_landing": 1, "title": b[2], "body": "b", "line": "l"}),
    ),
    (
        "watch.refusals.file",
        |b| serde_json::json!({"key": b[2], "title": b[2], "body": "b"}),
    ),
    (
        "sift.note",
        |b| serde_json::json!({"id": b[0], "text": "t"}),
    ),
    (
        "sift.send_back",
        |b| serde_json::json!({"id": b[0], "tip": "0123456789abcdef0123456789abcdef01234567", "text": "syntax", "brief": "b"}),
    ),
    (
        "sift.record_pass",
        |b| serde_json::json!({"id": b[0], "tip": "0123456789abcdef0123456789abcdef01234567"}),
    ),
    (
        "sift.supersede",
        |b| serde_json::json!({"id": b[1], "keeper": b[2]}),
    ),
    (
        "asks.verify.close",
        |b| serde_json::json!({"id": b[2], "reason": "r"}),
    ),
    (
        "asks.verify.withdraw",
        |b| serde_json::json!({"id": b[2], "work": b[1]}),
    ),
    (
        "incident.settle.close",
        |b| serde_json::json!({"id": b[2], "text": "t"}),
    ),
    (
        "duties.mark-due",
        |b| serde_json::json!({"duty_id": duty_of(b), "owner": "o", "item": b[1], "condition": "item-state=WORKING", "deadline": 4_000_000_000_i64, "text": "t", "state": "WAITING"}),
    ),
    (
        "duties.mark-overdue",
        |b| serde_json::json!({"duty_id": duty_of(b), "owner": "o", "item": b[1], "condition": "item-state=WORKING", "deadline": 4_000_000_000_i64, "text": "t", "state": "WAITING"}),
    ),
];

/// Declaring rows whose runs record no read: their look is not run, stops short, or never reaches a verb the door records. A row here that records one fails the test, and one that records none and is not here does too.
const SILENT: &[&str] = &[
    "deploy.verdict",
    "asks",
    "design-asks",
    "readiness-dependents",
    "reconciler",
    "hold-sweep",
    "suspension-reminders",
    "sentinel-call",
    "batcher.local",
    "batcher.forge",
    "queue.step",
    "publish",
    "landing",
    "lifecycle.section",
    "content.close",
    "heimdall.watch",
    "asks.verify",
    "incident.alarms",
    "hel.sweep",
    "hel.reap_terminal",
    "roundvm.section",
    "mail.tidy",
    "asks.moot",
    "broker.exec",
    "watch.mend",
    "watch.refusals",
    "watch.sop_lint",
    "watch.runtime",
    "watch.tower",
    "intake.gh",
    "intake.gh_closeout",
    "incident.file",
    "trigger.warden",
    "trigger.mimir",
    "intake.filings",
    "intake.kit_bump",
    "cockpit-tier-60s",
    "cockpit-tier-600s",
    "watch.off_box",
];

/// The rows as they were declared before the audit named their reads, and what each was missing.
const BEFORE: &[(&str, &[&str])] = &[
    ("cockpit-tier-60s", &["deliveries/"]),
    (
        "intake.gh_closeout",
        &[
            "deliveries/",
            "lifecycle/",
            "locks/lifecycle/",
            "readiness/",
        ],
    ),
    ("skuld-drafts", &["locks/lifecycle/"]),
    ("steward-change", &["locks/lifecycle/"]),
    ("duties", &["deliveries/", "locks/lifecycle/", "readiness/"]),
];

/// A pair the audit named that the run does not reach.
const NOT_DRIVEN: &[(&str, &str, &str)] = &[
    (
        "cockpit-tier-60s",
        "deliveries/",
        "its probes recorded no read through the door",
    ),
    (
        "intake.gh_closeout",
        "deliveries/",
        "the drain that reads it asks GitHub through the forge",
    ),
    (
        "intake.gh_closeout",
        "lifecycle/",
        "the drain that reads it asks GitHub through the forge",
    ),
    (
        "intake.gh_closeout",
        "locks/lifecycle/",
        "the drain that reads it asks GitHub through the forge",
    ),
    (
        "intake.gh_closeout",
        "readiness/",
        "the drain that reads it asks GitHub through the forge",
    ),
];

type Ran = Arc<Mutex<Vec<(String, Result<(), String>)>>>;

#[derive(Default)]
struct Drove {
    rows: usize,
    ran: usize,
    unreached: Vec<String>,
    unexplained: Vec<String>,
    doubled: BTreeSet<String>,
    matched: BTreeSet<(String, String)>,
    not_run: Vec<String>,
    acts_ran: BTreeSet<String>,
    acts_not_run: Vec<String>,
    unaccounted: Vec<String>,
}

/// The duty `seed` opens for a row: the store numbers them in the order the rows are seeded.
fn duty_of(b: &Beads) -> String {
    let row: usize = b[0]
        .trim_start_matches("sp-r")
        .trim_end_matches('a')
        .parse()
        .unwrap();
    format!("du-{:08}", row + 1)
}

fn beads(row: usize) -> Beads {
    [
        format!("sp-r{row}a"),
        format!("sp-r{row}b"),
        format!("sp-r{row}c"),
    ]
}

/// Beads in three states, made after a row's first look so that the looks after it find something changed.
fn seed(sock: &std::path::Path, row: usize) {
    let lc = |argv: &[&str]| {
        runtime::socket::lc_call(sock, argv).unwrap_or_else(|e| panic!("seed {argv:?}: {e}"))
    };
    let [a, b, c] = beads(row);
    lc(&["create-bead", &a, "--repo", "spira", "--ready"]);
    lc(&[
        "event",
        "bead",
        &a,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#,
    ]);
    lc(&[
        "event",
        "bead",
        &a,
        "--expect",
        "WORKING",
        "--version",
        "1",
        "--actor",
        "t",
        "--kind",
        r#"{"Submit":{"tip":"0123456789abcdef0123456789abcdef01234567"}}"#,
    ]);
    lc(&[
        "event",
        "bead",
        &a,
        "--expect",
        "SUBMITTED",
        "--version",
        "2",
        "--actor",
        "t",
        "--kind",
        r#"{"Hold":{"kind":"Wait","cause":"unlanded-blocker","detail":""}}"#,
    ]);
    lc(&[
        "event",
        "bead",
        &a,
        "--expect",
        "SUBMITTED",
        "--version",
        "3",
        "--actor",
        "t",
        "--kind",
        r#"{"Unhold":{"kind":"Wait"}}"#,
    ]);
    lc(&["create-bead", &b, "--repo", "spira", "--ready"]);
    lc(&[
        "event",
        "bead",
        &b,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Claim":{"holder":"dwarf-2","lease_until":1767229200}}"#,
    ]);
    lc(&["create-bead", &c, "--repo", "spira"]);
    lc(&[
        "create-duty",
        "--owner",
        "o",
        "--item",
        &b,
        "--when",
        "item-state=WORKING",
        "--deadline",
        "4000000000",
        "--text",
        "t",
    ]);
}

fn not_run_reason(effect: &str) -> Option<&'static str> {
    NOT_RUN
        .iter()
        .find(|n| n.0 == effect)
        .map(|n| n.1)
        .or_else(|| {
            ACTS_NOT_RUN
                .iter()
                .find(|g| g.0.contains(&effect))
                .map(|g| g.1)
        })
}

fn drive(
    row: &'static Task,
    index: usize,
    settings: &Settings,
    effects: &Arc<Effects>,
    sock: &std::path::Path,
    inputs: &[(&str, ActInput)],
    out: &mut Drove,
) {
    let ran: Ran = Arc::default();
    let mut rig = TaskRig::new(1, (row.build)(settings)).unwrap();
    for effect in row.effects {
        let (effects, ran, name) = (effects.clone(), ran.clone(), effect.to_string());
        let runner = row
            .runners
            .iter()
            .find(|r| r.0 == *effect)
            .map(|r| r.1)
            .filter(|_| not_run_reason(effect).is_none());
        rig = rig.double(effect, move |input| {
            let Some(run) = runner else {
                return Ok(String::new());
            };
            let spec = runtime::EffectSpec::keyed(name.clone(), name.clone(), input, 5_000);
            let result = spira_store::lc_call::as_task(row.name, || run(&effects, &name, &spec));
            ran.lock()
                .unwrap()
                .push((name.clone(), result.clone().map(|_| ())));
            result
        });
    }
    let (_, stream, kind) = (row.boot)();
    rig.tick(stream, kind).unwrap();
    let gap = (row.cadence_ms)(settings);
    for round in 0..3 {
        if round == 1 {
            seed(sock, index);
        }
        rig.advance(gap + 1).unwrap();
    }
    out.rows += 1;
    for q in rig.requested() {
        if !runnable(row, &q.name) {
            out.doubled.insert(format!("{}: {}", row.name, q.name));
        }
    }
    for effect in row.effects.iter().filter(|e| !looks(e)) {
        let Some(runner) = row.runners.iter().find(|r| r.0 == *effect) else {
            continue;
        };
        if ran.lock().unwrap().iter().any(|r| r.0 == *effect) {
            continue;
        }
        if let Some(input) = inputs.iter().find(|i| i.0 == *effect) {
            let spec = runtime::EffectSpec::keyed(
                effect.to_string(),
                effect.to_string(),
                (input.1)(&beads(index)).to_string(),
                5_000,
            );
            let result =
                spira_store::lc_call::as_task(row.name, || (runner.1)(effects, effect, &spec));
            ran.lock()
                .unwrap()
                .push((effect.to_string(), result.map(|_| ())));
        } else if let Some(why) = not_run_reason(effect) {
            out.acts_not_run.push(format!("{effect}: {why}"));
        } else {
            out.unaccounted.push(format!("{}: {effect}", row.name));
        }
    }
    for (name, result) in ran.lock().unwrap().iter() {
        out.ran += 1;
        if !looks(name) {
            out.acts_ran.insert(name.clone());
        }
        if let Err(why) = result {
            match UNREACHED.iter().find(|u| u.0 == name && why.contains(u.1)) {
                Some(u) => {
                    out.matched.insert((u.0.to_string(), u.1.to_string()));
                    out.unreached.push(format!("{name}: {}", u.2));
                }
                None => out.unexplained.push(format!("{name}: {why}")),
            }
        }
    }
    for effect in row.effects {
        if let Some(n) = NOT_RUN.iter().find(|n| n.0 == *effect) {
            out.not_run.push(format!("{effect}: {}", n.1));
        }
    }
}

fn runnable(row: &Task, effect: &str) -> bool {
    row.runners.iter().any(|r| r.0 == effect) && not_run_reason(effect).is_none()
}

fn declaring() -> impl Iterator<Item = &'static Task> {
    tasks::all().filter(|t| !matches!(t.reads, Reads::None | Reads::Undeclarable(_)))
}

fn undeclared(
    settings: &Settings,
    read: &BTreeMap<String, Vec<String>>,
    rows: &[Task],
) -> Vec<(String, String)> {
    let said = settings.world.undeclared_in(read, rows.iter()).unwrap();
    serde_json::from_str::<Vec<Undeclared>>(&said)
        .unwrap()
        .into_iter()
        .map(|u| (u.task, u.prefix))
        .collect()
}

fn plant(e: &Effects, _: &str, _: &runtime::EffectSpec) -> Result<String, String> {
    spira_store::lc_call::LcClient::socket(&e.world.lc_socket)
        .call(&["history", "sp-r0a"])
        .map(|r| r.out)
        .map_err(|e| format!("{e:?}"))
}

fn before(row: &Task) -> Task {
    let missing = BEFORE
        .iter()
        .find(|b| b.0 == row.name)
        .map(|b| b.1)
        .unwrap();
    let declared: Vec<&'static str> = row
        .reads
        .declared()
        .into_iter()
        .filter(|p| !missing.contains(p))
        .collect();
    let only: &'static [&'static str] = Box::leak(declared.into_boxed_slice());
    Task {
        reads: Reads::Only(only),
        ..*row
    }
}

fn pairs(found: &[(String, String)]) -> String {
    found
        .iter()
        .map(|(t, p)| format!("{t} {p}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[test_id(tkfuiq1)]
#[test]
fn every_row_declares_the_store_prefixes_its_looks_record_and_a_narrower_row_is_named() {
    let dir = testkit::TempDir::new("task-reads-observed");
    let sock = dir.path().join("lc.sock");
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_LC_SOCKET", sock.to_str().unwrap()),
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_THROUGHPUT_STALL_SECS", "1"),
        ],
    );
    let _env = testkit::env(&[
        ("SPIRA_TOML", toml.to_str()),
        ("XDG_RUNTIME_DIR", run.to_str()),
    ]);
    let door = spira_lc::door::MemoryDoor::serve(&sock).unwrap();
    let mut settings = spira_runtime::fixture::fixture();
    settings.world.lc_socket = sock.clone();
    settings.world.run_dir = run.clone();
    let landing = dir.path().join("landing");
    std::fs::create_dir_all(&landing).unwrap();
    testkit::git(&landing, &["init", "-q", "-b", "local/main"]);
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it; the commit is dated by the environment"
    )]
    let committed = std::process::Command::new("git")
        .arg("-C")
        .arg(&landing)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "spira: land sp-old",
        ])
        .env("GIT_AUTHOR_DATE", "@2 +0000")
        .env("GIT_COMMITTER_DATE", "@2 +0000")
        .output()
        .unwrap();
    assert!(
        committed.status.success(),
        "{}",
        String::from_utf8_lossy(&committed.stderr)
    );
    let map = dir.path().join("repos");
    std::fs::write(
        &map,
        format!("spira|{}|queue.local|local/main\n", landing.display()),
    )
    .unwrap();
    settings.world.repo_map = map;
    settings.world.home_repo = "spira".into();
    let units = Arc::new(runtime::units::ScriptedUnits::new(Arc::new(
        runtime::ports::WallClock,
    )));
    let effects = Arc::new(Effects {
        world: settings.world.clone(),
        units: Some(units),
        ..Effects::default()
    });
    let mut out = Drove::default();
    for (index, row) in declaring().enumerate() {
        drive(row, index, &settings, &effects, &sock, ACT_INPUTS, &mut out);
    }
    let throughput = *tasks::all().find(|t| t.name == "watch.throughput").unwrap();
    let observe = throughput
        .runners
        .iter()
        .find(|r| r.0 == spira_runtime::tasks::e::watch_throughput::OBSERVE)
        .unwrap()
        .1;
    let wall_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let input = serde_json::json!({"now": wall_s + 3_600, "abandon_window_s": 3_600, "stall_s": 1})
        .to_string();
    let spec = runtime::EffectSpec::keyed(
        "watch.throughput.observe",
        "watch.throughput.observe",
        input,
        5_000,
    );
    let aged = spira_store::lc_call::as_task(throughput.name, || {
        observe(&effects, "watch.throughput.observe", &spec)
    })
    .unwrap();
    assert!(
        aged.contains("\"readable\":true"),
        "watch.throughput read the store an hour on: {aged}"
    );
    let read = door.task_reads().unwrap();
    let all: Vec<Task> = tasks::all().copied().collect();
    let silent: Vec<&str> = declaring()
        .map(|t| t.name)
        .filter(|n| !read.contains_key(*n))
        .collect();
    let driven = declaring()
        .filter(|t| t.effects.iter().any(|e| runnable(t, e)))
        .count();
    eprintln!(
        "task-reads: {} rows declare their reads; {driven} have an effect run against the door ({} runs, {} of them stopped short and each is named below); {} effects of theirs were answered by a double and not run; {} rows recorded reads\n  acts run: {:?}\n  acts not run: {:?}\n  stopped short: {:?}\n  looks not run: {:?}\n  rows whose runs recorded no read: {silent:?}\n  answered by a double: {:?}",
        out.rows, out.ran, out.unreached.len(), out.doubled.len(), read.len(), out.acts_ran, out.acts_not_run, out.unreached.iter().collect::<BTreeSet<_>>(), out.not_run, out.doubled,
    );

    assert!(
        out.unaccounted.is_empty(),
        "acts that are neither run nor named in ACTS_NOT_RUN: {:#?}",
        out.unaccounted
    );
    let unused: Vec<_> = ACT_INPUTS
        .iter()
        .map(|i| i.0)
        .filter(|n| !out.acts_ran.contains(*n))
        .collect();
    assert!(
        unused.is_empty(),
        "ACT_INPUTS names acts that no declaring row ran: {unused:?}"
    );
    let stale: Vec<_> = ACTS_NOT_RUN
        .iter()
        .flat_map(|g| g.0.iter())
        .filter(|n| {
            out.acts_ran.contains(**n)
                || !out
                    .acts_not_run
                    .iter()
                    .any(|r| r.starts_with(&format!("{n}: ")))
        })
        .collect();
    assert!(
        stale.is_empty(),
        "ACTS_NOT_RUN names acts that were run, or that no declaring row has: {stale:?}"
    );
    assert!(
        out.unexplained.is_empty(),
        "an effect stopped short with no reason named in UNREACHED: {:#?}",
        out.unexplained
    );
    let stale: Vec<_> = UNREACHED
        .iter()
        .filter(|u| !out.matched.contains(&(u.0.to_string(), u.1.to_string())))
        .collect();
    assert!(
        stale.is_empty(),
        "UNREACHED names a stop that did not happen: {stale:?}"
    );
    assert_eq!(
        out.rows,
        declaring().count(),
        "every declaring row was driven"
    );
    assert!(
        read.len() >= 12,
        "rows that recorded reads fell to {}: a call is reaching the door under no task again",
        read.len()
    );
    assert!(
        out.ran >= driven,
        "each row with a look ran it at least once: {} runs, {driven} rows",
        out.ran
    );
    let unnamed: Vec<&&str> = silent.iter().filter(|n| !SILENT.contains(n)).collect();
    assert!(
        unnamed.is_empty(),
        "rows whose runs record no read, and SILENT does not name them: {unnamed:?}"
    );
    let recorded_after_all: Vec<&&str> = SILENT.iter().filter(|n| read.contains_key(**n)).collect();
    assert!(
        recorded_after_all.is_empty(),
        "SILENT names rows that record reads: {recorded_after_all:?}"
    );
    let found = undeclared(&settings, &read, &all);
    assert!(
        found.is_empty(),
        "read and not declared by the row: {}",
        pairs(&found)
    );

    let row = *tasks::all().find(|t| t.name == "hel.reap_stale").unwrap();
    let narrower = Task {
        reads: Reads::Only(&["lifecycle/", "planning/"]),
        ..row
    };
    let named = undeclared(&settings, &read, &[narrower]);
    assert!(
        named.contains(&("hel.reap_stale".to_string(), "readiness/".to_string())),
        "control: a row that reads past its declaration is named: {named:?}"
    );
    let as_looks = Task {
        reads: Reads::Looks {
            wakes: &["lifecycle/", "planning/"],
            looks: &["readiness/", "locks/lifecycle/"],
        },
        ..row
    };
    assert_eq!(
        undeclared(&settings, &read, &[as_looks]),
        [],
        "control: a prefix declared as a look is not named"
    );

    let groom = *tasks::all().find(|t| t.name == "trigger.groom").unwrap();
    let planted: &'static Task = Box::leak(Box::new(Task {
        runners: &[("trigger.groom.observe", plant)],
        ..groom
    }));
    drive(
        planted,
        declaring().count(),
        &settings,
        &effects,
        &sock,
        ACT_INPUTS,
        &mut Drove::default(),
    );
    let after = door.task_reads().unwrap();
    let named = undeclared(&settings, &after, &[*planted]);
    assert!(named.contains(&("trigger.groom".to_string(), "history/".to_string())), "control: an effect added to a row that reads an undeclared prefix is run, recorded and named: {named:?}");
    let declared = Task {
        reads: Reads::Looks {
            wakes: &["planning/", "lifecycle/"],
            looks: &["readiness/", "locks/lifecycle/", "history/"],
        },
        ..*planted
    };
    assert_eq!(
        undeclared(&settings, &after, &[declared]),
        [],
        "control: the same read declared as a look is not named"
    );

    let planted_act: &'static Task = Box::leak(Box::new(Task {
        name: "planted-act",
        runners: &[("trigger.groom.file", plant)],
        ..groom
    }));
    let act_inputs: &[(&str, ActInput)] = &[("trigger.groom.file", |_| serde_json::json!({}))];
    let mut ran = Drove::default();
    drive(
        planted_act,
        declaring().count() + 1,
        &settings,
        &effects,
        &sock,
        act_inputs,
        &mut ran,
    );
    assert!(
        ran.acts_ran.contains("trigger.groom.file"),
        "control: the planted act is run, not answered by a double: {:?}",
        ran.acts_ran
    );
    assert!(
        !after.contains_key("planted-act"),
        "control: the planted act's task had recorded nothing before it ran"
    );
    let after = door.task_reads().unwrap();
    let named = undeclared(&settings, &after, &[*planted_act]);
    assert!(
        named.contains(&("planted-act".to_string(), "history/".to_string())),
        "control: an act that reads an undeclared prefix is run, recorded and named: {named:?}"
    );
    let declared = Task {
        reads: Reads::Looks {
            wakes: &["planning/", "lifecycle/"],
            looks: &["readiness/", "locks/lifecycle/", "history/"],
        },
        ..*planted_act
    };
    assert_eq!(
        undeclared(&settings, &after, &[declared]),
        [],
        "control: the same act's read declared as a look is not named"
    );

    let mut reached = vec![];
    for (name, missing) in BEFORE {
        let was = before(tasks::all().find(|t| t.name == *name).unwrap());
        let found = undeclared(&settings, &read, &[was]);
        for prefix in *missing {
            let pair = (name.to_string(), prefix.to_string());
            let said = found.contains(&pair);
            let listed = NOT_DRIVEN.iter().find(|n| n.0 == *name && n.1 == *prefix);
            assert!(
                said != listed.is_some(),
                "{name} {prefix}: {}",
                if said {
                    "named, and also listed as not driven"
                } else {
                    "neither named nor listed as not driven"
                }
            );
            if said {
                reached.push(pair);
            }
        }
    }
    eprintln!("control: of the {} pairs the audit named, the run names {} ({}) and lists {} as not driven", BEFORE.iter().map(|b| b.1.len()).sum::<usize>(), reached.len(), pairs(&reached), NOT_DRIVEN.len());
    assert!(
        !reached.is_empty(),
        "control: the run names none of the pairs the audit named"
    );
}
