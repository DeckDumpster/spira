//! `incoming-hold set|show|off|lift`: the switch `world hold-incoming` turns on. `show` answers
//! the marked ids a page at a time and `lift` settles one, so no call grows with the number of
//! holds.

use spira_store::incoming_hold::{Shown, Switch};
use state_store::{Backend, Request};

use super::{cannot_tell, Call};
use crate::control::store::Store;
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &["incoming-hold"];

const USAGE: &str = "usage: incoming-hold set --owner O --why T --review-by <ISO> | show [--after ID] | off | lift <id> --actor A";

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = args.get(2..).unwrap_or_default();
    let req = |actor: &str| Request::new(call.request, actor, "lc.incoming-hold");
    match args.get(1).map(String::as_str) {
        Some("set") => {
            let value = |name| flag(rest, name).filter(|v| !v.trim().is_empty());
            let (Some(owner), Some(why), Some(review_by)) =
                (value("--owner"), value("--why"), value("--review-by"))
            else {
                return (CANNOT_TELL, USAGE.into());
            };
            if !crate::callers::is_iso_date(&review_by) {
                return (REFUSED, format!("refused: --review-by {review_by:?} is not an ISO date (YYYY-MM-DD[THH:MM:SSZ]); the incoming hold was not turned on"));
            }
            let switch = Switch {
                owner: owner.clone(),
                why,
                since: call.now,
                review_by,
            };
            match store.set_incoming(&switch, &req(&owner)) {
                Ok(None) => (0, serde_json::json!(switch).to_string()),
                Ok(Some(on)) => (
                    REFUSED,
                    format!(
                        "refused: the incoming hold is already on, set by {} at {} ({}); lift it with: world release-incoming",
                        on.owner,
                        crate::callers::fmt_utc(on.since),
                        on.why
                    ),
                ),
                Err(e) => cannot_tell(e),
            }
        }
        Some("show") => {
            let read = || -> state_store::Result<Shown> {
                let on = store.incoming_switch()?.map(|s| s.value);
                let (marked, next) = store.incoming_marked(flag(rest, "--after").as_deref())?;
                Ok(Shown {
                    overdue: on.as_ref().is_some_and(|s| {
                        bead::claimdesc::review_due(&s.review_by).is_none_or(|due| call.now >= due)
                    }),
                    standing: marked.iter().filter(|(_, stands)| *stands).count(),
                    marked: marked.into_iter().map(|(id, _)| id).collect(),
                    next,
                    on,
                })
            };
            match read() {
                Ok(shown) => (0, serde_json::json!(shown).to_string()),
                Err(e) => cannot_tell(e),
            }
        }
        Some("off") => match store.clear_incoming(&req("world")) {
            Ok(was) => (0, serde_json::json!(was).to_string()),
            Err(e) => cannot_tell(e),
        },
        Some("lift") => {
            let (Some(id), Some(actor)) = (rest.first(), flag(rest, "--actor")) else {
                return (CANNOT_TELL, USAGE.into());
            };
            match store.lift_incoming(id, &actor, call.now, &req(&actor)) {
                Ok(lift) => (0, serde_json::json!(lift).to_string()),
                Err(e) => cannot_tell(e),
            }
        }
        _ => (CANNOT_TELL, USAGE.into()),
    }
}

#[cfg(test)]
mod tests;
