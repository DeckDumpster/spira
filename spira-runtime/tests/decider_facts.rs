//! Every decider the scheduler's generated table registers can settle the facts it declares from
//! its own carry once the carry has been kept as the decider's rows and joined back, and none of
//! the store reads it declares is one the store refuses to `spira-runtime`. No decider is named
//! here: the walk is the table's.

use std::sync::Arc;

use decider::{Arg, Ask, Facts};
use runtime::event::{Registration, RowCodec};
use runtime::facts::FactSource;
use runtime::taskrig::TaskRig;
use spira_runtime::{groups, Effects, Settings};

use spira_test_id::test_id;

#[path = "support/settings.rs"]
mod settings;

/// Answers every read with no rows, so a turn runs on the facts it declared being empty.
struct Empty;

impl FactSource for Empty {
    fn fetch(&self, _: &str, _: &[Ask]) -> Result<Facts, String> {
        Ok(Facts::default())
    }
}

/// A task with no carry rows.
struct Nothing;

impl runtime::event::Handler for Nothing {
    fn interests(&self) -> &[runtime::event::EventKindTag] {
        &[]
    }

    fn handle(
        &self,
        _: &runtime::event::Ctx,
        _: &runtime::event::Projection,
        _: &runtime::event::Event,
    ) -> Vec<runtime::event::Command> {
        vec![]
    }
}

