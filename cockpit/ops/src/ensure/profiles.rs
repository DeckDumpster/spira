//! The registered Concierge profiles: each has a provider that runs its session and a pane of its
//! own in the cockpit. The built-in Claude profile is [`super::up`] and [`super::rotate`].

use super::conf::Profile;
use super::ports::Ctx;
use super::provider::Provider;
use super::record::Outcome;
use super::rotate::{alert, begun, finish, say, RotateArgs};

/// Every registered profile has a live session and a pane showing it; a live pane is left as it is.
pub fn ensure_panes(x: &mut Ctx) -> bool {
    let profiles = x.conf.profiles.clone();
    let each: Vec<bool> = profiles.iter().map(|p| ensure_pane(x, p)).collect();
    each.iter().all(|ok| *ok)
}

fn ensure_pane(x: &mut Ctx, profile: &Profile) -> bool {
    let unit = x.conf.for_profile(&profile.name).rotation_unit();
    if x.host.sysd.state(&unit).is_ok_and(|s| {
        matches!(
            s,
            super::ports::UnitState::Active | super::ports::UnitState::Activating
        )
    }) {
        x.term.out(&format!(
            "profile {}: a rotation is in flight; left to it",
            profile.name
        ));
        return true;
    }
    let provider = Provider { profile };
    let name = &profile.name;
    let session = provider.identity(x).and_then(|i| match provider.status(x) {
        Ok(s) if s.ready => Ok(i),
        _ => provider
            .resume(x, i.session.as_deref())
            .and_then(|_| provider.identity(x)),
    });
    let identity = match session {
        Ok(i) => i,
        Err(e) => {
            x.term.err(&format!("profile {name}: {e}"));
            return false;
        }
    };
    match x.host.panes.show_profile(name, &identity.attach, false) {
        Ok(pane) => {
            x.term.out(&format!("profile {name}: pane {pane}"));
            true
        }
        Err(e) => {
            x.term.err(&format!("profile {name}: {e}"));
            false
        }
    }
}

/// The rotation of one profile, run in its unit: stop, start with the handoff, show, confirm.
pub fn in_unit(x: &mut Ctx, a: &RotateArgs) -> i32 {
    let id = begun(x, a);
    let Some(profile) = x.conf.registered().cloned() else {
        say(
            x,
            &format!("REFUSED: profile {:?} is not registered", x.conf.profile),
        );
        finish(x, &id, Outcome::Refused, "profile not registered");
        return 1;
    };
    if let Some((_, outcome, _)) = super::record::by_id(x.conf, &id).and_then(|l| l.ended) {
        say(x, &format!("operation {id} already ended; nothing to do"));
        return i32::from(outcome != Outcome::Confirmed);
    }
    let provider = Provider { profile: &profile };
    say(x, &format!("starting profile {}", profile.name));
    let old = provider.identity(x).ok().and_then(|i| i.session);

    if let Err(why) = provider.stop(x) {
        say(x, &format!("REFUSED: {why}"));
        finish(x, &id, Outcome::Refused, &why);
        alert(x, "Concierge rotation REFUSED", &why);
        return 1;
    }
    let handoff = x.conf.handoff();
    let started = provider.start_with_handoff(x, &handoff);
    let new = match started {
        Ok(s) => s,
        Err(why) => return restore_old(x, &provider, &id, old.as_deref(), &why),
    };
    match provider
        .identity(x)
        .and_then(|i| x.host.panes.show_profile(&profile.name, &i.attach, true))
    {
        Ok(pane) => say(x, &format!("pane {pane} shows session {new}")),
        Err(e) => say(
            x,
            &format!(
                "WARN: the pane of profile {} was not reopened: {e}",
                profile.name
            ),
        ),
    }
    let wait = x.deadlines.confirmation.as_secs().to_string();
    match provider.confirm(x, &new, &wait) {
        Ok(c) if c.confirmed => {
            say(
                x,
                &format!("new session {new} confirmed its handoff: {}", c.detail),
            );
            finish(x, &id, Outcome::Confirmed, &new);
            0
        }
        other => {
            let why = match other {
                Ok(c) => format!(
                    "new session {new} has not confirmed its handoff: {}",
                    c.detail
                ),
                Err(e) => format!("new session {new} could not be confirmed: {e}"),
            };
            let kept = old
                .map(|o| format!("; the previous conversation {o} is kept"))
                .unwrap_or_default();
            say(x, &format!("WARN: {why}{kept}"));
            finish(x, &id, Outcome::Unconfirmed, &format!("{why}{kept}"));
            alert(
                x,
                "Concierge rotation did not confirm its handoff",
                &format!("{why}{kept}."),
            );
            1
        }
    }
}

/// A start that failed leaves the operator the conversation they had.
fn restore_old(x: &mut Ctx, provider: &Provider, id: &str, old: Option<&str>, why: &str) -> i32 {
    say(x, &format!("{why} — resuming the old conversation instead"));
    let old = old.filter(|o| match provider.inspect(x, o) {
        Ok(found) => found,
        Err(e) => {
            say(
                x,
                &format!("WARN: the old conversation could not be inspected: {e}"),
            );
            true
        }
    });
    let back = provider.resume(x, old).and_then(|_| provider.identity(x));
    let shown = back.and_then(|i| {
        x.host
            .panes
            .show_profile(&provider.profile.name, &i.attach, true)
    });
    let aftermath = match shown {
        Ok(_) => "The old conversation was resumed instead; no rotation happened.".to_string(),
        Err(e) => {
            format!("The old conversation could NOT be resumed ({e}); run `ensure-cockpit up`.")
        }
    };
    finish(x, id, Outcome::Failed, why);
    alert(
        x,
        "Concierge rotation FAILED",
        &format!("{why}. {aftermath}"),
    );
    1
}
