//! `content.close.observe` and `content.close.close`: what the content reconciler would close
//! since a sequence, read by its dry run, and one bead's close applied.

use deciders::content_close::{Close, Pass, Snapshot, OBSERVE};
use spira_store::lc_call::{through_seq, walk_slices, LcClient, CANNOT_TELL, SWEEP_DEADLINE};

use crate::env::Env;

fn store(env: &Env) -> LcClient {
    LcClient::socket(env.lc_socket.clone())
}

/// Each `would close` and `would withdraw ask` line of a dry run, and nothing else.
pub fn parse_dry_run(out: &str) -> Vec<Close> {
    out.lines()
        .filter_map(|l| {
            let l = l.trim();
            l.strip_prefix("would close ")
                .or_else(|| l.strip_prefix("would withdraw ask "))
        })
        .map(|rest| {
            let (id, why) = rest.split_once(' ').unwrap_or((rest, ""));
            let why = why
                .trim()
                .trim_start_matches('(')
                .trim_end_matches(')')
                .to_string();
            Close {
                id: id.to_string(),
                reason: why.clone(),
                why,
            }
        })
        .collect()
}

/// The revision read through and the closes of a dry run walked slice by slice to the head.
fn scanned(first: String, next: impl FnMut(u64) -> Option<String>) -> (Option<u64>, Vec<Close>) {
    let slices = walk_slices(first, next);
    let through = slices.last().and_then(|s| through_seq(s));
    let mut work: Vec<Close> = Vec::new();
    for close in slices.iter().flat_map(|s| parse_dry_run(s)) {
        if !work.iter().any(|c| c.id == close.id) {
            work.push(close);
        }
    }
    (through, work)
}

fn snapshot(s: &Snapshot) -> Result<String, String> {
    serde_json::to_string(s).map_err(|e| e.to_string())
}

/// The snapshot for `input`: `head:N` names the store's event head and reads nothing; `since:N`
/// and the bead ids it is followed by ask the dry run. A halted world reads as halted.
pub fn observe(env: &Env, input: &str) -> Result<String, String> {
    if env.run_dir.join("world.halted").exists() {
        return snapshot(&Snapshot {
            world_halted: true,
            ..Snapshot::default()
        });
    }
    if let Some(head) = input.strip_prefix("head:") {
        let head = head
            .parse::<u64>()
            .map_err(|_| format!("{OBSERVE}: unknown input {input:?}"))?;
        return snapshot(&Snapshot {
            through_seq: Some(head),
            ..Snapshot::default()
        });
    }
    let mut words = input.split(' ');
    let since = words
        .next()
        .and_then(|w| w.strip_prefix("since:"))
        .and_then(|n| n.parse::<u64>().ok())
        .ok_or_else(|| format!("{OBSERVE}: unknown input {input:?}"))?
        .to_string();
    let named: Vec<String> = words.map(String::from).collect();
    if named.iter().any(|id| id.is_empty() || id.starts_with('-')) {
        return Err(format!("{OBSERVE}: unknown input {input:?}"));
    }
    let mut argv = vec!["reconcile-content", "--dry-run", "--since-seq", &since];
    argv.extend(named.iter().map(String::as_str));
    let r = store(env)
        .within(SWEEP_DEADLINE)
        .call(&argv)
        .map_err(String::from)?;
    let cannot_tell = match r.code {
        0 => None,
        CANNOT_TELL if r.out.contains("would close") || r.out.contains("reconcile-content: ") => {
            Some(r.why())
        }
        _ => {
            return Err(format!(
                "reconcile-content --dry-run: exit {}: {}",
                r.code,
                r.why()
            ))
        }
    };
    let next = |from: u64| {
        let from = from.to_string();
        let argv = ["reconcile-content", "--dry-run", "--since-seq", &from];
        let slice = store(env).within(SWEEP_DEADLINE).call(&argv).ok()?;
        (slice.code == 0).then_some(slice.out)
    };
    // What a partial answer could not tell, a later slice would not either.
    let (through_seq, work) = match cannot_tell {
        None => scanned(r.out, next),
        Some(_) => scanned(r.out, |_| None),
    };
    snapshot(&Snapshot {
        pass: Pass::Since,
        through_seq,
        named,
        work,
        cannot_tell,
        ..Snapshot::default()
    })
}

/// One bead's close applied by the content reconciler.
pub fn close(env: &Env, input: &str) -> Result<String, String> {
    let c: Close = serde_json::from_str(input).map_err(|e| format!("close input: {e}"))?;
    if c.id.is_empty() || c.id.starts_with('-') {
        return Err(format!("{}: not a bead id", c.id));
    }
    let r = store(env)
        .within(SWEEP_DEADLINE)
        .call(&["reconcile-content", "--apply", c.id.as_str()])
        .map_err(|e| format!("{}: {e}", c.id))?;
    match r.code {
        0 => Ok(c.id),
        _ => Err(format!("{}: exit {}: {}", c.id, r.code, r.why())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tm2v9hc)]
    #[test]
    fn a_scan_behind_the_head_is_walked_to_it_and_names_each_close_once() {
        let slice = |through: u64, id: &str, more: &str| {
            format!("would close {id} (x)\nthrough-seq: {through}\n{more}")
        };
        let mut asked = Vec::new();
        let (through, work) = scanned(slice(10, "sp-a", "more-events: true"), |from| {
            asked.push(from);
            match from {
                10 => Some(slice(20, "sp-a", "more-events: true")),
                _ => Some(slice(25, "sp-b", "")),
            }
        });
        assert_eq!((asked, through), (vec![10, 20], Some(25)));
        let ids: Vec<&str> = work.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["sp-a", "sp-b"]);
    }

    #[test_id(tmt75nq)]
    #[test]
    fn the_dry_run_parses_each_would_close_and_would_withdraw_line_and_skips_the_rest() {
        let out = "scanning\nwould close sp-1 (landed)\n  would withdraw ask ask-2 (work item sp-1 LANDED)\nwould close sp-3\nnoise would close sp-9 (x)\n";
        let c = |id: &str, why: &str| Close {
            id: id.into(),
            why: why.into(),
            reason: why.into(),
        };
        assert_eq!(
            parse_dry_run(out),
            [
                c("sp-1", "landed"),
                c("ask-2", "work item sp-1 LANDED"),
                c("sp-3", "")
            ]
        );
    }
}
