//! The control store's size gauges: the main file and each day-file family.

use std::time::SystemTime;

use spira_otel::metrics::Series;
use state_store::Backend;

pub const FILE_BYTES_GAUGE: &str = "spira_state_store_file_bytes";
pub const FREE_BYTES_GAUGE: &str = "spira_state_store_free_bytes";
pub const ATTEMPTS_OPEN_GAUGE: &str = "spira_attempts_open";
pub const ATTEMPT_STALE_REFUSED: &str = "spira_attempt_stale_refused_total";
pub const FAMILY_BYTES_GAUGE: &str = "spira_state_store_family_bytes";

pub const OWED_OVERDUE_GAUGE: &str = "spira_owed_duty_overdue_deadline_seconds";
pub const OWED_OVERDUE_DETAIL_GAUGE: &str = "spira_owed_duty_overdue_detail";

/// One series per open owed duty past its deadline: its deadline, under the labels that never
/// change; and, beside it, what the alert's summary shows, which does.
pub fn owed_overdue_series(
    owed: &[crate::control::store::DutyRecord],
    waited_on: impl Fn(&lifecycle::duty::DutyRow) -> String,
    at: SystemTime,
) -> Vec<Series> {
    let mut out = Vec::new();
    for d in owed {
        let row = &d.row;
        let identity = vec![
            ("id".to_string(), row.duty_id.clone()),
            ("owner".to_string(), row.owner.clone()),
            ("opened_at".to_string(), d.opened_at.to_string()),
        ];
        out.push(Series {
            name: OWED_OVERDUE_GAUGE.into(),
            value: row.deadline as f64,
            labels: identity.clone(),
            at,
        });
        let mut detail = identity;
        detail.extend([
            ("text".to_string(), row.text.clone()),
            (
                "condition".to_string(),
                row.condition
                    .as_ref()
                    .map_or_else(|| "none".into(), |c| c.spec()),
            ),
            ("waited_on".to_string(), waited_on(row)),
        ]);
        out.push(Series {
            name: OWED_OVERDUE_DETAIL_GAUGE.into(),
            value: 1.0,
            labels: detail,
            at,
        });
    }
    out
}

/// What a duty's condition waits on, as it stands: each awaited item and its state, or the ask's
/// state. A condition on a fact the store does not hold reads "not tracked".
pub fn waited_on(
    row: &lifecycle::duty::DutyRow,
    item_state: impl Fn(&str) -> String,
    ask_state: impl Fn(&str) -> String,
) -> String {
    let Some(c) = &row.condition else {
        return "nothing".into();
    };
    let items = |ids: Vec<&str>| {
        ids.into_iter()
            .map(|i| format!("{i}={}", item_state(i)))
            .collect::<Vec<_>>()
            .join(",")
    };
    match (c.name.as_str(), c.arg.as_deref(), row.item.as_deref()) {
        ("items-landed", Some(list), _) => items(list.split(',').collect()),
        ("item-state" | "item-live", _, Some(i)) => items(vec![i]),
        ("ask-answered", Some(ask), _) => format!("{ask}={}", ask_state(ask)),
        _ => "not tracked".into(),
    }
}

/// Holds the owed-duty gauges for the next push: what the store holds of each open owed duty past
/// its deadline at `now`. A duty no longer open is no longer held, so its series stops.
pub fn hold_owed_overdue<B: Backend>(store: &crate::control::store::Store<B>, now: SystemTime) {
    let secs = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let owed = match store.owed_overdue(secs) {
        Ok(o) => o,
        Err(e) => return eprintln!("spira-lc serve: owed duty gauges: {e}"),
    };
    let said = |found: state_store::Result<Option<&'static str>>| match found {
        Ok(Some(state)) => state.to_string(),
        Ok(None) => "unknown".into(),
        Err(_) => "unreadable".into(),
    };
    let item = |id: &str| {
        said(
            store
                .record(id)
                .map(|r| r.map(|r| r.value.row.state.as_str())),
        )
    };
    let ask = |id: &str| said(store.ask(id).map(|a| a.map(|a| a.row.state.as_str())));
    let series = owed_overdue_series(&owed, |row| waited_on(row, item, ask), now);
    crate::slow::hold_gauges(series);
}

