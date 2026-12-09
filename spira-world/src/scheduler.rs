//! The world acts on the scheduler, not on timers. Every loop unit is a task inside
//! `spira-runtime serve`, so `world stop`/`drain` is `scheduler halt <reason>` (every task's
//! effects held, observation continues) and `world start`/`resume` is `scheduler resume`, both
//! on the runtime's control socket (`SPIRA_RUNTIME_SOCKET`, S14). `world status` reads
//! `scheduler status`: the halt state and each task's last fired, next due and lag.
//!
//! What a stop never touches is the keep list: the scheduler itself, the store's socket, the
//! database, the watchdog that restarts the scheduler when it wedges (S15) and heimdall's timer, whose
//! checks run beside the scheduler.

use std::path::Path;

/// Units a world stop never stops, by base name (no instance suffix, no `.service`/`.socket`/
/// `.timer`): the scheduler, the store, the database, the watchdog and heimdall.
pub const KEEP: &[&str] = &[
    "spira-runtime",
    "lc-serve",
    "dolt-beads",
    "spira-watchdog",
    "spira-heimdall-watch",
];

/// The unit names the keep list resolves to on an instance, the order `status` prints them.
pub fn keep_units(sfx: &str) -> Vec<String> {
    vec![
        format!("spira-runtime{sfx}.service"),
        "lc-serve.service".to_string(),
        "dolt-beads.service".to_string(),
        format!("spira-watchdog{sfx}.timer"),
        format!("spira-heimdall-watch{sfx}.timer"),
    ]
}

/// One `status` row for a kept unit, given its `is-active` state and, for a timer, its paired
/// service's last `Result` (sp-2z9y): a timer that fires faithfully into a service that always
/// fails reads as healthy, so a result other than `success` (or none recorded) is shown beside
/// it. The watchdog is the one timer left outside the scheduler (S15), and its failing pass is
/// exactly the failure this row must not hide.
pub fn keep_row(unit: &str, state: &str, svc_result: &str) -> String {
    let state = if state.is_empty() { "inactive" } else { state };
    if !svc_result.is_empty() && svc_result != "success" {
        format!("  {unit:<30} {state} (svc: {svc_result})")
    } else {
        format!("  {unit:<30} {state}")
    }
}

/// The service a timer unit fires (`x.timer` -> `x.service`); `None` for a unit that is not a
/// timer.
pub fn timer_service(unit: &str) -> Option<String> {
    unit.strip_suffix(".timer").map(|b| format!("{b}.service"))
}

/// Whether `unit` is on the keep list, with or without the instance suffix `sfx` (`-prod`).
pub fn is_kept(unit: &str, sfx: &str) -> bool {
    let base = [".service", ".socket", ".timer"]
        .iter()
        .find_map(|s| unit.strip_suffix(s))
        .unwrap_or(unit);
    let base = if sfx.is_empty() {
        base
    } else {
        base.strip_suffix(sfx).unwrap_or(base)
    };
    KEEP.contains(&base)
}

/// One request on the control socket: the argv, answered by one line.
pub trait Control {
    fn call(&self, argv: &[&str]) -> Result<String, String>;
}

/// The runtime's control socket at a path.
pub struct Socket<'a>(pub &'a Path);

impl Control for Socket<'_> {
    fn call(&self, argv: &[&str]) -> Result<String, String> {
        runtime::socket::lc_call(self.0, argv).map_err(|e| {
            format!(
                "the scheduler is not answering on {}: {e}",
                self.0.display()
            )
        })
    }
}

/// `scheduler halt <reason>`: the reply names the journaled halt. An empty reason is sent as
/// `unstated`, the same word the halt stamp carries.
pub fn halt(c: &dyn Control, reason: &str) -> Result<String, String> {
    let reason = if reason.trim().is_empty() {
        "unstated"
    } else {
        reason.trim()
    };
    c.call(&["scheduler", "halt", reason])
}

/// `scheduler resume`.
pub fn resume(c: &dyn Control) -> Result<String, String> {
    c.call(&["scheduler", "resume"])
}

/// One task's row of a `scheduler status` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    pub name: String,
    pub mode: String,
    pub last_fired_at: Option<u64>,
    pub next_due_at: Option<u64>,
    pub lag_ms: Option<u64>,
    pub last_outcome: Option<String>,
    pub in_flight: bool,
    /// `None`: the task has no waits reader. `Some([])`: it reads waits and holds none.
    pub waits: Option<Vec<WaitRow>>,
    /// Why a restart left the task unwoken, when it did.
    pub stalled: Option<String>,
}

/// One outside wait of a task: the object, since when, and what ends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitRow {
    pub on: String,
    pub id: String,
    pub pr: Option<u64>,
    pub repo: Option<String>,
    pub since_ms: Option<u64>,
    pub ends_by: String,
}

/// The parts of a `scheduler status` document the world reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub at: u64,
    pub halted: bool,
    pub held: u64,
    pub tasks: Vec<TaskRow>,
    /// Config changes the scheduler has not taken: `(key, held, wanted)`.
    pub repin: Vec<(String, String, String)>,
    /// What the pending re-pin waits for; empty when nothing waits.
    pub repin_waits: String,
    /// What the last read of GitHub's delivery log could not do, `kind: detail`; `None` when it did all it was asked.
    pub forge_catchup: Option<String>,
}

