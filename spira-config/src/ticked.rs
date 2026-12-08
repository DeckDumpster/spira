//! A runtime task's pulse: the running scheduler holds when each task's observe last answered,
//! and whoever asks whether a task is alive reads that from `scheduler status`.

use std::path::Path;

/// The running scheduler's `scheduler status` reply, on the socket the config names.
pub fn status() -> Result<String, String> {
    status_at(Path::new(
        crate::process::cfg("SPIRA_RUNTIME_SOCKET")?.trim(),
    ))
}

/// [`status`] holding only the rows of `names`.
pub fn tasks(names: &[&str]) -> Result<String, String> {
    crate::scheduler_link::tasks(
        Path::new(crate::process::cfg("SPIRA_RUNTIME_SOCKET")?.trim()),
        names,
    )
}

pub fn status_at(sock: &Path) -> Result<String, String> {
    crate::scheduler_link::call(sock, &["scheduler", "status"])
}

/// Seconds since the task last observed, by a `scheduler status` reply; `None` when the reply
/// does not parse, lacks the task, or the task never has. The reply's `at` is the scheduler's
/// last turn, so a later `now_ms` counts instead: a stopped scheduler's tasks keep going quiet.
pub fn quiet_secs(status: &str, task: &str, now_ms: u64) -> Option<u64> {
    let doc: serde_json::Value = serde_json::from_str(status).ok()?;
    let at = doc["at"].as_u64()?;
    let observed = doc["tasks"]
        .as_array()?
        .iter()
        .find(|t| t["name"] == task)?["observed_at"]
        .as_u64()?;
    Some(at.max(now_ms).saturating_sub(observed) / 1000)
}

/// Seconds past due of the task's earliest owed wake (`next_due_at`) at `now_ms`: `Some(0)` for a
/// task owed none, which is idle and not late; `None` when the reply does not parse or lacks the task.
pub fn overdue_secs(status: &str, task: &str, now_ms: u64) -> Option<u64> {
    let doc: serde_json::Value = serde_json::from_str(status).ok()?;
    let row = doc["tasks"]
        .as_array()?
        .iter()
        .find(|t| t["name"] == task)?;
    Some(
        row["next_due_at"]
            .as_u64()
            .map_or(0, |due| now_ms.saturating_sub(due) / 1000),
    )
}

/// The task's `refused` text, the runtime's report that it refuses the task's config; `None` when null or absent, the task is absent, or the reply does not parse.
pub fn refused(status: &str, task: &str) -> Option<String> {
    let doc: serde_json::Value = serde_json::from_str(status).ok()?;
    let row = doc["tasks"]
        .as_array()?
        .iter()
        .find(|t| t["name"] == task)?;
    row["refused"].as_str().map(str::to_string)
}

/// Epoch seconds the task's earliest owed wake (`next_due_at`) falls due; `None` for a task owed none, absent from the reply, or a reply that does not parse.
pub fn owed_at_secs(status: &str, task: &str) -> Option<u64> {
    let doc: serde_json::Value = serde_json::from_str(status).ok()?;
    let row = doc["tasks"]
        .as_array()?
        .iter()
        .find(|t| t["name"] == task)?;
    row["next_due_at"].as_u64().map(|at| at / 1000)
}

/// Epoch seconds the task last observed; `None` for a task that has not, absent from the reply, or a reply that does not parse.
pub fn observed_at_secs(status: &str, task: &str) -> Option<u64> {
    let doc: serde_json::Value = serde_json::from_str(status).ok()?;
    let row = doc["tasks"]
        .as_array()?
        .iter()
        .find(|t| t["name"] == task)?;
    row["observed_at"].as_u64().map(|at| at / 1000)
}

/// The task an effect name is the observe probe of: `batcher.local.observe` is `batcher.local`'s.
pub fn task_of_probe(effect: &str) -> Option<&str> {
    effect.strip_suffix(".observe").filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t67zwm3)]
    #[test]
    fn only_an_observe_probe_names_a_task() {
        assert_eq!(
            task_of_probe("batcher.local.observe"),
            Some("batcher.local")
        );
        assert_eq!(task_of_probe("batcher.local.land"), None);
        assert_eq!(task_of_probe(".observe"), None);
    }

    #[test_id(t840dbn)]
    #[test]
    fn a_tasks_quiet_time_is_counted_from_when_it_observed_and_an_absent_task_has_none() {
        let reply = r#"{"at":100000,"tasks":[{"name":"batcher.local","observed_at":70000},{"name":"landing","observed_at":null}]}"#;
        assert_eq!(quiet_secs(reply, "batcher.local", 100_000), Some(30));
        assert_eq!(quiet_secs(reply, "gate.worker", 100_000), None);
        assert_eq!(quiet_secs(reply, "landing", 100_000), None);
        assert_eq!(
            quiet_secs("cannot tell: no turn has run yet", "batcher.local", 100_000),
            None
        );
    }

    #[test_id(tr574u9)]
    #[test]
    fn a_reply_whose_last_turn_is_old_does_not_keep_a_task_fresh() {
        let reply = r#"{"at":100000,"tasks":[{"name":"landing","observed_at":100000}]}"#;
        assert_eq!(quiet_secs(reply, "landing", 700_000), Some(600));
        assert_eq!(quiet_secs(reply, "landing", 99_000), Some(0));
    }

    #[test_id(tqizg4z)]
    #[test]
    fn a_task_is_overdue_only_by_a_wake_it_is_owed() {
        let reply = r#"{"at":100000,"tasks":[{"name":"idle","next_due_at":null,"last_fired_at":1},{"name":"owed","next_due_at":40000}]}"#;
        assert_eq!(overdue_secs(reply, "idle", 100_000), Some(0));
        assert_eq!(overdue_secs(reply, "owed", 100_000), Some(60));
        assert_eq!(
            overdue_secs(reply, "owed", 30_000),
            Some(0),
            "a wake not yet due is not late"
        );
        assert_eq!(overdue_secs(reply, "absent", 100_000), None);
        assert_eq!(overdue_secs("not json", "idle", 100_000), None);
    }

    #[test_id(tfrk0m0)]
    #[test]
    fn the_last_observe_is_the_rows_observed_at_in_seconds_and_a_task_without_one_has_none() {
        let reply = r#"{"tasks":[{"name":"a","observed_at":70999},{"name":"b","observed_at":null},{"name":"c"}]}"#;
        assert_eq!(observed_at_secs(reply, "a"), Some(70));
        assert_eq!(observed_at_secs(reply, "b"), None);
        assert_eq!(observed_at_secs(reply, "c"), None);
        assert_eq!(observed_at_secs(reply, "absent"), None);
        assert_eq!(observed_at_secs("not json", "a"), None);
    }

    #[test_id(tsgtgr0)]
    #[test]
    fn a_tasks_refusal_is_its_refused_text_and_nothing_else_has_one() {
        let reply = r#"{"tasks":[{"name":"a","refused":"bad bound"},{"name":"b","refused":null},{"name":"c"}]}"#;
        assert_eq!(refused(reply, "a").as_deref(), Some("bad bound"));
        assert_eq!(refused(reply, "b"), None);
        assert_eq!(refused(reply, "c"), None);
        assert_eq!(refused(reply, "absent"), None);
        assert_eq!(refused("not json", "a"), None);
    }
}
