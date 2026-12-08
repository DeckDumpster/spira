//! `world hold-incoming`, `release-incoming` and the switch's lines in `status`, over the
//! lifecycle store's `incoming-hold` verb. Each returns an exit code or the lines to print.

use serde::de::DeserializeOwned;
use spira_store::incoming_hold::{Lift, Shown, Switch};
use spira_store::lc_call::LcClient;

use crate::clock::utc_iso;

fn ask<T: DeserializeOwned>(client: &LcClient, argv: &[&str]) -> Result<T, String> {
    let reply = client.call(argv).map_err(|e| e.to_string())?;
    if reply.code != 0 {
        return Err(reply.text().to_string());
    }
    serde_json::from_str(reply.out.trim()).map_err(|e| format!("spira-lc answered no JSON: {e}"))
}

/// Every page of `incoming-hold show`, as one.
fn shown(client: &LcClient) -> Result<Shown, String> {
    let mut all: Shown = ask(client, &["incoming-hold", "show"])?;
    while let Some(after) = all.next.take() {
        let page: Shown = ask(client, &["incoming-hold", "show", "--after", &after])?;
        all.standing += page.standing;
        all.marked.extend(page.marked);
        all.next = page.next;
    }
    Ok(all)
}

/// Turns the switch on, answering it; `Err` is the store's refusal or why it could not be asked.
pub fn hold(
    client: &LcClient,
    owner: &str,
    why: &str,
    review_by: &str,
) -> Result<Switch, String> {
    ask(
        client,
        &[
            "incoming-hold",
            "set",
            "--owner",
            owner,
            "--why",
            why,
            "--review-by",
            review_by,
        ],
    )
}

pub fn describe_set(s: &Switch) -> String {
    format!(
        "spira: incoming hold ON (owner={}, review-by {}): every item born or promoted from now is held; lift with: world release-incoming",
        s.owner, s.review_by
    )
}

/// Turns the switch off and settles each hold it placed, saying each one; `off` is called once
/// the switch is off, whatever the lifts then do. Exit 1 when the switch could not be turned
/// off or a hold that should lift did not; running it again retries.
pub fn release(
    client: &LcClient,
    actor: &str,
    say: &mut dyn FnMut(String),
    off: &mut dyn FnMut(),
) -> i32 {
    match ask::<Option<Switch>>(client, &["incoming-hold", "off"]) {
        Ok(Some(was)) => say(format!(
            "spira: incoming hold off (set by {} at {})",
            was.owner,
            utc_iso(was.since)
        )),
        Ok(None) => say("spira: the incoming hold is not on".into()),
        Err(e) => {
            say(format!("spira: release-incoming: nothing changed — {e}"));
            return 1;
        }
    }
    off();
    let marked = match shown(client) {
        Ok(shown) => shown.marked,
        Err(e) => {
            say(format!("spira: release-incoming INCOMPLETE — its holds could not be read ({e}); run: world release-incoming"));
            return 1;
        }
    };
    let mut failed = Vec::new();
    for id in &marked {
        match ask::<Lift>(client, &["incoming-hold", "lift", id, "--actor", actor]) {
            Ok(Lift::Lifted) => say(format!("  lifted {id}")),
            Ok(Lift::Left { why }) => say(format!("  left {id}: {why}")),
            Err(e) => {
                say(format!("  NOT lifted {id}: {e}"));
                failed.push(id.as_str());
            }
        }
    }
    if failed.is_empty() {
        0
    } else {
        say(format!(
            "spira: release-incoming INCOMPLETE — not lifted: {}; run: world release-incoming",
            failed.join(" ")
        ));
        1
    }
}

/// What `status` says of the switch: nothing while it is off with nothing left to settle.
pub fn status_lines(client: &LcClient) -> Vec<String> {
    let shown = match shown(client) {
        Ok(shown) => shown,
        Err(e) => return vec![format!("spira: incoming hold UNKNOWN — {e}")],
    };
    match &shown.on {
        Some(s) => vec![format!(
            "spira: incoming hold ON owner={} since {} review-by {} holding {} — {}{}",
            s.owner,
            utc_iso(s.since),
            s.review_by,
            shown.standing,
            s.why,
            if shown.overdue {
                " — OVERDUE: it stays on until world release-incoming"
            } else {
                ""
            }
        )],
        None if shown.standing > 0 => vec![format!(
            "spira: incoming hold off, but {} hold(s) it placed still stand; lift with: world release-incoming",
            shown.standing
        )],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_store::lc_call::{Reply, Transport};
    use std::sync::Arc;
    use std::time::Duration;

    /// A store that turns the switch off, lists two holds over two pages and cannot lift the second.
    struct HalfDown;

    impl Transport for HalfDown {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: Duration,
        ) -> Result<Reply, String> {
            let (code, out) = match (argv[1].as_str(), argv.last().map(String::as_str)) {
                ("off", _) => (0, "null".to_string()),
                ("show", Some("show")) => (
                    0,
                    r#"{"on":null,"overdue":false,"standing":1,"marked":["sp-a"],"next":"sp-a"}"#
                        .into(),
                ),
                ("show", Some("sp-a")) => (
                    0,
                    r#"{"on":null,"overdue":false,"standing":1,"marked":["sp-b"]}"#.into(),
                ),
                ("lift", _) if argv[2] == "sp-a" => (0, r#"{"outcome":"lifted"}"#.into()),
                _ => (2, "cannot tell: down".into()),
            };
            Ok(Reply {
                code,
                out,
                err: String::new(),
                read_ended: false,
            })
        }
    }

    #[test_id(t6jmjk7)]
    #[test]
    fn a_lift_that_fails_is_named_and_exits_1_with_the_switch_already_off() {
        let client = LcClient::over(Arc::new(HalfDown), true);
        let (mut said, mut off) = (Vec::new(), false);
        let rc = release(&client, "op", &mut |l| said.push(l), &mut || off = true);
        let said = said.join("\n");
        assert_eq!((rc, off), (1, true), "{said}");
        for want in ["lifted sp-a", "NOT lifted sp-b", "run: world release-incoming"] {
            assert!(said.contains(want), "{want}: {said}");
        }
    }
}
