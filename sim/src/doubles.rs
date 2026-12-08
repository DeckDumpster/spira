//! Effect doubles: the runner a simulated host answers effects with. A name with no double is
//! refused with the production runner's own text, so the handler sees what it would see live.

use std::collections::BTreeMap;
use std::sync::Mutex;

use runtime::host::EffectRunner;
use runtime::EffectSpec;

pub type Double = Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

#[derive(Default)]
pub struct Doubles {
    by_name: BTreeMap<String, Double>,
    asked: Mutex<Vec<String>>,
}

impl Doubles {
    pub fn double(
        mut self,
        name: &str,
        f: impl Fn(&str) -> Result<String, String> + Send + Sync + 'static,
    ) -> Self {
        self.by_name.insert(name.into(), Box::new(f));
        self
    }

    /// Every effect name this runner has a double for, sorted.
    pub fn names(&self) -> Vec<String> {
        self.by_name.keys().cloned().collect()
    }

    /// Every effect name asked for, in the order it was run.
    pub fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl EffectRunner for Doubles {
    fn run(&self, _key: &str, spec: &EffectSpec) -> Result<String, String> {
        self.asked
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(spec.name.clone());
        match self.by_name.get(&spec.name) {
            Some(f) => f(&spec.input),
            None => Err(format!("no runner for effect {}", spec.name)),
        }
    }
}

/// Every task row of the service (spira-runtime's `tasks::all()`) with the effects its row
/// declares, by name, in any order: the check compares the rows as a set. Named here, not read from the table, so a task that
/// gains an effect fails T4 until the simulator can answer it; spira-runtime's
/// `the_sim_names_a_double_for_every_effect_of_every_row` prints this list
/// when the two disagree.
pub const TASK_EFFECTS: &[(&str, &[&str])] = &[
    ("heartbeat", &["heartbeat.ping"]),
    (
        "forge-hook",
        &["forge-hook.funnel-returned", "watch.publish"],
    ),
    ("topic-feed", &["topic-feed.activating", "watch.publish"]),
    (
        "margin-comments",
        &["margin.deliver", "margin.publish", "watch.publish"],
    ),
    (
        "deploy.verdict",
        &["deploy.verdict.observe", "operator.note", "watch.publish"],
    ),
    (
        "cr-cadence",
        &["cr-cadence.observe", "cr-cadence.open", "watch.publish"],
    ),
    ("asks", &["asks.observe", "watch.publish"]),
    ("design-asks", &["design-asks.observe", "watch.publish"]),
    ("brain-dirty", &["brain-dirty.observe", "watch.publish"]),
    ("claim-count", &["claim-count.observe", "watch.publish"]),
    ("wake-audit", &["wake-audit.reads", "watch.publish"]),
    ("writer-grants", &["writer-grants.observe", "watch.publish"]),
    ("skuld-drafts", &["skuld-drafts.observe", "watch.publish"]),
    (
        "steward-change",
        &["steward-change.observe", "steward-change.act", "watch.publish"],
    ),
    (
        "supersede-duty",
        &[
            "supersede-duty.observe",
            "supersede-duty.act",
            "watch.publish",
        ],
    ),
    (
        "bead-sweep",
        &["bead-sweep.observe", "bead-sweep.repair", "watch.publish"],
    ),
    (
        "publish-backlog",
        &["publish-backlog.observe", "watch.publish"],
    ),
    ("overrides", &["overrides.apply", "watch.publish"]),
    (
        "readiness-dependents",
        &["readiness-dependents.look", "readiness-dependents.run"],
    ),
    ("reconciler", &["reconciler.pass"]),
    ("hold-sweep", &["hold-sweep.observe", "hold-sweep.record"]),
    (
        "suspension-reminders",
        &["suspension-reminders.observe", "suspension-reminders.mail"],
    ),
    (
        "flow.watch",
        &["flow.watch.observe", "flow.watch.status", "flow.watch.mail"],
    ),
    (
        "sentinel-call",
        &[
            "sentinel-call.observe",
            "sentinel-call.unit_start",
            "sentinel-call.preempt",
            "sentinel-call.preempt_log",
            "sentinel-call.metric",
            "sentinel-call.hold_lift",
        ],
    ),
    (
        "sentinel-pass",
        &[
            "sentinel-pass.observe",
            "sentinel-pass.lc_event",
            "sentinel-pass.lc_hold",
            "sentinel-pass.lc_unhold",
            "sentinel-pass.lc_fact",
            "sentinel-pass.lc_close",
            "sentinel-pass.content_label",
            "sentinel-pass.content_note",
            "sentinel-pass.recompute_blocked",
            "sentinel-pass.stop_holder",
            "sentinel-pass.stop_doomed",
            "sentinel-pass.landing_start",
            "sentinel-pass.watchtower",
            "sentinel-pass.strand",
            "sentinel-pass.pilgrimage_close",
            "sentinel-pass.ask",
            "sentinel-pass.incident_event",
            "sentinel-pass.reflect",
            "sentinel-pass.phase_metric",
        ],
    ),
    (
        "sift",
        &[
            "sift.observe",
            "sift.fetch_base",
            "sift.note",
            "sift.send_back",
            "sift.record_pass",
            "sift.supersede",
        ],
    ),
    (
        "batcher.local",
        &[
            "unit.facts",
            "unit.stop",
            "batcher.local.observe",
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
        ],
    ),
    (
        "batcher.forge",
        &[
            "unit.facts",
            "batcher.forge.observe",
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
    ),
    (
        "queue.step",
        &[
            "unit.facts",
            "queue.step.observe",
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
            "watch.publish",
            "queue.step.pr_topic",
        ],
    ),
    (
        "publish",
        &[
            "publish.observe",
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
            "publish.pr_topic",
        ],
    ),
    (
        "gate.worker",
        &[
            "gate.worker.observe",
            "gate.worker.tip",
            "gate.worker.claim",
            "gate.worker.discard",
            "gate.worker.retain_output",
            "gate.worker.complete",
            "gate.worker.recover",
            "unit.start",
        ],
    ),
    (
        "landing",
        &[
            "landing.observe",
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
    ),
    (
        "sweep.target",
        &[
            "sweep.target.observe",
            "sweep.target.remove_target",
            "sweep.target.remove_foreign_run",
            "sweep.target.remove_hand_target",
        ],
    ),
    (
        "submission-provision",
        &[
            "submission-provision.observe",
            "submission-provision.cert_renew",
            "submission-provision.config_set",
            "submission-provision.password_write",
            "submission-provision.firewall_open",
            "submission-provision.unit_restart",
            "watch.publish",
        ],
    ),
    ("lifecycle.section", &["lifecycle.section.publish"]),
    (
        "content.close",
        &[
            "content.close.observe",
            "content.close.skew_check",
            "content.close.close",
        ],
    ),
    (
        "heimdall.watch",
        &[
            "heimdall.watch.observe",
            "heimdall.watch.raise",
            "heimdall.watch.clear",
            "heimdall.watch.refresh",
            "heimdall.watch.fallback",
            "heimdall.watch.alarms",
            "heimdall.watch.broker",
        ],
    ),
    (
        "incident.settle",
        &[
            "incident.settle.observe",
            "incident.settle.close",
            "incident.settle.note",
            "incident.settle.label",
            "incident.settle.log",
        ],
    ),
    (
        "incident.alarms",
        &[
            "incident.alarms.observe",
            "incident.alarms.page",
            "incident.alarms.floor_ask",
            "incident.alarms.attempt",
            "incident.alarms.publish",
        ],
    ),
    (
        "mail.answers",
        &[
            "mail.answers.observe",
            "mail.answers.note",
            "mail.answers.close",
            "mail.answers.lift",
            "mail.answers.answer",
            "mail.answers.inbox",
            "mail.answers.mark",
            "mail.publish",
            "watch.publish",
        ],
    ),
    (
        "asks.verify",
        &[
            "asks.verify.observe",
            "asks.verify.check",
            "asks.verify.close",
            "asks.verify.withdraw",
            "watch.publish",
        ],
    ),
    (
        "hel.sweep",
        &[
            "hel.sweep.observe",
            "hel.sweep.pr_tip",
            "hel.sweep.send",
            "hel.sweep.content_on_base",
            "hel.sweep.close_on_land",
            "hel.sweep.archive",
            "hel.sweep.free_worktree",
            "hel.sweep.orphan_worktree",
            "hel.sweep.prune",
        ],
    ),
    (
        "hel.reap_terminal",
        &[
            "hel.reap_terminal.observe",
            "hel.reap_terminal.destroy_worktree",
            "hel.reap_terminal.remove_scratch",
            "hel.reap_terminal.prune",
        ],
    ),
    (
        "hel.reap_stale",
        &[
            "hel.reap_stale.observe",
            "hel.reap_stale.destroy_worktree",
            "hel.reap_stale.prune",
        ],
    ),
    (
        "sweep.reclaim",
        &[
            "sweep.reclaim.observe",
            "sweep.reclaim.trim_cache",
            "sweep.reclaim.maintain",
            "sweep.reclaim.remove_tmp",
            "sweep.reclaim.cap_log",
        ],
    ),
    (
        "asks.moot",
        &[
            "asks.moot.observe",
            "asks.moot.check",
            "asks.moot.resolve",
            "asks.moot.withdraw",
        ],
    ),
    ("mail.tidy", &["mail.tidy.observe", "mail.tidy.archive"]),
    ("sweep.tsd", &["sweep.tsd.observe", "sweep.tsd.prune"]),
    (
        "roundvm.section",
        &["roundvm.section.observe", "roundvm.section.publish"],
    ),
    (
        "sweep.archive",
        &[
            "sweep.archive.observe",
            "sweep.archive.store",
            "sweep.archive.index",
            "sweep.archive.reclaim",
        ],
    ),
    (
        "watch.perf",
        &[
            "watch.perf.observe",
            "watch.perf.log",
            "watch.perf.slow_sample",
            "watch.perf.metrics",
            "watch.publish",
        ],
    ),
    (
        "watch.skew",
        &[
            "watch.skew.observe",
            "watch.skew.escalate",
            "watch.skew.log",
            "watch.skew.refresh",
        ],
    ),
    (
        "watch.refusals",
        &["watch.refusals.observe", "watch.refusals.file"],
    ),
    (
        "watch.runtime",
        &[
            "watch.runtime.observe",
            "watch.runtime.file_bump",
            "watch.runtime.metrics",
            "watch.runtime.log",
        ],
    ),
    (
        "watch.tower",
        &[
            "watch.tower.observe",
            "watch.tower.prompt",
            "watch.tower.alarm",
            "watch.tower.clear",
            "watch.tower.drain_check",
            "watch.tower.log",
        ],
    ),
    (
        "watch.mend",
        &[
            "watch.mend.observe",
            "watch.mend.log_append",
            "watch.mend.lift_stop",
        ],
    ),
    ("broker.exec", &["broker.exec.observe", "broker.exec.run"]),
    (
        "lc.ship",
        &["lc.ship.observe", "lc.ship.drain", "lc.ship.drain_snapshot"],
    ),
    ("watch.off_box", &["watch.off_box.observe", "watch.publish"]),
    (
        "watch.sop_lint",
        &[
            "watch.sop_lint.observe",
            "watch.sop_lint.file_incident",
            "watch.sop_lint.close_incident",
        ],
    ),
    (
        "inbox.notify",
        &[
            "inbox.notify.observe",
            "inbox.notify.ask",
            "inbox.notify.sop_match",
            "unit.start",
            "inbox.notify.sop_applied",
            "inbox.notify.concierge_note",
            "inbox.notify.mail_health",
        ],
    ),
    (
        "incident.probe",
        &["incident.probe.observe", "incident.probe.send"],
    ),
    (
        "watch.ci_spill",
        &["watch.ci_spill.observe", "watch.publish"],
    ),
    ("watch.dwarf_usage", &["watch.dwarf_usage.sample"]),
    ("watch.unit_usage", &["watch.unit_usage.sample"]),
    (
        "watch.backup_age",
        &["watch.backup_age.observe", "watch.backup_age.mail"],
    ),
    (
        "watch.store_unit",
        &[
            "watch.store_unit.observe",
            "watch.store_unit.mail",
            "watch.publish",
        ],
    ),
    (
        "watch.pass_rate",
        &["watch.pass_rate.observe", "watch.pass_rate.mail"],
    ),
    (
        "watch.throughput",
        &[
            "watch.throughput.observe",
            "watch.throughput.file",
            "watch.throughput.clear",
            "watch.throughput.close",
            "watch.publish",
        ],
    ),
    (
        "watch.transitions",
        &[
            "watch.transitions.observe",
            "watch.transitions.log_append",
            "watch.publish",
        ],
    ),
    (
        "intake.gh",
        &[
            "intake.gh.observe",
            "intake.gh.file_work",
            "intake.gh.file_untrusted",
            "intake.gh.note_seen",
            "intake.gh.close_promoted",
            "intake.gh.digest",
            "intake.gh.unverifiable",
            "intake.gh.publish",
            "watch.publish",
        ],
    ),
    (
        "trigger.groom",
        &["trigger.groom.observe", "trigger.groom.file"],
    ),
    (
        "intake.gh_closeout",
        &["intake.gh_closeout.observe", "intake.gh_closeout.drain"],
    ),
    (
        "trigger.warden",
        &["trigger.warden.observe", "trigger.warden.file"],
    ),
    (
        "trigger.mimir",
        &["trigger.mimir.observe", "trigger.mimir.file"],
    ),
    (
        "incident.file",
        &["incident.file.observe", "incident.file.run"],
    ),
    (
        "persona.ops",
        &[
            "persona.ops.observe",
            "persona.ops.intake_install",
            "persona.ops.brief",
            "unit.start",
            "unit.stop",
            "persona.ops.ledger",
            "persona.ops.cleanup",
            "watch.publish",
        ],
    ),
    (
        "intake.filings",
        &[
            "intake.filings.observe",
            "intake.filings.file",
            "intake.filings.append",
            "intake.filings.ack",
            "watch.publish",
        ],
    ),
    (
        "intake.kit_bump",
        &[
            "intake.kit_bump.observe",
            "intake.kit_bump.file",
            "intake.kit_bump.amend",
        ],
    ),
    (
        "duties",
        &[
            "duties.look",
            "duties.mark-due",
            "duties.mark-overdue",
            "duties.mail",
            "watch.publish",
        ],
    ),
    (
        "cockpit.ensure",
        &["cockpit.ensure.observe", "unit.start_installed"],
    ),
    (
        "cockpit-tier-5s",
        &["cockpit-tier-5s.observe", "cockpit-tier-5s.publish"],
    ),
    (
        "cockpit-tier-60s",
        &["cockpit-tier-60s.observe", "cockpit-tier-60s.publish"],
    ),
    (
        "cockpit-tier-600s",
        &["cockpit-tier-600s.observe", "cockpit-tier-600s.publish"],
    ),
    ("mail.wake", &["mail.wake.observe", "mail.wake.wake"]),
    (
        "concierge.ensure",
        &[
            "concierge.ensure.observe",
            "unit.start_installed",
            "concierge.ensure.alert",
        ],
    ),
];

/// The effects several tasks share (spira-runtime's `tasks::SHARED`): the watch publish and the
/// unit manager's verbs. `sim::units::with_units` replaces the latter with a scripted manager.
pub const SHARED_EFFECTS: &[&str] = &[
    "watch.publish",
    "unit.start",
    "unit.stop",
    "unit.restart",
    "unit.facts",
    "unit.start_installed",
];

/// Every effect name `TASK_EFFECTS` and `SHARED_EFFECTS` hold, each once, sorted.
pub fn service_effects() -> Vec<&'static str> {
    let mut out: Vec<&'static str> = TASK_EFFECTS
        .iter()
        .flat_map(|(_, es)| es.iter().copied())
        .chain(SHARED_EFFECTS.iter().copied())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A double answering an empty object.
fn quiet(d: Doubles, name: &str) -> Doubles {
    d.double(name, |_| Ok("{}".to_string()))
}

/// The service's task table in a quiet world: every effect of every row, ported or pending,
/// succeeds with an empty object. An act does nothing; an observe whose snapshot needs fields
/// reads as no answer, so the task stays idle. A scenario that needs a world replaces the
/// doubles it cares about.
pub fn service() -> Doubles {
    service_effects()
        .into_iter()
        .fold(Doubles::default(), quiet)
}
