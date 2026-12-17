//! What a finished release run says: the version, and for a run that did not succeed the job, step
//! and error line. Whether a run is a release run and its version come from typed values: a pushed
//! tag ref, or the JSON a workflow states in a `notice` annotation titled [`MARKER`].

use serde_json::{json, Map, Value};

use super::forge_runs::RunReader;

pub const MARKER: &str = "spira-release";
const RUNNER_EXIT: &str = "Process completed with exit code";
const UNFINISHED: [&str; 3] = ["success", "skipped", "neutral"];

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().filter(|s| !s.is_empty())
}

fn stated(annotations: &Value) -> Option<Map<String, Value>> {
    let found = annotations
        .as_array()?
        .iter()
        .rev()
        .find(|a| a["annotation_level"] == "notice" && a["title"] == MARKER)?;
    serde_json::from_str::<Value>(found["message"].as_str()?)
        .ok()?
        .as_object()
        .cloned()
}

/// The last line printed before the runner reported its exit, or before the post steps begin, or
/// else the last line of the log.
pub fn last_printed(log: &str) -> Option<String> {
    let lines: Vec<&str> = log.lines().map(untimed).collect();
    let end = lines
        .iter()
        .position(|l| {
            l.starts_with("##[group]Post ")
                || (l.starts_with("##[error]") && l.contains(RUNNER_EXIT))
        })
        .unwrap_or(lines.len());
    lines[..end]
        .iter()
        .rev()
        .find(|l| !l.trim().is_empty() && !l.starts_with("##["))
        .map(|l| l.trim().to_string())
}

fn untimed(line: &str) -> &str {
    match line.split_once(' ') {
        Some((stamp, rest)) if stamp.len() > 19 && stamp.ends_with('Z') && stamp.contains('T') => {
            rest
        }
        _ => line,
    }
}

/// The `FAIL` lines of `said`, or else its first line, without what is printed under them.
fn headline(said: &str) -> String {
    let fails: Vec<&str> = said
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("FAIL"))
        .collect();
    if !fails.is_empty() {
        return fails.join("\n");
    }
    let first = said.lines().map(str::trim).find(|l| !l.is_empty());
    first.unwrap_or_default().to_string()
}

/// The error a failing job's annotations carry: its last `failure` message but the runner's exit line.
fn annotated(annotations: &Value) -> Option<String> {
    annotations
        .as_array()?
        .iter()
        .rev()
        .filter(|a| a["annotation_level"] == "failure")
        .filter_map(|a| text(a, "message"))
        .find(|m| !m.starts_with(RUNNER_EXIT))
        .map(str::to_string)
}

/// The event for a finished run of `slug`: `None` when the run is no release run, an error when
/// the forge's answers leave that undecided. `tag` is the run's pushed tag, when it was one.
pub fn evaluate(
    reader: &dyn RunReader,
    slug: &str,
    run: &Value,
    tag: Option<&str>,
) -> Result<Option<Value>, String> {
    let id = run["id"].as_u64().ok_or("the run has no id")?;
    let mut unread = Vec::new();
    let jobs = match reader.jobs(slug, id) {
        Ok(v) => v["jobs"].as_array().cloned().unwrap_or_default(),
        Err(e) => {
            unread.push(format!("the jobs: {e}"));
            Vec::new()
        }
    };
    let mut marker = Map::new();
    let mut annotations = Vec::new();
    for job in &jobs {
        let job_id = job["id"].as_u64().unwrap_or_default();
        if matches!(job["conclusion"].as_str(), None | Some("skipped")) {
            annotations.push(Value::Null);
            continue;
        }
        match reader.annotations(slug, job_id) {
            Ok(a) => {
                marker.extend(stated(&a).unwrap_or_default());
                annotations.push(a);
            }
            Err(e) => {
                unread.push(format!(
                    "the annotations of job {}: {e}",
                    text(job, "name").unwrap_or("?")
                ));
                annotations.push(Value::Null);
            }
        }
    }
    if tag.is_none() && marker.is_empty() {
        return if unread.is_empty() {
            Ok(None)
        } else {
            Err(unread.join("; "))
        };
    }
    let version = marker
        .get("version")
        .and_then(Value::as_str)
        .or(tag)
        .map(str::to_string);
    let conclusion = text(run, "conclusion").unwrap_or_default().to_string();
    let green = conclusion == "success";
    let mut event = json!({
        "run": id,
        "conclusion": conclusion,
        "url": run["html_url"],
        "version": version,
        "kind": marker.get("kind"),
        "outcome": if green { if marker.contains_key("idle") { "did-nothing" } else { "passed" } } else { "failed" },
        "done": marker.get("done"),
        "idle": marker.get("idle"),
    });
    if !green {
        let at = jobs.iter().position(|j| {
            j["conclusion"]
                .as_str()
                .is_some_and(|c| !UNFINISHED.contains(&c))
        });
        match at {
            None => unread.push("no job did not succeed".into()),
            Some(i) => {
                let job = &jobs[i];
                event["job"] = job["name"].clone();
                let step = job["steps"].as_array().and_then(|s| {
                    s.iter().find(|s| {
                        s["conclusion"]
                            .as_str()
                            .is_some_and(|c| !UNFINISHED.contains(&c))
                    })
                });
                match step {
                    Some(s) => event["step"] = s["name"].clone(),
                    None => unread.push("no step did not succeed".into()),
                }
                let error = annotated(&annotations[i]).or_else(|| {
                    let job_id = job["id"].as_u64().unwrap_or_default();
                    match reader.log(slug, job_id) {
                        Ok(log) => last_printed(&log),
                        Err(e) => {
                            unread.push(format!("the log of the job: {e}"));
                            None
                        }
                    }
                });
                match error {
                    Some(said) => event["error"] = json!(headline(&said)),
                    None if !unread.iter().any(|u| u.starts_with("the log")) => {
                        unread.push("the failing step printed no line".into())
                    }
                    None => {}
                }
            }
        }
    }
    event["unread"] = json!(unread);
    Ok(Some(event))
}