/// Parse a `scheduler status` document; a document without `at` or `halted` is refused, named.
pub fn parse_status(doc: &str) -> Result<Status, String> {
    let v: serde_json::Value =
        serde_json::from_str(doc).map_err(|e| format!("scheduler status is not JSON: {e}"))?;
    let at = v
        .get("at")
        .and_then(serde_json::Value::as_u64)
        .ok_or("scheduler status carries no `at`")?;
    let halted = v
        .get("halted")
        .and_then(serde_json::Value::as_bool)
        .ok_or("scheduler status carries no `halted`")?;
    let held = v
        .get("held")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let u = |t: &serde_json::Value, k: &str| t.get(k).and_then(serde_json::Value::as_u64);
    let s = |t: &serde_json::Value, k: &str| {
        t.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let tasks = v
        .get("tasks")
        .and_then(serde_json::Value::as_array)
        .map(|ts| {
            ts.iter()
                .map(|t| TaskRow {
                    name: s(t, "name").unwrap_or_default(),
                    mode: s(t, "mode").unwrap_or_default(),
                    last_fired_at: u(t, "last_fired_at"),
                    next_due_at: u(t, "next_due_at"),
                    lag_ms: u(t, "lag_ms"),
                    last_outcome: s(t, "last_outcome"),
                    stalled: s(t, "stalled"),
                    in_flight: t
                        .get("in_flight")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false),
                    waits: t
                        .get("waits")
                        .and_then(serde_json::Value::as_array)
                        .map(|ws| {
                            ws.iter()
                                .map(|w| WaitRow {
                                    on: s(w, "on").unwrap_or_default(),
                                    id: s(w, "id").unwrap_or_default(),
                                    pr: u(w, "pr"),
                                    repo: s(w, "repo"),
                                    since_ms: u(w, "since_ms"),
                                    ends_by: s(w, "ends_by").unwrap_or_default(),
                                })
                                .collect()
                        }),
                })
                .collect()
        })
        .unwrap_or_default();
    let text = |v: &serde_json::Value| v.as_str().unwrap_or("").to_string();
    let repin = v
        .pointer("/repin/pending")
        .and_then(serde_json::Value::as_object)
        .map(|p| {
            p.iter()
                .map(|(k, r)| (k.clone(), text(&r["held"]), text(&r["wanted"])))
                .collect()
        })
        .unwrap_or_default();
    let repin_waits = text(
        v.pointer("/repin/waits")
            .unwrap_or(&serde_json::Value::Null),
    );
    let problem = |k: &str| {
        v.pointer(&format!("/forge_catchup/problem/{k}"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    }; // not a path: a JSON pointer
    let forge_catchup =
        problem("kind").map(|kind| format!("{kind}: {}", problem("detail").unwrap_or_default()));
    Ok(Status {
        at,
        halted,
        held,
        tasks,
        repin,
        repin_waits,
        forge_catchup,
    })
}

/// A span of milliseconds the way a status line reads it: `45s`, `12m`, `3h`, `2d`.
pub fn span(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=119 => format!("{s}s"),
        120..=7199 => format!("{}m", s / 60),
        7200..=172_799 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

/// The headline: halted or running, how many effects the halt holds, and any config change the scheduler has not yet taken.
pub fn headline(s: &Status) -> String {
    let base = if s.halted {
        format!(
            "spira: scheduler HALTED — {} effect(s) held, observation continues",
            s.held
        )
    } else {
        format!("spira: scheduler RUNNING — {} task(s)", s.tasks.len())
    };
    let base = match &s.forge_catchup {
        Some(p) => format!("{base}; forge catch-up: {p}"),
        None => base,
    };
    if s.repin.is_empty() {
        return base;
    }
    let keys: Vec<String> = s
        .repin
        .iter()
        .map(|(k, held, wanted)| format!("{k} {held} -> {wanted}"))
        .collect();
    let waits = if s.repin_waits.is_empty() {
        String::new()
    } else {
        format!(" (waiting for {})", s.repin_waits)
    };
    format!("{base}; re-pin pending: {}{waits}", keys.join(", "))
}

/// One status line per task, against the document's own `at`: last fired, next due, lag and
/// last outcome; `never` for a task that has not fired.
pub fn task_line(t: &TaskRow, at: u64) -> String {
    let fired = t
        .last_fired_at
        .map(|f| format!("{} ago", span(at.saturating_sub(f))))
        .unwrap_or_else(|| "never".into());
    let due = match t.next_due_at {
        Some(d) if d > at => format!("in {}", span(d - at)),
        Some(d) => format!("{} overdue", span(at - d)),
        None => "—".into(),
    };
    let lag = t.lag_ms.map(span).unwrap_or_else(|| "—".into());
    let outcome = t.last_outcome.as_deref().unwrap_or("—");
    let flight = if t.in_flight { " (in flight)" } else { "" };
    let waits = match &t.waits {
        None => String::new(),
        Some(ws) if ws.is_empty() => "  waits on nothing".to_string(),
        Some(ws) => ws.iter().map(|w| wait_text(w, at)).collect(),
    };
    let stalled = t
        .stalled
        .as_deref()
        .map(|why| format!("  NOT RUN since restart: {why}"))
        .unwrap_or_default();
    format!("  {:<30} {:<8} fired {fired:<10} due {due:<14} lag {lag:<6} {outcome}{flight}{waits}{stalled}", t.name, t.mode)
}

fn wait_text(w: &WaitRow, at: u64) -> String {
    let repo = w
        .repo
        .as_deref()
        .map(|r| format!("{r} "))
        .unwrap_or_default();
    let pr = w.pr.map(|n| format!(" PR {n}")).unwrap_or_default();
    let since = w
        .since_ms
        .map(|s| format!(" since {}", span(at.saturating_sub(s))))
        .unwrap_or_default();
    format!(
        "  waits on {repo}{} {}{pr}{since} — ends: {}",
        w.on, w.id, w.ends_by
    )
}

/// What the world and the scheduler disagree about, if anything: a work halt stamp the
/// scheduler does not hold, or a scheduler halt no stamp explains.
pub fn mismatch(stamp_present: bool, s: &Status) -> Option<String> {
    match (stamp_present, s.halted) {
        (true, false) => Some("spira: DEGRADED — the world is halted (stamp present) but the scheduler is RUNNING; rerun: world stop".into()),
        (false, true) => Some("spira: DEGRADED — the scheduler is HALTED with no world halt stamp; lift with: world start".into()),
        _ => None,
    }
}

/// `world cockpit-age`: seconds at `now` that the cockpit's writer task's earliest owed wake is overdue (0 when it owes none), by the
/// same rule every other reader of the cockpit applies; an error says why there is none.
pub fn cockpit_age(c: &dyn Control, now: i64) -> Result<i64, String> {
    let reply = c.call(&["scheduler", "status"])?;
    spira_config::scheduler_link::cockpit_writer_overdue(Some(&reply), now).ok_or_else(|| {
        format!(
            "the scheduler gave no state for {}",
            spira_config::scheduler_link::COCKPIT_WRITER_TASK
        )
    })
}

/// Exit codes of `world scheduler-status`, for a shell caller that must not parse prose.
pub const RC_RUNNING: i32 = 0;
pub const RC_UNANSWERED: i32 = 1;
pub const RC_HALTED: i32 = 2;

/// `world scheduler-status`: the headline and one line per task, and the exit code that says
/// running ([`RC_RUNNING`]), halted ([`RC_HALTED`]) or not answering ([`RC_UNANSWERED`]).
pub fn report(c: &dyn Control) -> (i32, Vec<String>) {
    match c
        .call(&["scheduler", "status"])
        .and_then(|d| parse_status(&d))
    {
        Ok(s) => {
            let mut lines = vec![headline(&s)];
            lines.extend(s.tasks.iter().map(|t| task_line(t, s.at)));
            (if s.halted { RC_HALTED } else { RC_RUNNING }, lines)
        }
        Err(e) => (
            RC_UNANSWERED,
            vec![format!("spira: scheduler UNKNOWN — {e}")],
        ),
    }
}

/// `world scheduler-status --json`: the document as the scheduler sent it, for a caller that
/// parses it, with the same exit codes as [`report`]; the error line when it does not answer.
pub fn raw(c: &dyn Control) -> (i32, String) {
    match c.call(&["scheduler", "status"]) {
        Ok(doc) => match parse_status(&doc) {
            Ok(s) => (if s.halted { RC_HALTED } else { RC_RUNNING }, doc),
            Err(e) => (RC_UNANSWERED, format!("spira: scheduler UNKNOWN — {e}")),
        },
        Err(e) => (RC_UNANSWERED, format!("spira: scheduler UNKNOWN — {e}")),
    }
}

/// The window in seconds and whether to print JSON, from `scheduler-firings`'s named arguments: `--since SECS` (default 600, at least 1) and `--json`.
pub fn firings_args(args: &[String]) -> Option<(u64, bool)> {
    let (mut since, mut json, mut it) = (Some(600u64), false, args.iter());
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--since" => since = it.next().and_then(|v| v.parse().ok()).filter(|s| *s > 0),
            _ => return None,
        }
    }
    since.map(|s| (s, json))
}

/// Exit of a `scheduler-look` whose arguments are refused, before anything is sent.
pub const RC_USAGE: i32 = 64;

pub const LOOK_HELP: &str = "usage: world scheduler-look (--task NAME | --all) --reason TEXT
  Makes the named task, or every task, run once now as an ordinary run, counted by
  `scheduler-firings` under the cause `look`; the actor and the reason are recorded with the run.
  --task NAME     the task to run; an unknown name is refused and the known names listed
  --all           every task; exactly one of --task and --all
  --reason TEXT   why the look is made (required)
  -h, --help      this text
exit: 0 the scheduler took the look, 1 the scheduler refused it or did not answer, 64 the arguments were refused (nothing sent)";

#[derive(Debug, PartialEq, Eq)]
pub struct LookArgs {
    pub task: Option<String>,
    pub reason: String,
}

/// `scheduler-look`'s named arguments; a refusal is the line that names the fix, and the caller exits [`RC_USAGE`] with it.
pub fn look_args(args: &[String]) -> Result<LookArgs, String> {
    let (mut task, mut all, mut reason, mut it) = (None, false, None, args.iter());
    while let Some(a) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} takes a value: {flag} <value>"))
        };
        match a.as_str() {
            "--all" => all = true,
            "--task" => task = Some(value("--task")?),
            "--reason" => reason = Some(value("--reason")?),
            bare if !bare.starts_with("--") => return Err(format!("{bare:?} is a bare word; name it: --task {bare}")),
            flag => return Err(format!("unknown argument {flag}; scheduler-look takes --task NAME or --all, and --reason TEXT")),
        }
    }
    let reason = reason
        .filter(|r| !r.trim().is_empty())
        .ok_or("a look needs --reason TEXT: who looked and why is recorded with the run")?;
    if task.is_some() == all {
        return Err("name exactly one of --task NAME or --all".into());
    }
    Ok(LookArgs { task, reason })
}

