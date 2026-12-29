//! The real [`Deps`]: spira-lc for the item, the log store for times, one headless agent session.

use super::{record, tools, Deps, ItemInfo, Tree};
use spira_config::bounded::{bounded, bounded_for, EXIT_DEADLINE};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

pub const SENDBACKS: &str = "test_review_sendbacks";
pub const SECONDS: &str = "test_review_seconds";
pub const PREPARING: &str = "test_review_preparing_seconds";
pub const DIED: &str = "test_review_died";
pub const CUT: &str = "test_review_cut";
pub const OUT_OF_FORM: &str = "test_review_out_of_form";

/// One `test_review_sendbacks` count for each send-back the review made.
pub fn push_send_backs(sink: &spira_otel::metrics::MetricsSink, rec: &record::Record) {
    if rec.send_backs.is_empty() {
        return;
    }
    sink.push(
        &[spira_otel::metrics::Point::Count {
            name: SENDBACKS,
            value: rec.send_backs.len() as u64,
        }],
        &[("component", "spira-gate")],
    );
}

/// The counts and the seconds of one ended review, for the gate-tooling panel.
pub fn push_outcome(sink: &spira_otel::metrics::MetricsSink, rec: &record::Record) {
    let mut points = Vec::new();
    if let Some(secs) = rec.preparations.last() {
        points.push(spira_otel::metrics::Point::Seconds {
            name: PREPARING,
            value: *secs as f64,
        });
    }
    if rec.ended_by != Some(record::EndedBy::Died) && !rec.preparing() {
        points.push(spira_otel::metrics::Point::Seconds {
            name: SECONDS,
            value: rec.duration_secs as f64,
        });
    }
    let outside = rec
        .notes
        .iter()
        .any(|n| n.contains(super::verdict::OUTSIDE));
    for (name, hit) in [
        (DIED, rec.ended_by == Some(record::EndedBy::Died)),
        (CUT, rec.ended_by == Some(record::EndedBy::Cut)),
        (OUT_OF_FORM, rec.verdict == "none" && outside),
    ] {
        if hit {
            points.push(spira_otel::metrics::Point::Count { name, value: 1 });
        }
    }
    sink.push(&points, &[("component", "spira-gate")]);
}

pub struct Real;