/// The main file's size and free bytes, as last read.
#[derive(Default)]
pub struct MainBytes {
    /// The head and the checkpoint count read at, and the bytes found.
    held: Option<((u64, u64), (u64, u64))>,
}

impl MainBytes {
    /// Reads the file only when a commit or a checkpoint came since the last read: nothing else
    /// changes its pages.
    pub fn get<B: Backend>(
        &mut self,
        backend: &B,
        checkpoints: u64,
    ) -> state_store::Result<(u64, u64)> {
        let now = (backend.head()?, checkpoints);
        if let Some((_, bytes)) = self.held.filter(|(at, _)| *at == now) {
            return Ok(bytes);
        }
        let bytes = backend.file_bytes()?;
        self.held = Some((now, bytes));
        Ok(bytes)
    }
}

/// The main file's size and free bytes, and the bytes of each family's files.
pub fn file_series<B: Backend>(
    backend: &B,
    main: &mut MainBytes,
    checkpoints: u64,
    at: SystemTime,
) -> state_store::Result<Vec<Series>> {
    let (bytes, free) = main.get(backend, checkpoints)?;
    let gauge = |name: &str, value: u64, labels: Vec<(String, String)>| Series {
        name: name.into(),
        value: value as f64,
        labels,
        at,
    };
    let mut out = vec![
        gauge(FILE_BYTES_GAUGE, bytes, vec![]),
        gauge(FREE_BYTES_GAUGE, free, vec![]),
    ];
    for family in backend.family_files()? {
        let total = family.files.iter().map(|f| f.bytes).sum();
        out.push(gauge(
            FAMILY_BYTES_GAUGE,
            total,
            vec![("family".into(), family.family)],
        ));
    }
    Ok(out)
}

pub const ASK_WEEK_GAUGE: &str = "spira_ask_week";
pub const ASK_ONE_OFF_GAUGE: &str = "spira_ask_week_one_off";
pub const ASK_CASES_GAUGE: &str = "spira_ask_cases";
const WEEK_S: i64 = 7 * 86_400;
/// Under the metrics store's limit on a label, past which it keeps no series.
const LABEL_CHARS: usize = 1_500;

/// The seven days up to `at`: `spira_ask_week` by figure, every figure named so a quiet week
/// reads 0, and one series per one-off answer carrying what was asked and what he said.
pub fn ask_week_series(asks: &[crate::control::store::AskRecord], at: SystemTime) -> Vec<Series> {
    use lifecycle::ask::AskState::{Answered, Withdrawn};
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
        - WEEK_S;
    let ruled_out = |a: &crate::control::store::AskRecord| {
        a.row.state == Withdrawn && a.row.quote.as_deref().is_some_and(cites_a_ruling)
    };
    let created: Vec<_> = asks.iter().filter(|a| a.opened_at > since).collect();
    let withdrawn = created.iter().filter(|a| ruled_out(a)).count();
    let (mut law, mut reasoned, mut bare, mut misses, mut repeats) = (0, 0, 0, 0, 0);
    let mut out = Vec::new();
    for a in asks
        .iter()
        .filter(|a| a.row.state == Answered && a.closed_at.is_some_and(|t| t > since))
    {
        let class = a.class.clone().unwrap_or_default();
        if let Some(miss) = &class.missed {
            misses += 1;
            repeats += usize::from(miss.repeat);
        }
        if class.law.is_some() || class.missed.is_some() {
            law += 1;
            continue;
        }
        match class.one_off {
            Some(_) => reasoned += 1,
            None => bare += 1,
        }
        let clip = |s: &str| match s.char_indices().nth(LABEL_CHARS) {
            Some((end, _)) => format!("{}… (cut; `spira-lc show-ask {}`)", &s[..end], a.row.ask_id),
            None => s.to_string(),
        };
        out.push(Series {
            name: ASK_ONE_OFF_GAUGE.into(),
            value: 1.0,
            labels: vec![
                ("ask".into(), a.row.ask_id.clone()),
                (
                    "question".into(),
                    clip(a.subject.as_deref().unwrap_or("(no subject)")),
                ),
                (
                    "words".into(),
                    clip(a.row.quote.as_deref().unwrap_or_default()),
                ),
                (
                    "reason".into(),
                    clip(class.one_off.as_deref().unwrap_or("none given")),
                ),
            ],
            at,
        });
    }
    for (figure, value) in [
        ("created", created.len()),
        ("withdrawn_citing_a_ruling", withdrawn),
        ("delivered", created.len() - withdrawn),
        ("misses", misses),
        ("repeats", repeats),
        ("answered_as_law", law),
        ("one_off_with_a_reason", reasoned),
        ("one_off_with_none", bare),
    ] {
        out.push(Series {
            name: ASK_WEEK_GAUGE.into(),
            value: value as f64,
            labels: vec![("figure".into(), figure.into())],
            at,
        });
    }
    out
}