/// The line the Concierge reads: the typed fields of `event`, put in a sentence.
pub fn summary(event: &Value, repository: &str, workflow: &str) -> String {
    let version = event["version"].as_str().map_or(
        "no version: it ended before one was made".to_string(),
        |v| format!("version {v}"),
    );
    let mut s = format!("{repository} {workflow} run {}: ", event["run"]);
    match event["outcome"].as_str().unwrap_or_default() {
        "passed" => {
            let done = event["done"].as_str().unwrap_or("passed");
            s.push_str(&format!("{done}, {version}"));
        }
        "did-nothing" => {
            let why = event["idle"].as_str().unwrap_or("it did no work");
            s.push_str(&format!(
                "green but did nothing (not a pass): {why}; {version}"
            ));
        }
        _ => {
            s.push_str(&format!(
                "{}, {version}",
                event["conclusion"].as_str().unwrap_or("failed")
            ));
            for (key, label) in [("job", "job"), ("step", "step"), ("error", "error")] {
                if let Some(v) = event[key].as_str() {
                    s.push_str(&format!("; {label}: {v}"));
                }
            }
        }
    }
    if let Some(unread) = event["unread"].as_array().filter(|u| !u.is_empty()) {
        let said: Vec<&str> = unread.iter().filter_map(Value::as_str).collect();
        s.push_str(&format!("; not read: {}", said.join("; ")));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tmbk0cb)]
    #[test]
    fn the_last_line_a_step_printed_is_found_before_the_runners_exit_line_and_after_its_timestamp()
    {
        let log = "2026-12-15T15:16:00.1234567Z ##[group]Run acceptance\n\
                   2026-12-15T15:16:01.1234567Z acceptance: no asset on spira-0.1.31\n\
                   2026-12-15T15:16:01.2234567Z ##[error]Process completed with exit code 1.\n\
                   2026-12-15T15:16:02.1234567Z Post job cleanup.\n";
        assert_eq!(
            last_printed(log).as_deref(),
            Some("acceptance: no asset on spira-0.1.31")
        );
        assert_eq!(last_printed("##[group]x\n\n"), None);
    }

    #[test_id(tecrhe9)]
    #[test]
    fn an_error_annotation_is_the_last_failure_message_but_the_runners_exit_line() {
        let a = json!([
            {"annotation_level": "failure", "message": "first"},
            {"annotation_level": "failure", "message": "second"},
            {"annotation_level": "warning", "message": "warn"},
            {"annotation_level": "failure", "message": "Process completed with exit code 1."},
        ]);
        assert_eq!(annotated(&a).as_deref(), Some("second"));
        let only = json!([{"annotation_level": "failure", "message": "Process completed with exit code 1."}]);
        assert_eq!(annotated(&only), None);
    }

    #[test_id(tq7r4nd)]
    #[test]
    fn a_checks_fail_lines_are_kept_without_what_is_printed_under_them() {
        let said = "thread 'x' panicked\nFAIL one\n  {\"history\": []}\n    FAIL two\n}";
        assert_eq!(headline(said), "FAIL one\nFAIL two");
    }
}
