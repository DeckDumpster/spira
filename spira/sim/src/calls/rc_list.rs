//! `rc list --json`: the open rounds under `batches/`, as the content store keeps them.

use serde_json::{json, Value};

use crate::loopworld::{Round, BASE};
use crate::storefacts::Asked;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["rc", "list", "--json", body] = argv else {
        return None;
    };
    Some(rc_list(at, body))
}

/// The queue's own fields of a round, as it writes them beside the store's record.
pub(super) fn round_fields(r: &Round) -> Value {
    let mut round = serde_json::Map::new();
    round.insert("version".into(), "1".into());
    round.insert("owner".into(), "batcher".into());
    round.insert("opened".into(), (r.opened_ms / 1000).to_string().into());
    round.insert("head".into(), r.head.clone().into());
    round.insert(
        "members".into(),
        r.members
            .iter()
            .map(|(id, tip)| format!("{id}:{tip}"))
            .collect::<Vec<_>>()
            .join(" ")
            .into(),
    );
    if r.forge {
        round.insert(deciders::queue_step::FORGE_PHASE.into(), "open".into());
        if let Some(pr) = r.pr {
            round.insert("pr".into(), pr.to_string().into());
        }
    }
    Value::Object(round)
}

fn rc_list(at: &Asked, body: &str) -> Result<String, String> {
    let asked: Value =
        serde_json::from_str(body).map_err(|e| format!("rc list --json {body:?}: {e}"))?;
    if asked["prefixes"] != json!(["batches/"]) || asked["selector"] != json!("everything") {
        return Err(format!("rc list of {body} is not modelled"));
    }
    let lc = at.world.lc();
    let items: Vec<Value> = lc
        .rounds_log
        .iter()
        .filter(|r| !r.ended())
        .enumerate()
        .map(|(created, r)| {
            let rev = json!({ "main": created, "sub": 1 });
            let opened = r.opened_ms / 1000;
            let members: Vec<Value> = r
                .members
                .iter()
                .map(|(id, tip)| json!({ "bead_id": id, "tip": tip }))
                .collect();
            let state = lifecycle::batch::BatchState::from_str(r.state);
            json!({
                "key": format!("batches/{}/{}", r.repo, r.id),
                "create_rev": rev,
                "mod_rev": rev,
                "lock_expires_at_ms": null,
                "value": {
                    "data": {
                        "batch_id": r.id,
                        "repo": r.repo,
                        "state": state,
                        "head": r.head,
                        "base": BASE,
                        "parent": null,
                        "reason": null,
                        "run": null,
                        "phase": null,
                        "pass": 0,
                        "version": 1,
                        "members": members,
                        "opened_at": opened,
                        "batch_events": { "fetched": [], "last_at": opened },
                        "round": round_fields(r),
                    },
                    "metadata": {},
                },
            })
        })
        .collect();
    Ok(json!({ "ok": { "list_rev": lc.history.len(), "items": items } }).to_string())
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tpy3ee8)]
    #[test]
    fn the_open_rounds_are_listed_and_another_prefix_is_refused() {
        let asked = |body: &str| told(&["rc", "list", "--json", body]);
        assert_eq!(
            asked(r#"{"prefixes":["batches/"],"selector":"everything"}"#),
            Ok(r#"{"ok":{"list_rev":1,"items":[]}}"#.to_string())
        );
        assert!(asked(r#"{"prefixes":["asks/"],"selector":"everything"}"#)
            .is_err_and(|why| why.contains("not modelled")));
    }
}
