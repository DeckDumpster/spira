//! `list`: the lifecycle rows a filter names, and `list --batches`, the rounds the world opened.

use serde_json::{json, Value};

use super::rc_list;
use crate::loopworld::BASE;
use crate::storefacts::{flag, has, row_json, Asked};
use lifecycle::bead::BeadState;

pub(crate) fn answer(at: &Asked, argv: &[&str]) -> Option<Result<String, String>> {
    let ["list", args @ ..] = argv else {
        return None;
    };
    Some(list(at, args))
}

fn list(at: &Asked, args: &[&str]) -> Result<String, String> {
    if let Some(unmodelled) = args
        .iter()
        .find(|a| matches!(**a, "--delivery" | "--after"))
    {
        return Err(format!("list {unmodelled} is not modelled"));
    }
    if has(args, "--batches") {
        return batches(at, args);
    }
    let csv = |name: &str| {
        flag(args, name).map(|v| {
            v.split(',')
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
    };
    let (states, mut ids) = (csv("--state"), csv("--ids"));
    if let Some(ids) = ids.as_mut() {
        ids.sort();
    }
    let (live, bare) = (has(args, "--live"), has(args, "--bare"));
    let (hold, repo) = (flag(args, "--hold"), flag(args, "--repo"));
    let express = has(args, "--express");
    let names_terminal = states.as_ref().is_some_and(|named| {
        named
            .iter()
            .any(|n| BeadState::TERMINAL.iter().any(|t| t.as_str() == n))
    });
    if ids.is_none() && !live && (states.is_none() || names_terminal) {
        return Err(format!(
            "a list of {args:?} would read every row; the store refuses it"
        ));
    }
    let lc = at.world.lc();
    let limit = flag(args, "--limit")
        .map(|l| l.parse::<usize>().map_err(|e| format!("--limit {l:?}: {e}")))
        .transpose()?
        .unwrap_or(usize::MAX);
    let rows: Vec<Value> = lc
        .rows
        .values()
        .filter(|r| {
            states
                .as_ref()
                .is_none_or(|s| s.iter().any(|x| x == r.state.as_str()))
                && ids
                    .as_ref()
                    .is_none_or(|i| i.binary_search(&r.bead_id).is_ok())
                && hold.is_none_or(|k| r.holds.iter().any(|h| h.as_str() == k))
                && (!express || r.express)
                && repo.is_none_or(|x| lc.repo_of(&r.bead_id) == x)
                && (!live || !r.state.is_terminal())
        })
        .take(limit)
        .map(|r| row_json(at.world, &lc, r, !bare))
        .collect();
    Ok(Value::Array(rows).to_string())
}

fn batches(at: &Asked, args: &[&str]) -> Result<String, String> {
    const SHOWN: usize = 8;
    let window = flag(args, "--window")
        .map(|w| w.parse::<u64>().map_err(|e| format!("--window {w:?}: {e}")))
        .transpose()?;
    let lc = at.world.lc();
    let now = at.world.now();
    let only = flag(args, "--batch");
    let mut rounds: Vec<&crate::loopworld::Round> = lc
        .rounds_log
        .iter()
        .filter(|r| only.is_none_or(|id| r.id == id))
        .filter(|r| window.is_none_or(|w| !r.ended() || r.opened_ms + w * 1000 >= now))
        .collect();
    rounds.sort_by(|a, b| (b.opened_ms, &b.id).cmp(&(a.opened_ms, &a.id)));
    if window.is_none() && only.is_none() {
        rounds.truncate(SHOWN);
    }
    Ok(Value::Array(
        rounds
            .into_iter()
            .map(|r| {
                json!({
                    "batch_id": r.id,
                    "repo": r.repo,
                    "state": r.state,
                    "parent": null,
                    "pr": r.pr,
                    "reason": null,
                    "pass": "0",
                    "phase": null,
                    "progress": null,
                    "opened_at": (r.opened_ms / 1000).to_string(),
                    "version": "1",
                    "head": r.head,
                    "base": BASE,
                    "run": null,
                    "members": r.members.iter().map(|(id, tip)| json!({
                        "batch_id": r.id, "bead_id": id, "outcome": null, "tip": tip
                    })).collect::<Vec<_>>(),
                    "ejected": [],
                    "phase_since": null,
                    "last_pass": null,
                    "passes": [],
                    "last_at": (r.opened_ms / 1000).to_string(),
                    "round": rc_list::round_fields(r),
                })
            })
            .collect(),
    )
    .to_string())
}

#[cfg(test)]
mod tests {
    use crate::storefacts::probe::told;

    #[test_id(tct5vdc)]
    #[test]
    fn a_state_filter_lists_its_rows_and_a_whole_table_read_or_an_unmodelled_flag_is_refused() {
        assert!(told(&["list", "--state", "READY"]).is_ok_and(|a| a.contains("\"sp-a\"")));
        assert_eq!(told(&["list", "--state", "WORKING"]), Ok("[]".to_string()));
        assert!(told(&["list", "--state", "LANDED"])
            .is_err_and(|why| why.ends_with("the store refuses it")));
        assert!(told(&["list", "--live", "--delivery"])
            .is_err_and(|why| why.ends_with("list --delivery is not modelled")));
        assert_eq!(told(&["list", "--batches"]), Ok("[]".to_string()));
        assert_eq!(
            told(&["list", "--batches", "--batch", "none"]),
            Ok("[]".to_string())
        );
    }

    #[test_id(tl5dkpv)]
    #[test]
    fn a_limit_keeps_the_first_rows_of_the_filter_and_one_that_is_no_number_is_refused() {
        let count = |a: Result<String, String>| {
            serde_json::from_str::<Vec<serde_json::Value>>(&a.unwrap()).unwrap().len()
        };
        let read = |limit: &'static str| {
            told(&["list", "--state", "READY", "--bare", "--limit", limit])
        };
        assert_eq!(count(read("1")), 1);
        assert_eq!(count(read("0")), 0);
        assert!(told(&["list", "--state", "READY", "--limit", "x"]).is_err());
    }
}
