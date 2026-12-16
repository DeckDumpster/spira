//! `status`: say what is there and change nothing.

use super::ports::{ConciergePane, Ctx};
use super::record::{self, Outcome};
use super::up::{rotation_unit, scope_report};

pub(super) fn outcome_word(o: Outcome) -> &'static str {
    match o {
        Outcome::Confirmed => "confirmed",
        Outcome::Unconfirmed => "UNCONFIRMED",
        Outcome::Failed => "FAILED",
        Outcome::Refused => "REFUSED",
    }
}

pub fn status(x: &mut Ctx) -> i32 {
    x.term
        .out(&format!("release: {}", x.conf.release.display()));

    x.term.out("== world");
    let world = x.run(&x.conf.bin("world"), &["status"]); // BDQ_READ_CONSIDERED="the world program's own state, no bead"
    for l in world.stdout.lines().take(3) {
        x.term.out(l);
    }

    x.term.out("== concierge resume id");
    match x.conf.recorded_session() {
        Some((id, cwd)) => {
            x.term.out(&id);
            x.term.out(&cwd);
        }
        None => x.term.out("(none recorded)"),
    }

    x.term.out("== cockpit");
    let cockpit = x.cockpit_sh(&["status"]); // BDQ_READ_CONSIDERED="the cockpit launcher's own state, no bead"
    for l in cockpit.text().lines() {
        x.term.out(&format!("  {l}"));
    }

    if let Ok(ConciergePane::Dead { printed }) = x.host.panes.concierge() {
        x.term.out("== what the dead concierge pane printed");
        for l in printed {
            x.term.out(&format!("  | {l}"));
        }
    }

    x.term.out("== session scope");
    for l in scope_report(x) {
        x.term.out(&l);
    }

    x.term.out("== last rotation");
    match record::last(x.conf) {
        None => x.term.out("(none recorded)"),
        Some(l) => {
            x.term.out(&format!("started {}", record::utc(l.started)));
            match l.ended {
                Some((at, outcome, detail)) => x.term.out(&format!(
                    "ended {} {}{}",
                    record::utc(at),
                    outcome_word(outcome),
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(" — {detail}")
                    }
                )),
                None => {
                    let unit = rotation_unit();
                    let alive = matches!(
                        x.host.sysd.state(&unit),
                        Ok(super::ports::UnitState::Active | super::ports::UnitState::Activating)
                    );
                    x.term.out(if alive {
                        "not ended: the rotation is still running"
                    } else {
                        "not ended: the rotation stopped without recording an outcome"
                    });
                }
            }
        }
    }
    0
}