/// Whether `text` names a `law-<slug>`, not merely a word ending in "law".
fn cites_a_ruling(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .any(|w| w.strip_prefix("law-").is_some_and(|slug| !slug.is_empty()))
}

/// The stored cases of the rulings in force, by whether the finder found each when last run;
/// `memories` is what the content store's `memories --json` printed.
pub fn ask_case_series(memories: &str, at: SystemTime) -> Result<Vec<Series>, String> {
    let book: std::collections::BTreeMap<String, serde_json::Value> =
        serde_json::from_str(memories).map_err(|e| format!("memories: not JSON: {e}"))?;
    let (mut found, mut missed) = (0, 0);
    for (key, value) in &book {
        let Some(slug) = key.strip_prefix(statute_check::ruling::PREFIX) else {
            continue;
        };
        let ruling = statute_check::ruling::Ruling::parse(value.as_str().unwrap_or_default())
            .map_err(|e| format!("{key}: {e}"))?;
        if !book.contains_key(slug) && ruling.at.is_none() {
            continue;
        }
        for case in &ruling.cases {
            *(if case.found { &mut found } else { &mut missed }) += 1;
        }
    }
    Ok([("found", found), ("missed", missed)]
        .map(|(result, n): (&str, u32)| Series {
            name: ASK_CASES_GAUGE.into(),
            value: f64::from(n),
            labels: vec![("result".into(), result.into())],
            at,
        })
        .into())
}

/// The replies of the seven days up to `at` that put a decision to him with no filed question.
pub fn chat_decision_series(run: &std::path::Path, at: SystemTime) -> Result<Series, String> {
    let since = at - std::time::Duration::from_secs(WEEK_S as u64);
    Ok(Series {
        name: ASK_WEEK_GAUGE.into(),
        value: statute_check::chat::count_since(run, since)? as f64,
        labels: vec![("figure".into(), "decisions_in_chat".into())],
        at,
    })
}

/// Holds the week's question gauges. A read that fails holds nothing, so its figures read as
/// missing rather than 0.
pub fn hold_ask_week<B: Backend>(
    store: &crate::control::store::Store<B>,
    memories: Result<String, String>,
    run: Result<String, String>,
    now: SystemTime,
) {
    match store.asks() {
        Ok(asks) => crate::slow::hold_gauges(ask_week_series(&asks, now)),
        Err(e) => eprintln!("spira-lc serve: question gauges: {e}"),
    }
    match memories.and_then(|m| ask_case_series(&m, now)) {
        Ok(series) => crate::slow::hold_gauges(series),
        Err(e) => eprintln!("spira-lc serve: case recall gauges: {e}"),
    }
    match run.and_then(|r| chat_decision_series(r.as_ref(), now)) {
        Ok(series) => crate::slow::hold_gauges(vec![series]),
        Err(e) => eprintln!("spira-lc serve: chat decision gauge: {e}"),
    }
}

