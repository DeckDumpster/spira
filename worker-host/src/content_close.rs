//! `content.close.observe` and `content.close.close`: what the content reconciler would close
//! since a sequence, read by its dry run, and one bead's close applied.

use deciders::content_close::{Close, Pass, Snapshot, OBSERVE};
use spira_store::lc_call::{LcClient, CANNOT_TELL, SWEEP_DEADLINE};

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
    let through_seq = r
        .out
        .lines()
        .find_map(|l| l.trim().strip_prefix("through-seq: "))
        .and_then(|n| n.trim().parse().ok());
    snapshot(&Snapshot {
        pass: Pass::Since,
        through_seq,
        named,
        work: parse_dry_run(&r.out),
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

    #[test_id(tdx0000)]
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
