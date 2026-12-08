pub fn run(raw: &[String]) -> Result<(), String> {
    if raw.is_empty() {
        return Err("broker read: usage: broker read run-jobs <repo>/<id>".to_string());
    }
    if raw[0] != "run-jobs" {
        return Err(format!(
            "broker read: unknown verb '{}'; allowed: run-jobs",
            raw[0]
        ));
    }
    if raw.len() < 2 {
        return Err(format!("broker read {}: <repo>/<id> required", raw[0]));
    }
    let target = &raw[1];
    let (repo, number) = match target.rfind('/') {
        Some(i) => (target[..i].to_string(), target[i + 1..].to_string()),
        None => {
            return Err(format!(
                "broker read: target must be <repo>/<id>, got '{}'",
                target
            ))
        }
    };
    if repo.is_empty() || number.is_empty() {
        return Err(format!(
            "broker read: target must be <repo>/<id>, got '{}'",
            target
        ));
    }

    let repo_path = match repo_map_lookup(&repo) {
        Ok(Some(p)) => p,
        Ok(None) => return Err(format!("broker read: repo '{}' not in repo-map", repo)),
        Err(e) => return Err(format!("broker read: repo-map lookup failed: {}", e)),
    };

    if let Some(extra) = raw.get(2) {
        return Err(format!("broker read: unknown flag '{}'", extra));
    }

    println!("{}", gh_run_jobs(&repo_path, &number)?);
    Ok(())
}

/// One `gh` process under the App token, counted as `broker:<verb>` when it exits.
fn gh_counted<S: AsRef<str>>(
    verb: &str,
    args: &[S],
    repo_path: &str,
) -> Result<std::process::Output, String> {
    let env = crate::token::gh_env()?;
    let argv: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    forge::spend::counted_output(
        &forge::telemetry::sink(),
        &format!("broker:{verb}"),
        &argv,
        || {
            spira_config::bounded::bounded(gh_bin())
                .args(&argv)
                .current_dir(repo_path)
                .envs(env)
                .output()
        },
    )
    .map_err(|e| format!("gh failed: {e}"))
}

const ERROR_LINES: usize = 5;
const ERROR_LINE_CHARS: usize = 300;

fn gh_api(repo_path: &str, endpoint: &str) -> Result<String, String> {
    let output = gh_counted("api", &["api", endpoint], repo_path)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "gh api {endpoint} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The first error lines of a job log, GitHub's per-line timestamp stripped.
pub(crate) fn error_lines(log: &str) -> Vec<String> {
    forge::ports::strip_escapes(log)
        .lines()
        .map(|l| {
            l.split_once(' ')
                .filter(|(t, _)| t.ends_with('Z') && t.contains('T'))
                .map_or(l, |(_, r)| r)
        })
        .map(str::trim)
        .filter(|l| l.to_ascii_lowercase().contains("error") && !l.starts_with("0 errors"))
        .take(ERROR_LINES)
        .map(|l| {
            l.trim_start_matches("##[error]")
                .chars()
                .take(ERROR_LINE_CHARS)
                .collect()
        })
        .collect()
}

/// Run and job results for one run: per job its conclusion, link and failing step, and for a
/// failed job the first error lines of its log fetched by `log_of(job id)`.
pub(crate) fn jobs_summary(
    run: &serde_json::Value,
    jobs: &serde_json::Value,
    log_of: &dyn Fn(&str) -> String,
) -> serde_json::Value {
    let s = |v: &serde_json::Value, k: &str| {
        v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
    };
    let jobs: Vec<serde_json::Value> = jobs
        .get("jobs")
        .and_then(|j| j.as_array())
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|j| {
            let failed = s(j, "conclusion") == "failure";
            let step = j.get("steps").and_then(|x| x.as_array()).and_then(|ss| ss.iter().find(|st| s(st, "conclusion") == "failure")).map(|st| s(st, "name"));
            let id = j.get("id").map(|i| i.to_string()).unwrap_or_default();
            serde_json::json!({
                "name": s(j, "name"),
                "conclusion": s(j, "conclusion"),
                "status": s(j, "status"),
                "url": s(j, "html_url"),
                "failed_step": step,
                "error_lines": if failed && !id.is_empty() { error_lines(&log_of(&id)) } else { Vec::new() },
            })
        })
        .collect();
    serde_json::json!({
        "run": { "id": run.get("id"), "url": s(run, "html_url"), "status": s(run, "status"), "conclusion": s(run, "conclusion"), "head_sha": s(run, "head_sha") },
        "jobs": jobs,
    })
}

fn job_log(repo_path: &str, id: &str) -> String {
    let run = |args: &[&str]| match gh_counted("api", args, repo_path) {
        Ok(o) => forge::ports::GhOut {
            code: o.status.code().unwrap_or(-1),
            stdout: o.stdout,
            stderr: o.stderr,
        },
        Err(e) => forge::ports::GhOut {
            code: -1,
            stdout: Vec::new(),
            stderr: e.into_bytes(),
        },
    };
    let out = forge::ports::job_log_via(&run, id);
    if out.ok() {
        out.text().into_owned()
    } else {
        String::new()
    }
}

