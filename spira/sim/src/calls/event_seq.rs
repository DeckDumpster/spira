//! `event-seq`: the head of the world's history, or the keys moved in a range of it.

use serde_json::json;

use crate::storefacts::{flag, Asked};

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["event-seq", args @ ..] = argv else {
        return None;
    };
    Some(event_seq(at, args))
}

fn event_seq(at: &Asked, args: &[&str]) -> Result<String, String> {
    let lc = at.world.lc();
    let head = lc.history.len();
    if args == ["--head"] {
        return Ok(json!({ "seq": head, "keys": [] }).to_string());
    }
    let number = |name: &str, default: usize| -> Result<usize, String> {
        flag(args, name).map_or(Ok(default), |v| {
            v.parse()
                .map_err(|e| format!("event-seq {name} {v:?}: {e}"))
        })
    };
    let since = number("--since", 0)?;
    let through = number("--through", head)?.min(head);
    let keys: std::collections::BTreeSet<&str> = lc
        .history
        .iter()
        .enumerate()
        .filter(|(i, _)| *i >= since && *i < through)
        .map(|(_, (_, id, _, _))| id.as_str())
        .collect();
    Ok(json!({ "seq": through, "keys": keys }).to_string())
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tkvnikc)]
    #[test]
    fn the_head_is_given_and_a_range_that_is_not_a_number_is_refused() {
        assert!(told(&["event-seq", "--head"]).is_ok_and(|a| a.contains("\"keys\":[]")));
        assert!(told(&["event-seq", "--since", "x"])
            .is_err_and(|why| why.contains("event-seq --since")));
    }
}