/// `world scheduler-look`: the scheduler runs the task, or every task, once now. Exit codes as [`firings`]'s: [`RC_RUNNING`] when the scheduler took the look, [`RC_UNANSWERED`] when it refused it or did not answer.
pub fn look(c: &dyn Control, args: &LookArgs, actor: &str) -> (i32, Vec<String>) {
    let target: Vec<&str> = match &args.task {
        Some(t) => vec!["--task", t],
        None => vec!["--all"],
    };
    let argv: Vec<&str> = ["scheduler", "look"]
        .into_iter()
        .chain(target)
        .chain(["--actor", actor, "--reason", &args.reason])
        .collect();
    match c.call(&argv) {
        Ok(reply) => (RC_RUNNING, vec![reply]),
        Err(e) => (
            RC_UNANSWERED,
            vec![format!("spira: scheduler look not taken — {e}")],
        ),
    }
}

/// `world scheduler-firings --since <secs>`: one line per task that ran, largest total first, then a total line; with `json` the scheduler's document as it sent it. Exit codes as [`report`]'s: [`RC_RUNNING`] answered, [`RC_UNANSWERED`] not.
pub fn firings(c: &dyn Control, since_secs: u64, json: bool) -> (i32, Vec<String>) {
    let unanswered = |e: String| {
        (
            RC_UNANSWERED,
            vec![format!("spira: scheduler UNKNOWN — {e}")],
        )
    };
    let doc = match c.call(&["scheduler", "firings", &since_secs.to_string()]) {
        Ok(d) => d,
        Err(e) => return unanswered(e),
    };
    let v: serde_json::Value = match serde_json::from_str(&doc) {
        Ok(v) => v,
        Err(e) => return unanswered(format!("scheduler firings is not JSON: {e}")),
    };
    if json {
        return (RC_RUNNING, vec![doc]);
    }
    let n =
        |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_u64).unwrap_or(0);
    let (asked, held) = (n(&v, "since_secs"), n(&v, "held_secs"));
    let mut lines = vec![if held < asked {
        format!(
            "spira: scheduler runs over the last {asked}s — the record holds only the last {held}s"
        )
    } else {
        format!("spira: scheduler runs over the last {asked}s")
    }];
    let mut tasks: Vec<&serde_json::Value> = v
        .get("tasks")
        .and_then(serde_json::Value::as_array)
        .map(|t| t.iter().collect())
        .unwrap_or_default();
    tasks.sort_by(|a, b| {
        n(b, "runs")
            .cmp(&n(a, "runs"))
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    let mut total = 0;
    for t in &tasks {
        total += n(t, "runs");
        let details = t
            .get("by_detail")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let causes: Vec<String> = t
            .get("by_kind")
            .and_then(serde_json::Value::as_object)
            .map(|kinds| {
                kinds
                    .iter()
                    .map(|(kind, runs)| {
                        let of_kind: Vec<String> = details
                            .iter()
                            .filter(|d| {
                                d["kind"] == kind.as_str()
                                    && !d["detail"].as_str().unwrap_or("").is_empty()
                            })
                            .map(|d| {
                                format!("{} x{}", d["detail"].as_str().unwrap_or(""), n(d, "runs"))
                            })
                            .collect();
                        let shown = if of_kind.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", of_kind.join(", "))
                        };
                        format!("{kind} {}{shown}", runs.as_u64().unwrap_or(0))
                    })
                    .collect()
            })
            .unwrap_or_default();
        lines.push(format!(
            "  {:<34} {:>5}  {}",
            t["name"].as_str().unwrap_or("?"),
            n(t, "runs"),
            causes.join("; ")
        ));
    }
    lines.push(format!("  total {total} run(s) by {} task(s)", tasks.len()));
    (RC_RUNNING, lines)
}