fn gh_run_jobs(repo_path: &str, run_id: &str) -> Result<String, String> {
    if !run_id.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "broker read run-jobs: run id must be numeric, got '{run_id}'"
        ));
    }
    let parse = |t: String| {
        serde_json::from_str::<serde_json::Value>(&t)
            .map_err(|e| format!("gh api returned non-JSON: {e}"))
    };
    let run = parse(gh_api(
        repo_path,
        &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}"),
    )?)?;
    let jobs = parse(gh_api(
        repo_path,
        &format!("repos/{{owner}}/{{repo}}/actions/runs/{run_id}/jobs"),
    )?)?;
    let log_of = |id: &str| job_log(repo_path, id);
    Ok(jobs_summary(&run, &jobs, &log_of).to_string())
}

// SPIRA_BROKER_GH is not a registered config key (spira/conf.d has no entry) — a
// test-only override of the gh binary, left on the process environment.
fn gh_bin() -> String {
    std::env::var("SPIRA_BROKER_GH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "gh".to_string())
}

fn repo_map_lookup(repo: &str) -> Result<Option<String>, String> {
    crate::repo_map::lookup(repo)
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-landing-merge-queue-55
    #[test_id(ty4ww2r)]
    #[test]
    fn a_verb_outside_the_read_table_is_refused_before_any_repo_lookup_or_gh_call() {
        for verb in [
            "run-rerun",
            "run-cancel",
            "submit",
            "execute",
            "pr-merge",
            "",
        ] {
            let err = run(&[verb.to_string(), "some-repo/1".to_string()]).unwrap_err();
            assert!(err.contains("allowed: run-jobs"), "{verb}: {err}");
        }
    }

    #[test_id(tt106jy)]
    #[test]
    fn jobs_summary_names_the_failing_step_and_its_first_error_lines_only_for_failed_jobs() {
        let run = serde_json::json!({"id": 7, "html_url": "https://github.com/o/r/actions/runs/7", "status": "completed", "conclusion": "failure", "head_sha": "abc"});
        let jobs = serde_json::json!({"jobs": [
            {"id": 1, "name": "lint", "conclusion": "success", "html_url": "u1", "steps": [{"name": "a", "conclusion": "success"}]},
            {"id": 2, "name": "gate", "conclusion": "failure", "html_url": "u2", "steps": [{"name": "setup", "conclusion": "success"}, {"name": "svelte-check", "conclusion": "failure"}]},
        ]});
        let asked = std::cell::RefCell::new(Vec::new());
        let log_of = |id: &str| {
            asked.borrow_mut().push(id.to_string());
            "2026-10-15T01:02:03.1234567Z ok\n2026-10-15T01:02:04.1Z Error: Property 'x' does not exist\n2026-10-15T01:02:05Z ##[error]Process completed with exit code 1.\n".to_string()
        };
        let v = jobs_summary(&run, &jobs, &log_of);
        assert_eq!(
            *asked.borrow(),
            vec!["2"],
            "a green job's log is never fetched"
        );
        assert_eq!(v["jobs"][0]["failed_step"], serde_json::Value::Null);
        assert_eq!(v["jobs"][1]["failed_step"], "svelte-check");
        assert_eq!(
            v["jobs"][1]["error_lines"][0],
            "Error: Property 'x' does not exist"
        );
        assert_eq!(
            v["jobs"][1]["error_lines"][1],
            "Process completed with exit code 1."
        );
        assert_eq!(v["run"]["url"], "https://github.com/o/r/actions/runs/7");
    }

    #[test_id(tb5e0cw)]
    #[test]
    fn jobs_summary_reads_error_lines_through_escape_sequences() {
        let run = serde_json::json!({"id": 7});
        let jobs = serde_json::json!({"jobs": [{"id": 2, "name": "gate", "conclusion": "failure", "steps": []}]});
        let log_of = |_: &str| "2026-10-15T01:02:04Z \x1b[31mError: boom\x1b[0m\n".to_string();
        let v = jobs_summary(&run, &jobs, &log_of);
        assert_eq!(v["jobs"][0]["error_lines"][0], "Error: boom");
    }

    #[test_id(tb7r3nm)]
    #[test]
    fn job_log_retries_a_refused_read_with_escape_sequences_allowed() {
        let seen = std::cell::RefCell::new(Vec::new());
        let run = |args: &[&str]| {
            seen.borrow_mut().push(args.len());
            if args.contains(&"--allow-escape-sequences") {
                forge::ports::GhOut {
                    code: 0,
                    stdout: b"\x1b[31mError: boom\x1b[0m\n".to_vec(),
                    stderr: Vec::new(),
                }
            } else {
                forge::ports::GhOut { code: 1, stdout: Vec::new(), stderr: b"the response contains terminal escape sequences; pass --allow-escape-sequences".to_vec() }
            }
        };
        let out = forge::ports::job_log_via(&run, "2");
        assert_eq!(error_lines(&out.text()), vec!["Error: boom"]);
        assert_eq!(*seen.borrow(), vec![2, 3]);
    }
}
