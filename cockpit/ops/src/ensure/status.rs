//! `status`: say what is there and change nothing.

use super::ports::{ConciergePane, Ctx};
use super::record::{self, Outcome};
use super::up::scope_report;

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

    for p in x.conf.profiles.clone() {
        x.term.out(&format!("== profile {}", p.name));
        let provider = super::provider::Provider { profile: &p };
        match provider
            .identity(x)
            .and_then(|i| Ok((i, provider.status(x)?)))
        {
            Ok((i, s)) => x.term.out(&format!(
                "session {}; ready {}; busy {}",
                i.session.as_deref().unwrap_or("none"),
                s.ready,
                if s.busy.is_empty() {
                    "no".to_string()
                } else {
                    s.busy.join(", ")
                }
            )),
            Err(e) => x.term.out(&format!("unreadable: {e}")),
        }
        match x.host.panes.profile_pane(&p.name) {
            Ok(Some(pane)) => x.term.out(&format!(
                "pane {}{}",
                pane.id,
                if pane.dead { " (dead)" } else { "" }
            )),
            Ok(None) => x.term.out("no pane"),
            Err(e) => x.term.out(&format!("panes unreadable: {e}")),
        }
        if let Some(l) = record::last(&x.conf.for_profile(&p.name)) {
            x.term.out(&format!(
                "last rotation {} started {}: {}",
                l.id,
                record::utc(l.started),
                l.ended
                    .map_or("not ended".to_string(), |(_, o, _)| outcome_word(o)
                        .to_string())
            ));
        }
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
                    let unit = x.conf.rotation_unit();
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
