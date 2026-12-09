//! What the deciders ask the program to run: the operator's ask, the SOP attempt and the mail
//! check, each through the same watchd call the scheduler's `inbox.notify` made.

use watcher_pure::facts::{Ask, Offer, Tried};

/// The operator question, in-process through watchd's mail library.
pub fn ask(input: &str) -> Result<String, String> {
    let a: Ask = serde_json::from_str(input).map_err(|e| format!("ask: bad input: {e}"))?;
    watchd::send::alert_operator_configured(&a.subject, &a.body)?;
    Ok(format!("asked {}", a.fingerprint))
}

/// Each candidate offered to a SOP through `sop_run::attempt`: the verdicts in offer order.
pub fn sop_match(ctx: &watchd::context::Context, input: &str) -> Result<String, String> {
    let offer: Offer =
        serde_json::from_str(input).map_err(|e| format!("sop_match: bad input: {e}"))?;
    let ops = watchd::ops::Real::new(ctx.systemctl.clone(), ctx.systemctl_override.as_deref());
    tried(&ops, ctx, &offer)
}

fn tried(
    ops: &dyn watchd::ops::Ops,
    ctx: &watchd::context::Context,
    offer: &Offer,
) -> Result<String, String> {
    let verdicts: Vec<Tried> = offer
        .candidates
        .iter()
        .map(
            |c| match watchd::sop_run::attempt(ops, ctx, &c.row, &c.key, &c.payload) {
                watchd::sop_run::Verdict::Handled => Tried {
                    handled: true,
                    note: None,
                },
                watchd::sop_run::Verdict::Escalate(note) => Tried {
                    handled: false,
                    note,
                },
            },
        )
        .collect();
    serde_json::to_string(&verdicts).map_err(|e| e.to_string())
}

/// `watchd::mail_health`: 0 and 1 are answers, 3 is "could not check".
pub fn mail_check(ctx: &watchd::context::Context) -> Result<String, String> {
    use watchd::ops::Ops;
    match watchd::ops::Real::new(ctx.systemctl.clone(), None).mail_health() {
        3 => Err("watchd: mail-health could not check".into()),
        code => Ok(code.to_string()),
    }
}
