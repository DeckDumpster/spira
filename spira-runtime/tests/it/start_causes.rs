//! A start runs a row only because one of its own causes delivered something. The whole task
//! table is started with the real file and topic sources, over a broker that retains nothing,
//! with no store change, no unit end and no declared file made.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use runtime::changes::ScriptedChanges;
use runtime::ports::VirtualClock;
use runtime::sources::{Source, Sources};
use runtime::{Engine, Executor, MemJournal, NullMarker, NullSink, StoreChanged};
use spira_runtime::settings::{fixture, Settings};
use spira_runtime::sources::files::FileChanges;
use spira_runtime::sources::topic::TopicSource;
use spira_runtime::{declare_tasks, open_engine, tasks};
use tokio::sync::mpsc;

use crate::topic_wakes::{next, Link, Scripted};

const START_MS: u64 = 1_794_294_300_000;

fn started(clock: &VirtualClock, s: &Settings) -> Engine {
    let changes = Arc::new(ScriptedChanges::default());
    changes.set(1);
    let mut engine = open_engine(
        s,
        MemJournal::new(),
        Arc::new(clock.clone()),
        Arc::new(NullMarker),
        Arc::new(NullSink),
        vec![],
        std::time::Duration::from_secs(10),
    )
    .unwrap()
    .with_sweep(3_600_000 * 24, changes);
    declare_tasks(&mut engine);
    engine
}

/// What the file and topic sources say as they start.
async fn hear_the_sources(engine: &mut Engine, s: &Settings) {
    let (tx, mut rx) = mpsc::channel(16);
    let files = Box::new(FileChanges {
        declared: tasks::watched_files(s),
        content_only: vec![],
    });
    let files = tokio::spawn(files.run(tx));
    let start = next(&mut rx).await;
    engine.submit(&start.id, &start.stream, start.kind).unwrap();
    files.abort();

    let (tx, mut rx) = mpsc::channel(16);
    let mut sources = Sources::default();
    sources
        .register(Box::new(TopicSource {
            filters: s.topics.clone(),
            broker: Some(Box::new(Link(Scripted::default(), None))),
        }))
        .unwrap();
    sources.start(tx);
    let up = next(&mut rx).await;
    engine.submit(&up.id, &up.stream, up.kind).unwrap();
    engine.run_until_idle().unwrap();
}

/// How often each row has run.
fn runs(engine: &Engine) -> BTreeMap<String, u64> {
    engine
        .status()
        .tasks
        .into_iter()
        .map(|t| (t.name, t.runs_by_wake.values().sum()))
        .collect()
}

struct Table {
    /// Rows with no file, period or backstop: topic, store, unit or forge causes alone.
    heard_only: BTreeSet<&'static str>,
    with_files: BTreeSet<&'static str>,
    /// Rows with a period and no file, by period.
    periods: BTreeMap<&'static str, u64>,
}

fn table(s: &Settings) -> Table {
    let mut table = Table {
        heard_only: BTreeSet::new(),
        with_files: BTreeSet::new(),
        periods: BTreeMap::new(),
    };
    for t in tasks::all() {
        let wake = spira_runtime::wake(t, s);
        if !wake.files.is_empty() {
            table.with_files.insert(t.name);
        } else if let Some(period) = wake.period_ms {
            table.periods.insert(t.name, period);
        } else if wake.backstop_ms.is_none() {
            table.heard_only.insert(t.name);
        }
    }
    table
}

#[test_id(tralkhh)]
#[tokio::test]
async fn a_start_runs_only_the_rows_a_cause_delivered_to_and_a_period_row_when_its_period_falls_due(
) {
    let s = fixture();
    let table = table(&s);
    assert!(
        table.heard_only.len() > 3 && table.periods.len() > 3 && table.with_files.len() > 20,
        "the table has rows of each kind to tell apart"
    );
    assert!(
        ["brain-dirty", "persona.ops"]
            .iter()
            .all(|r| table.with_files.contains(r)),
        "a row reading the wiki checkout and one reading a rune"
    );
    let clock = VirtualClock::new(START_MS);
    let mut engine = started(&clock, &s);
    hear_the_sources(&mut engine, &s).await;
    let shortest = *table.periods.values().min().unwrap();
    clock.advance_to(START_MS + shortest - 1);
    engine.run_until_idle().unwrap();

    let at_start = runs(&engine);
    for row in &table.heard_only {
        assert_eq!(at_start[*row], 0, "{row} had nothing delivered to it");
    }
    for row in table.periods.keys() {
        assert_eq!(at_start[*row], 0, "{row} waits for its period");
    }
    // The topic feed saying its link is up is itself a delivery, to the feed's own row.
    for row in &table.with_files {
        let delivered = if *row == "topic-feed" { 2 } else { 1 };
        assert_eq!(
            at_start[*row], delivered,
            "{row} is delivered its files once"
        );
    }

    let mut by_period: BTreeMap<u64, Vec<&str>> = BTreeMap::new();
    for (row, period) in table.periods {
        by_period.entry(period).or_default().push(row);
    }
    for (period, rows) in by_period {
        clock.advance_to(START_MS + period - 1);
        engine.run_until_idle().unwrap();
        for row in &rows {
            assert_eq!(runs(&engine)[*row], 0, "{row} before its period");
        }
        clock.advance_to(START_MS + period);
        engine.run_until_idle().unwrap();
        for row in &rows {
            assert_eq!(runs(&engine)[*row], 1, "{row} as its period falls due");
        }
    }
}

#[test_id(tn1fl55)]
#[test]
fn the_store_views_first_load_runs_each_row_that_reads_the_store_and_no_other_row() {
    let s = fixture();
    let clock = VirtualClock::new(START_MS);
    let mut engine = started(&clock, &s);
    let loaded = StoreChanged {
        rev: 1,
        reload: true,
        ..Default::default()
    }
    .submit();
    engine
        .submit(&loaded.id, &loaded.stream, loaded.kind)
        .unwrap();
    engine.run_until_idle().unwrap();

    let reads: BTreeSet<&str> = tasks::all()
        .filter(|t| !spira_runtime::wake(t, &s).reads.is_empty())
        .map(|t| t.name)
        .collect();
    assert!(reads.contains("claim-count") && reads.len() < tasks::all().count());
    for (row, n) in runs(&engine) {
        assert_eq!(n, u64::from(reads.contains(row.as_str())), "{row}");
    }
}
