//! `incoming-hold set|show|off|lift`: the switch `world hold-incoming` turns on. A release is
//! `off`, then one `lift` per marked id, so no call grows with the number of holds.

use spira_store::incoming_hold::{Shown, Switch};
use state_store::{Backend, Request};

use super::{cannot_tell, Call};
use crate::control::store::Store;
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &["incoming-hold"];

const USAGE: &str = "usage: incoming-hold set --owner O --why T --review-by <ISO> | show | off | lift <id> --actor A";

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
                let marked = store.incoming_marked()?;
                Ok(Shown {
                    overdue: on.as_ref().is_some_and(|s| overdue(&s.review_by, call.now)),
                    standing: marked.iter().filter(|(_, stands)| *stands).count(),
                    marked: marked.into_iter().map(|(id, _)| id).collect(),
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

/// A bare date falls due at the end of that UTC day, as a hold's `review-by:` does.
fn overdue(review_by: &str, now: i64) -> bool {
    let due = if review_by.len() == 10 {
        bead::claimdesc::parse_iso(&format!("{review_by}T00:00:00Z")).map(|t| t + 86_400)
    } else {
        bead::claimdesc::parse_iso(review_by)
    };
    due.is_none_or(|d| now >= d)
}

#[cfg(test)]
mod tests;
