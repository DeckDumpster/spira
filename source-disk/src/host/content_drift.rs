//! `content-drift.read`, for `content-drift-check`: a `reconcile-content` dry run over the beads
//! with a lifecycle event since the asked seq, plus the asked ids.

use deciders::content_drift_check::{DriftRead, Seen, Since};
use spira_store::lc_call::{more_events, walk_slices, LcClient};

use crate::sentinel::Env;

pub const FACT: &str = "content-drift.read";

/// The seq the dry run read through and the beads it would close; none when its last line is
/// not its summary or it names no seq.
pub fn drift_read(text: &str) -> Option<DriftRead> {
    text.lines()
        .rev()
        .find(|l| !l.trim().is_empty())?
        .strip_prefix("reconcile-content: ")?;
    let through = text
        .lines()
        .find_map(|l| l.strip_prefix("through-seq: "))?
        .trim()
        .parse()
        .ok()?;
    let drifted = text
        .lines()
        .filter_map(|l| {
            l.strip_prefix("would close ")?
                .split_whitespace()
                .next()
                .map(String::from)
        })
        .collect();
    Some(DriftRead {
        through,
        drifted,
        behind: false,
        due_ms: None,
    })
}

/// Each dry run reads one slice of events, so a cursor behind the head is walked up to it here.
fn caught_up(
    ask: &Since,
    mut run: impl FnMut(&[&str]) -> Result<String, String>,
) -> Result<DriftRead, String> {
    let mut slice = |since: u64, ids: &[String]| {
        let since = since.to_string();
        let argv: Vec<&str> = ["reconcile-content", "--since-seq", &since]
            .into_iter()
            .chain(ids.iter().map(String::as_str))
            .collect();
        let out = run(&argv)?;
        match drift_read(&out) {
            Some(_) => Ok(out),
            None => Err(format!("reconcile-content: unread answer: {}", out.trim())),
        }
    };
    let first = slice(ask.since, &ask.ids)?;
    let slices = walk_slices(first, |from| slice(from, &[]).ok());
    let behind = slices.last().is_some_and(|s| more_events(s));
    let mut reads = slices.iter().filter_map(|s| drift_read(s));
    let mut read = reads.next().ok_or("reconcile-content: no answer")?;
    for next in reads {
        read.through = next.through;
        for id in next.drifted {
            if !read.drifted.contains(&id) {
                read.drifted.push(id);
            }
        }
    }
    read.behind = behind;
    Ok(read)
}

fn dry_run(ask: &Since) -> Result<DriftRead, String> {
    let client = LcClient::configured()?;
    caught_up(ask, |argv| client.answer(argv).map_err(|e| e.to_string()))
}

pub fn read(env: &Env, input: &str) -> Result<String, String> {
    let ask: Since = serde_json::from_str(input).map_err(|e| format!("{FACT}: {e}"))?;
    let number = |key: &str, default: i64| {
        (env.getenv)(key)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(default)
    };
    super::said(
        FACT,
        &Seen {
            read: dry_run(&ask),
            slack: number("SPIRA_CONTENT_DRIFT_SLACK", 10).max(0) as usize,
            sustain_secs: number("SPIRA_CONTENT_DRIFT_SUSTAIN_SECS", 1800),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tq7k2ma)]
    #[test]
    fn a_cursor_behind_is_walked_to_the_head_and_a_failed_slice_keeps_what_was_read() {
        let ask = Since {
            since: 3,
            ids: vec!["sp-old".into()],
        };
        let slice = |through: u64, id: &str, more: bool| {
            let more = if more { "more-events: true\n" } else { "" };
            Ok(format!(
                "would close {id} (x)\nthrough-seq: {through}\n{more}reconcile-content: 1 would close\n"
            ))
        };
        let mut asked = Vec::new();
        let read = caught_up(&ask, |argv| {
            asked.push(argv[1..].join(" "));
            match asked.len() {
                1 => slice(10, "sp-a", true),
                2 => slice(20, "sp-a", true),
                _ => slice(25, "sp-b", false),
            }
        })
        .unwrap();
        assert_eq!(
            asked,
            ["--since-seq 3 sp-old", "--since-seq 10", "--since-seq 20"]
        );
        assert_eq!(
            (read.through, read.drifted),
            (25, vec!["sp-a".into(), "sp-b".into()])
        );

        let mut calls = 0;
        let cut = caught_up(&ask, |_| {
            calls += 1;
            match calls {
                1 => slice(10, "sp-a", true),
                _ => Err("cannot tell: deadline".into()),
            }
        });
        assert_eq!(cut.map(|r| (r.through, r.behind)), Ok((10, true)));
    }

    #[test_id(tha2ck3)]
    #[test]
    fn a_dry_run_reads_as_its_seq_and_the_beads_it_would_close_and_one_cut_short_does_not() {
        let whole = "through-seq: 41\nwould close sp-a (row LANDED)\nwould close sp-b (row SUPERSEDED)\nreconcile-content: 2 would close\n";
        assert_eq!(
            drift_read(whole),
            Some(DriftRead {
                through: 41,
                drifted: vec!["sp-a".into(), "sp-b".into()],
                behind: false,
                due_ms: None,
            })
        );
        assert_eq!(drift_read("through-seq: 41\nwould close sp-a\n"), None);
        assert_eq!(drift_read("reconcile-content: 0 would close\n"), None);
    }
}