/// A decider the walk reached, and the carries it was judged against.
struct Walked {
    task: &'static str,
    asks: Vec<Ask>,
    kept: Vec<(&'static str, String)>,
}

fn through_rows(codec: &RowCodec, body: &str) -> String {
    (codec.join)(&(codec.split)(body))
}

/// The reads the store refuses to `spira-runtime` among `asks` settled against `own`, and why
/// `asks` cannot be settled when they cannot.
fn judged(task: &str, label: &str, asks: &[Ask], own: &str) -> Vec<String> {
    let settled = match runtime::facts::settle(asks, Some(own), |_| None) {
        Ok(s) => s,
        Err(why) => return vec![format!("{task}: from {label}: {why}")],
    };
    settled
        .fetch
        .iter()
        .filter_map(|ask| {
            let Ask::Read { fact, argv } = ask else {
                return None;
            };
            let words: Vec<&str> = argv
                .iter()
                .map(|a| match a {
                    Arg::Text(t) => t.as_str(),
                    Arg::Ids(_) | Arg::Carried { .. } => "sp-x",
                })
                .collect();
            spira_store::lc_call::reads_whole_history(&words).then(|| {
                format!("{task}: read {fact} ({}) is refused to spira-runtime: it reads every bead ever filed", words.join(" "))
            })
        })
        .collect()
}

/// What `reg` is judged on: its default carry and the carry its first turn left, each through its rows.
fn walk(
    task: &'static str,
    stream: &'static str,
    tick: runtime::event::EventKind,
    reg: Registration,
) -> Option<(Walked, Vec<String>)> {
    let (codec, default) = (reg.rows?, reg.default_carry?);
    let asks = reg.facts.clone();
    let mut found = vec![];
    let mut kept = vec![];
    match default() {
        Ok(body) => kept.push(("the default carry", through_rows(&codec, &body))),
        Err(why) => found.push(format!(
            "{task}: its default carry does not serialise: {why}"
        )),
    }
    if reg.refused.is_none() {
        let mut rig = TaskRig::new(1, reg)
            .expect("the row boots")
            .with_facts(Arc::new(Empty));
        rig.tick(stream, tick).expect("the tick runs");
        let turn = rig
            .journaled()
            .into_iter()
            .rev()
            .find(|e| e.stream.0 == codec.stream && e.kind.tag == codec.tag);
        if let Some(e) = turn {
            kept.push(("the carry a turn left", through_rows(&codec, &e.kind.body)));
        }
    }
    for (label, own) in &kept {
        found.extend(judged(task, label, &asks, own));
    }
    found.sort();
    found.dedup();
    Some((Walked { task, asks, kept }, found))
}

/// Walks each decider row; one that cannot be judged is reported by name.
fn walk_all(
    rows: impl Iterator<
        Item = (
            &'static str,
            &'static str,
            runtime::event::EventKind,
            Registration,
        ),
    >,
) -> (Vec<Walked>, Vec<String>) {
    let (mut walked, mut found) = (vec![], vec![]);
    for (task, stream, tick, reg) in rows {
        match walk(task, stream, tick, reg) {
            Some((w, f)) => {
                walked.push(w);
                found.extend(f);
            }
            None => found.push(format!(
                "{task}: it registers no rows or no default carry, so its carry cannot be judged"
            )),
        }
    }
    (walked, found)
}

/// What is wrong with a walk that reached `walked` deciders of a table that has `table`.
fn short(walked: usize, table: usize) -> Option<String> {
    (walked == 0 || walked < table)
        .then(|| format!("the walk reached {walked} deciders of the {table} the table registers"))
}

#[test_id(tl5m026)]
#[test]
fn every_decider_in_the_table_settles_its_facts_from_its_own_rows_and_reads_nothing_the_store_refuses(
) {
    let _env = testkit::env_read();
    let run = testkit::TempDir::new("decider-facts-run");
    let settings: Settings = settings::settings_at(&run.path().join("none.sock"), run.path());
    let table: Vec<&str> = groups::DeciderRows::<Settings, Effects>::TASKS
        .iter()
        .map(|t| t.name)
        .collect();
    let rows = groups::all()
        .filter(|r| table.contains(&r.name))
        .map(|row| {
            let (_, stream, tick) = (row.boot)();
            (row.name, stream, tick, (row.build)(&settings))
        });
    let (walked, mut found) = walk_all(rows);
    found.extend(short(walked.len(), table.len()));
    assert_eq!(
        found,
        Vec::<String>::new(),
        "{} deciders walked; each line names the decider and the read",
        walked.len()
    );
    assert!(
        walked.iter().any(|w| w.kept.len() == 2 && !w.asks.is_empty()),
        "no decider with declared facts left a carry on its first turn, so the turn's carry was never judged"
    );
}

#[test_id(tzt0yf6)]
#[test]
fn the_check_names_a_planted_carry_that_does_not_settle_a_whole_history_read_and_a_short_walk() {
    let _env = testkit::env_read();
    let reads = |argv: &[&str]| {
        vec![Ask::read(
            "planted",
            argv.iter()
                .map(|a| match a.strip_prefix('/') {
                    Some(_) => Arg::carried(a, "0"),
                    None => Arg::text(a),
                })
                .collect(),
        )]
    };
    let unsettled = judged(
        "p",
        "a carry",
        &reads(&["list", "/ids"]), // not a path: a JSON pointer into the carry
        r#"{"ids":["a"]}"#,
    );
    assert_eq!(unsettled.len(), 1, "{unsettled:?}");
    assert!(unsettled[0].starts_with("p: from a carry: planted: /ids of the carry"));
    let whole = judged(
        "p",
        "a carry",
        &reads(&["content", "list", "--all", "--limit", "0"]),
        "{}",
    );
    assert_eq!(whole.len(), 1, "{whole:?}");
    assert!(whole[0].starts_with("p: read planted (content list --all --limit 0)"));
    let bounded = judged(
        "p",
        "a carry",
        &reads(&[
            "content", "list", "--all", "--limit", "0", "--parent", "sp-1",
        ]),
        "{}",
    );
    assert_eq!(bounded, Vec::<String>::new());
    let (walked, found) = walk_all(
        [(
            "bare",
            "bare.stream",
            runtime::event::EventKind::new("bare.tick", ""),
            Registration::new("bare", Nothing),
        )]
        .into_iter(),
    );
    assert!(walked.is_empty());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("bare: it registers no rows"));
    assert!(short(0, 0).is_some() && short(3, 4).is_some() && short(4, 4).is_none());
}