fn lc(args: &[&str]) -> Result<String, String> {
    let o = bounded("spira-lc")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("spira-lc: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!(
            "spira-lc {} exited {}: {}",
            args.join(" "),
            o.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// The agent's argv: the rune as the system prompt, and the four read-only tools of `tree` served
/// by `gate` as the only tools there are.
pub fn argv(model: &str, prompt: &str, gate: &str, tree: &Tree) -> Vec<String> {
    let servers = serde_json::json!({"mcpServers": {tools::SERVER: {
        "command": gate,
        "args": ["test-review-tools", tree.root.display().to_string(), tree.rev],
    }}});
    [
        "-p",
        "--output-format",
        "json",
        "--model",
        model,
        "--system-prompt",
        prompt,
        "--strict-mcp-config",
        "--mcp-config",
        &servers.to_string(),
        "--tools",
        "",
        "--allowedTools",
        &tools::allowed_tools(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl Deps for Real {
    fn cfg(&self, key: &str) -> Result<String, String> {
        spira_config::process::cfg(key)
    }

    fn item(&self, id: &str) -> Result<ItemInfo, String> {
        let state = lc(&["state", id])?.trim().to_string();
        let shown = lc(&["content", "show", id, "--json"])?;
        let v: serde_json::Value =
            serde_json::from_str(&shown).map_err(|e| format!("spira-lc content show {id}: {e}"))?;
        let description = v[0]["description"]
            .as_str()
            .ok_or_else(|| format!("{id} has no description in spira-lc"))?
            .to_string();
        Ok(ItemInfo { state, description })
    }

    fn landing_times(&self) -> Result<BTreeMap<String, u64>, String> {
        let url = spira_config::process::cfg("SPIRA_VICTORIALOGS_URL")?;
        let days = spira_config::process::cfg("SPIRA_OTEL_KEEP_DAYS")?;
        let secs = days
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|d| d.checked_mul(24 * 3600))
            .filter(|s| *s > 0)
            .ok_or_else(|| {
                format!("SPIRA_OTEL_KEEP_DAYS is not a positive number of days: {days:?}")
            })?;
        spira_otel::vlogs::Logs::new(&url)
            .and_then(|l| l.landing_times(secs))
            .map_err(|e| format!("the log store at {url:?}: {e}"))
    }

    fn run_dir(&self) -> Result<PathBuf, String> {
        spira_config::process::cfg("SPIRA_RUN").map(PathBuf::from)
    }

    fn session(
        &self,
        model: &str,
        prompt: &str,
        input: &str,
        cutoff: Duration,
        tree: &Tree,
    ) -> Result<String, String> {
        let agent = spira_config::process::cfg("SPIRA_AGENT")?;
        let gate = spira_config::release_env::tool("gate")?;
        ask(&agent, &argv(model, prompt, &gate, tree), input, cutoff)
    }
}

/// One session in `agent` under `cutoff`; the final text of its answer.
pub fn ask(agent: &str, argv: &[String], input: &str, cutoff: Duration) -> Result<String, String> {
    let secs = cutoff.as_secs_f64();
    let mut child = bounded_for(agent, &secs.to_string())
        .kill_tree()
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot launch {agent}: {e}"))?;
    let mut sin = child.stdin.take().expect("piped");
    let body = input.to_string();
    let feeder = std::thread::spawn(move || {
        let _ = sin.write_all(body.as_bytes());
    });
    let (mut so, mut se) = (
        child.stdout.take().expect("piped"),
        child.stderr.take().expect("piped"),
    );
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = so.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = se.read_to_string(&mut s);
        s
    });
    let status = child.wait();
    let _ = feeder.join();
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    let st = status.map_err(|e| format!("the session could not be waited for: {e}"))?;
    if st.code() == Some(EXIT_DEADLINE) {
        return Err(format!("{} {secs}s cutoff", super::submit::CUT));
    }
    if !st.success() {
        return Err(format!("the session failed ({st}): {}", err.trim()));
    }
    crate::judge::result_text(&out).ok_or_else(|| "the session's output has no result".to_string())
}

/// The item's note through spira-lc, and the review's OTLP record.
impl record::Effects for Real {
    fn note(&self, bead: &str, text: &str) -> Result<(), String> {
        let mut child = bounded("spira-lc")
            .args(["content", "note", bead, "--stdin", "--writer", "gate"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("spira-lc: {e}"))?;
        let mut sin = child.stdin.take().expect("piped");
        let _ = sin.write_all(text.as_bytes());
        drop(sin);
        let o = child
            .wait_with_output()
            .map_err(|e| format!("spira-lc: {e}"))?;
        if o.status.success() {
            Ok(())
        } else {
            Err(format!(
                "spira-lc content note {bead}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ))
        }
    }

    fn tell(&self, rec: &record::Record) {
        let body = format!(
            "The test review of {} at {} died on each of its {} sessions.\n\nThe item is returned to its builder with \"{}\".\n",
            rec.bead,
            rec.tip,
            rec.sessions,
            super::admit::NO_VERDICT
        );
        let Ok(mut child) = bounded("mail")
            .args([
                "send",
                "concierge",
                "--from",
                "Spira Gate <gate@spira>",
                "--subject",
                &format!("The test review of {} kept dying", rec.bead),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return;
        };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(body.as_bytes());
        }
        let _ = child.wait();
    }

    fn emit(&self, rec: &record::Record) {
        crate::publish::send(
            spira_pub::Publisher::new("gate"),
            &[(
                spira_pub::topics::test_review_end(&rec.bead, &rec.tip),
                serde_json::json!({
                    "verdict": rec.verdict,
                    "ended_by": rec.ended_by,
                    "at": super::now_secs(),
                }),
            )],
        );
        let endpoint = crate::real::collector_endpoint(spira_config::process::cfg);
        let sink =
            spira_otel::metrics::MetricsSink::for_component(Some(endpoint.as_str()), "spira-gate");
        push_send_backs(&sink, rec);
        push_outcome(&sink, rec);
        let start = std::time::UNIX_EPOCH + Duration::from_secs(rec.started);
        spira_otel::ops::emit(
            &endpoint,
            "spira-gate",
            &spira_otel::ops::Op {
                operation: "test-review".into(),
                phase: rec.ended_by.map(|b| format!("{b:?}").to_lowercase()),
                subject: rec.bead.clone(),
                repo: None,
                start,
                duration: Duration::from_secs(
                    rec.duration_secs + rec.preparations.last().copied().unwrap_or(0),
                ),
                result: rec.verdict.clone(),
                cost: None,
                tests: Some(rec.tests.len() as u64),
                place: None,
            },
        );
    }
}