/// `world scheduler-state <task>`: the task's carried state body, with [`raw`]'s exit codes; the error line when the scheduler refuses or does not answer.
pub fn state(c: &dyn Control, task: &str) -> (i32, String) {
    match c.call(&["scheduler", "state", task]) {
        Ok(body) => (RC_RUNNING, body),
        Err(e) => (RC_UNANSWERED, format!("spira: scheduler UNKNOWN — {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // covers: UC-instance-lifecycle-44
    #[test_id(ttm2hnt)]
    #[test]
    fn a_kept_timer_whose_service_failed_shows_the_result() {
        assert_eq!(
            keep_row("spira-watchdog-prod.timer", "active", "timeout"),
            format!(
                "  {:<30} active (svc: timeout)",
                "spira-watchdog-prod.timer"
            )
        );
        assert_eq!(
            keep_row("spira-watchdog-prod.timer", "active", "success"),
            format!("  {:<30} active", "spira-watchdog-prod.timer")
        );
        assert_eq!(
            keep_row("spira-watchdog-prod.timer", "active", ""),
            format!("  {:<30} active", "spira-watchdog-prod.timer")
        );
        assert_eq!(
            keep_row("lc-serve.service", "", ""),
            format!("  {:<30} inactive", "lc-serve.service")
        );
        assert_eq!(
            timer_service("spira-watchdog-prod.timer").as_deref(),
            Some("spira-watchdog-prod.service")
        );
        assert_eq!(timer_service("lc-serve.service"), None);
    }

    #[test_id(tx6f0re)]
    #[test]
    fn the_cockpit_age_is_the_writer_tasks_and_no_fire_or_no_reply_is_no_age() {
        struct Says(Result<String, String>);
        impl Control for Says {
            fn call(&self, _: &[&str]) -> Result<String, String> {
                self.0.clone()
            }
        }
        let fired = |at: &str| {
            Says(Ok(format!(
                r#"{{"tasks":[{{"name":"cockpit-tier-5s","next_due_at":{at}}}]}}"#
            )))
        };
        assert_eq!(cockpit_age(&fired("93000"), 100), Ok(7));
        assert_eq!(cockpit_age(&fired("null"), 100), Ok(0));
        assert!(cockpit_age(&Says(Ok(r#"{"tasks":[]}"#.into())), 100)
            .unwrap_err()
            .contains("cockpit-tier-5s"));
        assert_eq!(
            cockpit_age(&Says(Err("down".into())), 100),
            Err("down".into())
        );
    }

    #[test_id(tpo6tu5)]
    #[test]
    fn the_headline_names_a_config_change_the_scheduler_has_not_taken_and_what_it_waits_for() {
        let doc = |repin: &str| format!(r#"{{"at":1,"halted":false,"tasks":[],"repin":{repin}}}"#);
        let quiet = parse_status(&doc(r#"{"pending":{},"waits":""}"#)).unwrap();
        assert_eq!(headline(&quiet), "spira: scheduler RUNNING — 0 task(s)");
        let waiting = parse_status(&doc(r#"{"pending":{"SPIRA_MAX_DWARVES":{"held":"0","wanted":"4"}},"waits":"the batcher to finish the round it is driving"}"#)).unwrap();
        assert_eq!(headline(&waiting), "spira: scheduler RUNNING — 0 task(s); re-pin pending: SPIRA_MAX_DWARVES 0 -> 4 (waiting for the batcher to finish the round it is driving)");
        assert!(
            parse_status(r#"{"at":1,"halted":false}"#)
                .unwrap()
                .repin
                .is_empty(),
            "an older scheduler's document has no repin section"
        );
    }

    const FIRINGS: &str = r#"{"schema":1,"since_secs":600,"held_secs":600,"tasks":[
        {"name":"quiet.task","runs":2,"by_kind":{"period":2},"by_detail":[{"kind":"period","detail":"quiet.task","runs":2}]},
        {"name":"busy.task","runs":5,"by_kind":{"boot":1,"store":4},"by_detail":[{"kind":"boot","detail":"busy.task","runs":1},{"kind":"store","detail":"bead/1","runs":3},{"kind":"store","detail":"bead/2","runs":1}]}]}"#;

    fn serve(reply: &'static str, dir: &testkit::TempDir) -> std::path::PathBuf {
        let path = dir.path().join("control.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|argv| {
                if argv == ["scheduler", "firings", "600"] {
                    Ok(reply.to_string())
                } else {
                    Err(runtime::RuntimeError::refused(format!(
                        "unexpected {argv:?}"
                    )))
                }
            })
        });
        path
    }

    #[test_id(tfw6n3d)]
    #[test]
    fn firings_prints_one_line_per_task_largest_first_then_a_total_and_exits_0() {
        let dir = testkit::TempDir::new("world-firings");
        let path = serve(FIRINGS, &dir);
        let (rc, lines) = firings(&Socket(&path), 600, false);
        assert_eq!(rc, RC_RUNNING);
        assert_eq!(
            lines,
            vec![
                "spira: scheduler runs over the last 600s".to_string(),
                format!(
                    "  {:<34} {:>5}  boot 1 (busy.task x1); store 4 (bead/1 x3, bead/2 x1)",
                    "busy.task", 5
                ),
                format!("  {:<34} {:>5}  period 2 (quiet.task x2)", "quiet.task", 2),
                "  total 7 run(s) by 2 task(s)".to_string(),
            ]
        );
        assert_eq!(
            firings(&Socket(&path), 600, true),
            (RC_RUNNING, vec![FIRINGS.to_string()])
        );
    }

    #[test_id(t8hq2vk)]
    #[test]
    fn firings_says_when_the_record_holds_less_than_asked_and_exits_1_with_no_socket_answering() {
        let dir = testkit::TempDir::new("world-firings-short");
        let path = serve(
            r#"{"schema":1,"since_secs":600,"held_secs":42,"tasks":[]}"#,
            &dir,
        );
        let (rc, lines) = firings(&Socket(&path), 600, false);
        assert_eq!(
            (rc, lines[0].as_str()),
            (
                RC_RUNNING,
                "spira: scheduler runs over the last 600s — the record holds only the last 42s"
            )
        );
        let none = dir.path().join("nobody.sock");
        let (rc, lines) = firings(&Socket(&none), 600, false);
        assert_eq!(rc, RC_UNANSWERED);
        assert!(
            lines[0].starts_with("spira: scheduler UNKNOWN"),
            "{lines:?}"
        );
    }

    #[test_id(tq3y7ns)]
    #[test]
    fn firings_arguments_default_to_ten_minutes_and_refuse_what_is_not_named() {
        let args = |a: &[&str]| firings_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(args(&[]), Some((600, false)));
        assert_eq!(args(&["--since", "90", "--json"]), Some((90, true)));
        for bad in [
            &["90"][..],
            &["--since"],
            &["--since", "soon"],
            &["--since", "0"],
            &["--window", "5"],
        ] {
            assert_eq!(args(bad), None, "{bad:?}");
        }
    }

    #[test_id(ty9lrg6)]
    #[test]
    fn look_arguments_take_one_of_task_or_all_with_a_reason_and_refuse_a_bare_word() {
        let args = |a: &[&str]| look_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            args(&["--task", "heartbeat", "--reason", "restore"]),
            Ok(LookArgs {
                task: Some("heartbeat".into()),
                reason: "restore".into()
            })
        );
        assert_eq!(
            args(&["--reason", "r", "--all"]),
            Ok(LookArgs {
                task: None,
                reason: "r".into()
            })
        );
        assert!(args(&["heartbeat", "--reason", "r"])
            .unwrap_err()
            .contains("--task heartbeat"));
        for (bad, names) in [
            (&["--task", "a"][..], "--reason"),
            (&["--all", "--reason", " "], "--reason"),
            (&["--task", "a", "--all", "--reason", "r"], "exactly one"),
            (&["--reason", "r"], "exactly one"),
            (&["--task"], "--task"),
            (&["--now", "--reason", "r"], "--now"),
        ] {
            assert!(args(bad).unwrap_err().contains(names), "{bad:?}");
        }
    }

    #[test_id(tpmj2jx)]
    #[test]
    fn look_sends_the_target_actor_and_reason_and_exits_as_firings_does_when_nothing_answers() {
        let f = Fake::ok("scheduler.look x");
        let a = LookArgs {
            task: Some("heartbeat".into()),
            reason: "restore of the store".into(),
        };
        assert_eq!(
            look(&f, &a, "ada"),
            (RC_RUNNING, vec!["scheduler.look x".to_string()])
        );
        assert_eq!(
            *f.calls.borrow(),
            vec![[
                "scheduler",
                "look",
                "--task",
                "heartbeat",
                "--actor",
                "ada",
                "--reason",
                "restore of the store"
            ]
            .map(String::from)
            .to_vec()]
        );
        let none = Fake {
            calls: RefCell::new(Vec::new()),
            reply: Err("the scheduler is not answering".into()),
        };
        assert_eq!(
            look(
                &none,
                &LookArgs {
                    task: None,
                    reason: "r".into()
                },
                "ada"
            )
            .0,
            RC_UNANSWERED
        );
        assert_eq!(none.calls.borrow()[0][2], "--all");
    }

    struct Fake {
        calls: RefCell<Vec<Vec<String>>>,
        reply: Result<String, String>,
    }

    impl Fake {
        fn ok(reply: &str) -> Fake {
            Fake {
                calls: RefCell::new(Vec::new()),
                reply: Ok(reply.into()),
            }
        }
    }

    impl Control for Fake {
        fn call(&self, argv: &[&str]) -> Result<String, String> {
            self.calls
                .borrow_mut()
                .push(argv.iter().map(|s| s.to_string()).collect());
            self.reply.clone()
        }
    }

    #[test_id(tor1eyq)]
    #[test]
    fn halt_sends_the_reason_as_one_argument() {
        let f = Fake::ok("scheduler.halted x");
        assert_eq!(halt(&f, "planted reason"), Ok("scheduler.halted x".into()));
        assert_eq!(
            *f.calls.borrow(),
            vec![vec![
                "scheduler".to_string(),
                "halt".into(),
                "planted reason".into()
            ]]
        );
    }

    #[test_id(tghxn8j)]
    #[test]
    fn an_empty_reason_halts_as_unstated() {
        let f = Fake::ok("ok");
        halt(&f, "  ").unwrap();
        assert_eq!(f.calls.borrow()[0][2], "unstated");
    }

    #[test_id(tsoj81g)]
    #[test]
    fn resume_sends_scheduler_resume() {
        let f = Fake::ok("ok");
        resume(&f).unwrap();
        assert_eq!(
            *f.calls.borrow(),
            vec![vec!["scheduler".to_string(), "resume".into()]]
        );
    }

    #[test_id(tkpxefd)]
    #[test]
    fn a_refused_call_is_the_error() {
        let f = Fake {
            calls: RefCell::new(Vec::new()),
            reply: Err("down".into()),
        };
        assert_eq!(halt(&f, "x"), Err("down".into()));
    }

    #[test_id(tmsgzb5)]
    #[test]
    fn the_keep_list_holds_the_scheduler_the_store_dolt_the_watchdog_and_heimdall() {
        for u in [
            "spira-runtime-prod.service",
            "spira-runtime.service",
            "lc-serve.service",
            "dolt-beads.service",
            "spira-watchdog-prod.timer",
            "spira-watchdog-prod.service",
            "spira-heimdall-watch-prod.timer",
            "spira-heimdall-watch-prod.service",
        ] {
            assert!(is_kept(u, "-prod"), "{u}");
        }
        for u in [
            "spira-sentinel-prod.timer",
            "spira-loom-prod.service",
            "spira-runtime-watch-prod.service",
            "spira-mail-deliver-prod.service",
        ] {
            assert!(!is_kept(u, "-prod"), "{u}");
        }
        assert_eq!(
            keep_units("-prod"),
            vec![
                "spira-runtime-prod.service",
                "lc-serve.service",
                "dolt-beads.service",
                "spira-watchdog-prod.timer",
                "spira-heimdall-watch-prod.timer"
            ]
        );
    }

    const DOC: &str = r#"{"schema":1,"at":1000000,"halted":true,"held":3,"tasks":[
        {"name":"sentinel-call","mode":"act","state":null,"last_fired_at":940000,"last_due_at":940000,"lag_ms":1200,"next_due_at":1060000,"last_outcome":"succeeded","in_flight":false},
        {"name":"watch.tower","mode":"observe","state":null,"last_fired_at":null,"last_due_at":null,"lag_ms":null,"next_due_at":900000,"last_outcome":null,"in_flight":true}
    ],"classes":[]}"#;

    #[test_id(thxvv10)]
    #[test]
    fn the_headline_names_a_forge_catch_up_that_could_not_do_what_it_was_asked() {
        let doc = r#"{"at":1,"halted":false,"tasks":[],"forge_catchup":{"passes":2,"problem":{"kind":"position-missing","detail":"no delivery has been journaled yet","at":5}}}"#;
        let s = parse_status(doc).unwrap();
        assert!(
            headline(&s)
                .contains("forge catch-up: position-missing: no delivery has been journaled yet"),
            "{}",
            headline(&s)
        );
        let quiet = parse_status(
            r#"{"at":1,"halted":false,"tasks":[],"forge_catchup":{"passes":2,"problem":null}}"#,
        )
        .unwrap();
        assert!(!headline(&quiet).contains("catch-up"));
    }

    #[test_id(t921p0f)]
    #[test]
    fn status_parses_the_halt_and_each_task() {
        let s = parse_status(DOC).unwrap();
        assert!(s.halted);
        assert_eq!((s.at, s.held, s.tasks.len()), (1_000_000, 3, 2));
        assert_eq!(s.tasks[0].name, "sentinel-call");
        assert_eq!(s.tasks[0].last_fired_at, Some(940_000));
        assert_eq!(s.tasks[1].last_fired_at, None);
        assert!(s.tasks[1].in_flight);
    }

    #[test_id(tnkmsll)]
    #[test]
    fn a_document_without_halted_is_refused_named() {
        assert!(parse_status(r#"{"at":1}"#).unwrap_err().contains("halted"));
        assert!(parse_status("not json").unwrap_err().contains("not JSON"));
    }

    #[test_id(t48dsod)]
    #[test]
    fn task_lines_read_last_fired_next_due_and_lag_against_the_documents_time() {
        let s = parse_status(DOC).unwrap();
        let a = task_line(&s.tasks[0], s.at);
        assert!(
            a.contains("sentinel-call")
                && a.contains("fired 60s ago")
                && a.contains("due in 60s")
                && a.contains("lag 1s")
                && a.contains("succeeded"),
            "{a}"
        );
        let b = task_line(&s.tasks[1], s.at);
        assert!(
            b.contains("fired never") && b.contains("100s overdue") && b.contains("(in flight)"),
            "{b}"
        );
    }

    #[test_id(tbmzlym)]
    #[test]
    fn a_task_a_restart_left_unwoken_is_named_with_the_reason_on_its_line() {
        let doc = r#"{"at":1000,"halted":false,"tasks":[{"name":"a","mode":"act","stalled":"saved revision absent"},{"name":"b","mode":"act","stalled":null}]}"#;
        let s = parse_status(doc).unwrap();
        assert!(task_line(&s.tasks[0], s.at)
            .ends_with("  NOT RUN since restart: saved revision absent"));
        assert!(!task_line(&s.tasks[1], s.at).contains("NOT RUN"));
    }

    #[test_id(trfr5b6)]
    #[test]
    fn a_wait_is_printed_with_its_object_age_and_end_and_a_task_without_a_reader_prints_none() {
        let task = |waits: &str| {
            format!(
                r#"{{"at":50000000,"halted":false,"tasks":[{{"name":"queue.step","mode":"x","waits":{waits}}}]}}"#
            )
        };
        let line = |waits: &str| {
            let s = parse_status(&task(waits)).unwrap();
            task_line(&s.tasks[0], s.at)
        };
        let since = 50_000_000 - 13 * 3_600_000;
        let w = line(&format!(
            r#"[{{"on":"batch","id":"b1:2","pr":360,"repo":"pokedumpster","since_ms":{since},"ends_by":"owner concierge"}}]"#
        ));
        assert!(
            w.ends_with(
                "  waits on pokedumpster batch b1:2 PR 360 since 13h — ends: owner concierge"
            ),
            "{w}"
        );
        assert!(line("[]").ends_with("  waits on nothing"));
        assert!(!line("null").contains("waits"));
    }

    #[test_id(tl2nblx)]
    #[test]
    fn the_headline_says_halted_and_what_it_holds() {
        let s = parse_status(DOC).unwrap();
        assert!(headline(&s).contains("HALTED") && headline(&s).contains("3 effect(s) held"));
        let r = Status { halted: false, ..s };
        assert!(headline(&r).contains("RUNNING") && headline(&r).contains("2 task(s)"));
    }

    #[test_id(t08sa7d)]
    #[test]
    fn a_stamp_and_a_scheduler_that_disagree_are_named() {
        let s = parse_status(DOC).unwrap();
        assert_eq!(mismatch(true, &s), None);
        assert!(mismatch(false, &s).unwrap().contains("no world halt stamp"));
        let r = Status { halted: false, ..s };
        assert!(mismatch(true, &r).unwrap().contains("scheduler is RUNNING"));
        assert_eq!(mismatch(false, &r), None);
    }

    #[test_id(tvhmxay)]
    #[test]
    fn report_says_running_halted_or_unanswered_by_exit_code() {
        let (rc, lines) = report(&Fake::ok(DOC));
        assert_eq!(rc, RC_HALTED);
        assert!(lines[0].contains("HALTED"), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("sentinel-call")),
            "{lines:?}"
        );
        let running = DOC.replace(r#""halted":true"#, r#""halted":false"#);
        assert_eq!(report(&Fake::ok(&running)).0, RC_RUNNING);
        let down = Fake {
            calls: RefCell::new(Vec::new()),
            reply: Err("not answering".into()),
        };
        let (rc, lines) = report(&down);
        assert_eq!(rc, RC_UNANSWERED);
        assert!(
            lines[0].contains("UNKNOWN") && lines[0].contains("not answering"),
            "{lines:?}"
        );
        assert_eq!(report(&Fake::ok("garbage")).0, RC_UNANSWERED);
    }

    #[test_id(t9o614y)]
    #[test]
    fn raw_hands_back_the_document_with_reports_exit_codes() {
        assert_eq!(raw(&Fake::ok(DOC)), (RC_HALTED, DOC.to_string()));
        let running = DOC.replace(r#""halted":true"#, r#""halted":false"#);
        assert_eq!(raw(&Fake::ok(&running)), (RC_RUNNING, running.clone()));
        let down = Fake {
            calls: RefCell::new(Vec::new()),
            reply: Err("not answering".into()),
        };
        assert_eq!(raw(&down).0, RC_UNANSWERED);
        assert_eq!(raw(&Fake::ok("garbage")).0, RC_UNANSWERED);
    }

    #[test_id(tg7y2ws)]
    #[test]
    fn state_hands_back_the_carried_body_or_the_error_line() {
        let f = Fake::ok(r#"{"uncalled":{}}"#);
        assert_eq!(
            state(&f, "sentinel-call"),
            (RC_RUNNING, r#"{"uncalled":{}}"#.to_string())
        );
        assert_eq!(
            *f.calls.borrow(),
            vec![vec![
                "scheduler".to_string(),
                "state".into(),
                "sentinel-call".into()
            ]]
        );
        let down = Fake {
            calls: RefCell::new(Vec::new()),
            reply: Err("sentinel-call carries no state yet".into()),
        };
        let (rc, line) = state(&down, "sentinel-call");
        assert_eq!(rc, RC_UNANSWERED);
        assert!(
            line.starts_with("spira: scheduler UNKNOWN — ")
                && line.contains("carries no state yet"),
            "{line}"
        );
    }

    #[test_id(tjuwng9)]
    #[test]
    fn the_socket_speaks_the_control_wire() {
        let dir = testkit::TempDir::new("world-sched");
        let path = dir.path().join("ctl.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let t = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            runtime::socket::answer_one(stream, &|argv: &[String]| {
                Ok(format!("got {}", argv.join(" ")))
            })
            .unwrap();
        });
        assert_eq!(
            halt(&Socket(&path), "why"),
            Ok("got scheduler halt why".into())
        );
        t.join().unwrap();
    }
}
