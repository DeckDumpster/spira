//! A gate red is judged again on the same tip once the deny list it was judged under is no longer
//! in force. The item stays REWORK and claimable while the gate runs; only the verdict moves it,
//! and nothing here charges an attempt.

use super::{blocks_gate, Flow, Pass, Walk};
use crate::gateq::{GateQueue, Job as GateJob};
use crate::lifecycle::Red;
use crate::model::{BeadRow, GateOutcome, GateRun, JudgedRed};
use crate::order::{basefail_fix_decision, is_base_fix};
use crate::util::tail_lines;
use spira_config::unit_tier::DenyList;
use std::cell::Cell;

impl Pass<'_> {
    /// Unclaimed REWORK whose branch is still at the tip of a red a deny list shaped.
    pub(super) fn may_rejudge(&self, w: &Walk, br: &str, bead: &BeadRow) -> bool {
        bead.state == "REWORK"
            && !bead.superseded
            && !bead.has_label(&self.s.cutover_label)
            && self
                .repos
                .iter()
                .any(|r| r.name == bead.repo && r.path == w.repo.path)
            && !self.procs.holder_alive(&bead.id)
            && bead.red.as_ref().is_some_and(|red| {
                self.git.rev_parse(&w.repo.path, br).as_deref() == Some(red.tip.as_str())
            })
    }

    pub(super) fn rejudge(&self, w: &Walk, br: &str, id: &str, bead: &BeadRow) -> Flow {
        let Some(red) = bead.red.as_ref() else {
            return Flow::Next;
        };
        let (name, tip) = (&w.repo.name, red.tip.as_str());
        let holds = self.holds_after_expired_wait(id, bead);
        if blocks_gate(&holds) {
            self.log(&format!(
                "CHECK6 {id}: {br} is held ({}) — not re-judged until the hold lifts",
                holds.join(", ")
            ));
            return Flow::Next;
        }
        let q = GateQueue::new(&self.s.run);
        if self.s.gate_worker {
            // A verdict under the red's own list is the red again, not a re-judge of it.
            if let Some(d) = q
                .take_done(name, br, tip)
                .filter(|d| !d.run.unjudged() && d.run.deny_judged() != red.deny)
            {
                return self.rejudge_apply(w, br, id, bead, tip, d.run);
            }
        }
        if !self.deny_list_changed(id, red) {
            return Flow::Next;
        }
        self.drop_foreign_backoff(br, id, tip);
        if self
            .files
            .backing_off(br, tip, &self.base_sha(w), self.clock.now())
        {
            self.log(&format!(
                "CHECK6 {id}: {br} at {tip} had no verdict lately — not re-judged yet"
            ));
            return Flow::Next;
        }
        let waiting = format!("The test-registry deny list is no longer the one {name}'s gate judged {br} red under at {tip}. This item is waiting on a re-judge of that same tip: no commit or session is needed. A builder who claims it takes it over, and the re-judge then records nothing on it.");
        if self.s.gate_worker {
            let fix = is_base_fix(bead.external_ref.as_deref(), name);
            match q.enqueue(&GateJob::new(name, br, id, tip, fix).with_priority(bead.priority).with_express(bead.express)) {
                Ok(true) => {
                    self.log(&format!("CHECK6 {id}: deny list changed since the red — {br} queued for gate-worker at {tip}"));
                    self.lib.note(id, &waiting);
                }
                Ok(false) => self.log(&format!("CHECK6 {id}: {br} is already with gate-worker at {tip}")),
                Err(e) => self.log(&format!("CHECK6 {id}: could not queue {br} for gate-worker ({e}) — not re-judged this pass")),
            }
            return Flow::Next;
        }
        if !self.budget_allows(bead, name, id) {
            return Flow::BudgetCut;
        }
        self.lib.note(id, &waiting);
        let g = self.run_gate(name, br, id);
        self.rejudge_apply(w, br, id, bead, tip, g)
    }

    fn deny_list_changed(&self, id: &str, red: &JudgedRed) -> bool {
        match self
            .tools
            .deny_list()
            .and_then(|text| DenyList::parse(&text))
        {
            Ok(list) => list.judged_id(id) != red.deny,
            Err(e) => {
                self.log(&format!("CHECK6 {id}: cannot read the deny list ({e}) — its red is not re-judged this pass"));
                false
            }
        }
    }

    fn rejudge_apply(
        &self,
        w: &Walk,
        br: &str,
        id: &str,
        bead: &BeadRow,
        tip: &str,
        g: GateRun,
    ) -> Flow {
        let name = &w.repo.name;
        let reason = g.reason_or("unspecified");
        if reason == "cancelled" {
            return Flow::Next;
        }
        if self.git.rev_parse(&w.repo.path, br).unwrap_or_default() != tip {
            self.log(&format!(
                "CHECK6 {id}: {br} moved during the re-judge — verdict on {tip} not recorded"
            ));
            return Flow::Next;
        }
        let st = self.bead_lc_state(id);
        if st != "REWORK" {
            self.log(&format!(
                "CHECK6 {id}: bead is now {st} — the re-judge of {br} records nothing"
            ));
            return Flow::Next;
        }
        let certifies_nothing = g.outcome == GateOutcome::NoVerdict
            && reason == spira_config::gate_source::CERTIFIES_NOTHING;
        let base_fix = g.outcome == GateOutcome::BaseFail
            && basefail_fix_decision(bead.external_ref.as_deref(), name, &g.out);
        if g.outcome == GateOutcome::Pass || certifies_nothing || base_fix {
            if !self.lc_certify(id, tip, "rejudged", "") {
                return Flow::Next;
            }
            if !w.repo.mode.queued() {
                return Flow::Next;
            }
            let submitted = BeadRow {
                state: "SUBMITTED".into(),
                reason: None,
                red: None,
                ..bead.clone()
            };
            return self.certify_judge(w, br, id, &submitted, tip, g, &Cell::new(false));
        }
        self.note_gate_run(br, tip, &g);
        match g.outcome {
            GateOutcome::Fail => {
                self.files.clear_noverdict(br);
                self.files.note_gate_judged(br);
                self.settle_unjudged(name, br, tip, "fail");
                let (step, message) = g.red_at();
                let red = Red {
                    reason: &reason,
                    step: &step,
                    message: &message,
                    deny: g.deny_judged(),
                };
                match self.lc.rejudge_red(id, tip, &red) {
                    Ok(_) => self.lib.note(id, &format!("Re-judged under the changed deny list: {br} is still red at {tip} ({reason}). Nothing is charged for this run.\nFailed step: {step}\nMessage: {message}\n\n{}", tail_lines(&g.out, 20))),
                    Err(e) => self.log(&format!("CHECK6 {id}: LIFECYCLE: the re-judge red at {tip} did not happen ({e})")),
                }
            }
            GateOutcome::BaseFail => {
                self.settle_unjudged(name, br, tip, "base-fail");
                self.base_fail(w, br, id, bead, tip, &g);
                self.files.hold_for_base(
                    br,
                    tip,
                    &self.base_sha(w),
                    self.clock.now() + self.s.noverdict_class_window.max(0) as u64,
                );
            }
            _ => {
                self.no_verdict_path(w, br, id, tip, &g, &reason, false);
            }
        }
        Flow::Next
    }
}