/// The attempts not yet terminal, by state, every state named so a drained one reads 0; and the
/// stale events this process has refused, as a running total.
pub fn attempt_series(
    open: &[lifecycle::attempt::AttemptState],
    refused_total: u64,
    at: SystemTime,
) -> Vec<Series> {
    use lifecycle::attempt::AttemptState::{Cancelling, Reserved, Running, Started};
    let mut out: Vec<Series> = [Reserved, Started, Running, Cancelling]
        .into_iter()
        .map(|state| Series {
            name: ATTEMPTS_OPEN_GAUGE.into(),
            value: open.iter().filter(|s| **s == state).count() as f64,
            labels: vec![("state".into(), state.as_str().into())],
            at,
        })
        .collect();
    out.push(Series {
        name: ATTEMPT_STALE_REFUSED.into(),
        value: refused_total as f64,
        labels: Vec::new(),
        at,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tscfs5b)]
    #[test]
    fn a_duty_waiting_on_listed_items_shows_each_one_and_its_state() {
        use lifecycle::duty::{Condition, DutyRow};
        let waits = |when: &str, item: Option<&str>| {
            let c = Condition::parse(when, item).unwrap();
            DutyRow::open("du-1", "o", item.map(String::from), Some(c), 1, "t")
        };
        let state = |i: &str| if i == "sp-a" { "WORKING" } else { "LANDED" }.to_string();
        let ask = |a: &str| format!("{a}-state");
        assert_eq!(
            waited_on(&waits("items-landed=sp-a,sp-b", None), state, ask),
            "sp-a=WORKING,sp-b=LANDED"
        );
        assert_eq!(
            waited_on(&waits("ask-answered=sp-q", None), state, ask),
            "sp-q=sp-q-state"
        );
        assert_eq!(
            waited_on(&waits("fleet-idle", None), state, ask),
            "not tracked"
        );
    }

    // covers: UC-operator-channel-51
    #[test_id(tz8h2nf)]
    #[test]
    fn case_recall_counts_the_cases_of_rulings_in_force_and_an_unreadable_book_is_an_error() {
        let record =
            |found: bool| format!(r#"{{"answers":[],"cases":[{{"words":"w","found":{found}}}]}}"#);
        let book = serde_json::json!({
            "law-a": "A.", "ruling-law-a": record(true),
            "law-b": "B.", "ruling-law-b": record(false),
            "ruling-law-retired": record(false),
        });
        let got: Vec<f64> = ask_case_series(&book.to_string(), SystemTime::UNIX_EPOCH)
            .unwrap()
            .iter()
            .map(|s| s.value)
            .collect();
        assert_eq!(got, [1.0, 1.0]);
        assert!(ask_case_series("down", SystemTime::UNIX_EPOCH).is_err());
    }

    // covers: UC-operator-channel-51
    #[test_id(ty4c7pm)]
    #[test]
    fn the_questions_dashboard_queries_every_gauge_and_names_the_unmeasured_figure() {
        let board = include_str!("../../spira/metrics/grafana/dashboards/asks.json");
        for want in [
            ASK_WEEK_GAUGE,
            ASK_ONE_OFF_GAUGE,
            ASK_CASES_GAUGE,
            "not yet measured",
        ] {
            assert!(board.contains(want), "{want}");
        }
        assert!(
            board.contains(r#"spira_ask_week{figure!=\"decisions_in_chat\"}"#),
            "the chat figure is shown once"
        );
    }
    use state_store::{MemBackend, Rev, Write};
    use std::time::Duration;

    fn seeded(keys: &[(&str, usize)]) -> MemBackend {
        let b = MemBackend::new();
        let mut head = 0;
        for (k, len) in keys {
            let put = Write::Put {
                key: (*k).into(),
                value: vec![b'x'; *len],
                create_rev: Rev::new(head + 1, 0),
                prev: None,
            };
            head = b.commit(head, &[put]).unwrap();
        }
        b
    }

    #[test_id(t5v7g7c)]
    #[test]
    fn the_main_file_is_read_only_when_the_head_moved_or_a_checkpoint_ran() {
        let b = crate::control::store::counting::Counting {
            inner: seeded(&[("a/1", 3)]),
            ..Default::default()
        };
        let reads = || b.take().iter().filter(|c| c.0 == "file_bytes").count();
        let mut held = MainBytes::default();
        let first = held.get(&b, 0).unwrap();
        assert_eq!(reads(), 1);
        assert_eq!(
            held.get(&b, 0).unwrap(),
            first,
            "the last values are answered again"
        );
        assert_eq!(reads(), 0);
        held.get(&b, 1).unwrap();
        assert_eq!(reads(), 1, "a checkpoint moved the file");
        let put = Write::Put {
            key: "a/2".into(),
            value: vec![b'x'],
            create_rev: Rev::new(2, 0),
            prev: None,
        };
        b.commit(1, &[put]).unwrap();
        held.get(&b, 1).unwrap();
        assert_eq!(reads(), 1);
    }

    #[test_id(t93cmbd)]
    #[test]
    fn file_and_family_gauges_carry_their_names_and_the_family_label() {
        let dir = testkit::TempDir::new("store-gauges");
        let b = state_store_sqlite::SqliteBackend::open(
            &dir.path().join("control.db"),
            state_store_sqlite::Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..state_store_sqlite::Options::default()
            },
        )
        .unwrap();
        let mut head = 0;
        let bulk = vec![b'x'; 8_000];
        for i in 0..200 {
            let put = Write::Put {
                key: format!("k/{i}"),
                value: bulk.clone(),
                create_rev: Rev::new(head + 1, 0),
                prev: None,
            };
            head = b.commit(head, &[put]).unwrap();
        }
        let dels: Vec<_> = (0..200)
            .map(|i| Write::Delete {
                key: format!("k/{i}"),
                prev: Rev::new(i + 1, 0),
            })
            .collect();
        head = b.commit(head, &dels).unwrap();
        b.compact(head).unwrap();
        let series = file_series(&b, &mut MainBytes::default(), 0, SystemTime::now()).unwrap();
        let by = |name: &str| series.iter().filter(|s| s.name == name).collect::<Vec<_>>();
        assert!(by(FILE_BYTES_GAUGE)[0].value > 0.0);
        assert!(
            by(FREE_BYTES_GAUGE)[0].value > 0.0,
            "deleted rows leave free pages"
        );
        assert!(by(FREE_BYTES_GAUGE)[0].value <= by(FILE_BYTES_GAUGE)[0].value);
        assert!(
            by(FAMILY_BYTES_GAUGE)
                .iter()
                .any(|s| s.labels == [("family".to_string(), "main".to_string())]),
            "main is a family"
        );
        let sink =
            spira_otel::metrics::MetricsSink::new(None, "spira-lc", Duration::from_millis(1));
        let encoded = format!("{:?}", sink.encode_series(&series));
        for want in [
            FILE_BYTES_GAUGE,
            FREE_BYTES_GAUGE,
            FAMILY_BYTES_GAUGE,
            "family",
        ] {
            assert!(encoded.contains(want), "{want} missing from {encoded}");
        }
    }

    #[test_id(tk2f8c3)]
    #[test]
    fn the_dashboard_has_the_three_store_size_panels_and_queries_the_gauges_by_their_consts() {
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/bead-store.json"
        ))
        .unwrap();
        let panels = board["panels"].as_array().unwrap();
        let exprs = |title: &str| -> String {
            let p = panels
                .iter()
                .find(|p| p["title"] == title)
                .unwrap_or_else(|| panic!("no panel {title}"));
            p["targets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["expr"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let file = exprs("control store file: bytes and free bytes");
        assert!(file.contains(FILE_BYTES_GAUGE) && file.contains(FREE_BYTES_GAUGE));
        let share = exprs("control store free-page share");
        assert!(share.contains(FREE_BYTES_GAUGE) && share.contains(FILE_BYTES_GAUGE));
        assert!(exprs("control store day-file bytes by family").contains(FAMILY_BYTES_GAUGE));
    }

    #[test_id(tknfgnh)]
    #[test]
    fn the_dashboard_counts_every_lc_serve_child_and_breaks_the_request_ones_out_by_verb() {
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/bead-store.json"
        ))
        .unwrap();
        let panels = board["panels"].as_array().unwrap();
        let panel = panels
            .iter()
            .find(|p| p["title"] == "lc-serve child processes started")
            .expect("no child-process panel");
        let expr = |i: usize| panel["targets"][i]["expr"].as_str().unwrap().to_string();
        assert_eq!(
            expr(0),
            format!(
                "sum(sum_over_time({}[$__interval]))",
                crate::slow::CHILDREN_STARTED
            )
        );
        assert_eq!(
            expr(1),
            format!(
                "sum by (verb) (sum_over_time({}{{verb=~\"$verb\"}}[$__interval]))",
                crate::slow::CHILDREN
            )
        );
        let ids: std::collections::BTreeSet<_> =
            panels.iter().map(|p| p["id"].as_u64().unwrap()).collect();
        assert_eq!(ids.len(), panels.len(), "panel ids are unique");
    }

    #[test_id(tada2ds)]
    #[test]
    fn the_checkpointing_row_queries_each_metric_by_its_const_and_the_wal_panel_carries_its_lines()
    {
        use crate::slow::{
            GATE_WAIT_MAX_SECONDS, READS_ENDED, READS_ENDED_BY_RESET, READS_OVERRAN,
        };
        use state_store_sqlite::{
            WAL_FORCED_GIVEN_UP, WAL_FORCED_RESETS, WAL_RESETS_COMPLETED, WAL_RESETS_GIVEN_UP,
        };
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/bead-store.json"
        ))
        .unwrap();
        let panels = board["panels"].as_array().unwrap();
        let panel = |title: &str| {
            panels
                .iter()
                .find(|p| p["title"] == title)
                .unwrap_or_else(|| panic!("no panel {title}"))
        };
        let exprs = |title: &str| -> String {
            panel(title)["targets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["expr"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let resets = exprs("control store WAL resets per hour");
        for name in [
            WAL_RESETS_COMPLETED,
            WAL_RESETS_GIVEN_UP,
            WAL_FORCED_RESETS,
            WAL_FORCED_GIVEN_UP,
        ] {
            assert!(resets.contains(name), "{name} missing from {resets}");
        }
        let reads = exprs("control store reads ended at the limit by verb");
        assert!(
            reads.contains(READS_ENDED) && reads.contains(READS_OVERRAN),
            "{reads}"
        );
        assert!(
            exprs("control store reads ended by a WAL reset by verb (expected 0)")
                .contains(READS_ENDED_BY_RESET)
        );
        let gate = panel("control store longest gate wait by verb");
        assert!(exprs("control store longest gate wait by verb").contains(GATE_WAIT_MAX_SECONDS));
        assert!(
            exprs("reads ended or held at the gate: what the caller did next")
                .contains(crate::followups::READ_FOLLOWUPS)
        );
        let line = |p: &serde_json::Value| -> Vec<f64> {
            p["fieldConfig"]["defaults"]["thresholds"]["steps"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|s| s["value"].as_f64())
                .collect()
        };
        assert_eq!(line(gate), [0.1]);
        let wal = panel("control store WAL size");
        assert_eq!(line(wal), [8.0 * 1048576.0, 9.0 * 1048576.0]);
        assert!(exprs("control store WAL size").contains(state_store_sqlite::WAL_BYTES_GAUGE));
    }

    #[test_id(tq7m3kd)]
    #[test]
    fn the_call_time_and_wait_panels_query_their_consts_and_filter_on_verb() {
        use crate::slow::{CALL_SECONDS, CALL_WAIT_SECONDS};
        let board: serde_json::Value = serde_json::from_str(include_str!(
            "../../spira/metrics/grafana/dashboards/bead-store.json"
        ))
        .unwrap();
        for (title, name) in [
            ("control store call time by verb", CALL_SECONDS),
            (
                "control store longest wait before work by verb",
                CALL_WAIT_SECONDS,
            ),
        ] {
            let panel = board["panels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["title"] == title)
                .unwrap_or_else(|| panic!("no panel {title}"));
            for target in panel["targets"].as_array().unwrap() {
                let expr = target["expr"].as_str().unwrap();
                assert!(
                    expr.contains(&format!("{name}{{verb=~\"$verb\"}}")),
                    "{expr}"
                );
            }
        }
    }
}
