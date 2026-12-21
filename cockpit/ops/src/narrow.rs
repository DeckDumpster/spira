//! The repository figures, and the whole view narrowed to one repository, for the pane and Loom.

use crate::lcview::{holder_pid, view, Row, Snapshot, View, DAY_SECS};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// One bead that landed in the last week, as `ops-view ops_landed` answers it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Landing {
    pub repo: String,
    pub at: i64,
}

/// One repository's open items, each in one column, and its throughput. `None` was not read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RepoLine {
    /// Empty for the items no registered repository owns.
    pub repo: String,
    pub to_build: Option<usize>,
    pub building: Option<usize>,
    pub to_land: Option<usize>,
    pub on_you: Option<usize>,
    pub day: Option<usize>,
    pub week: Option<usize>,
}

/// One repository's name and its figures in the columns that were read.
pub type Figures<'a> = (&'a str, Vec<usize>);

/// The repository table as both surfaces draw it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RepoTable<'a> {
    pub heads: Vec<&'static str>,
    /// Something open or landed in the last day, or chosen.
    pub busy: Vec<Figures<'a>>,
    pub idle: Vec<Figures<'a>>,
    /// The open columns summed over every line; `None` when they were not read.
    pub totals: Option<Vec<(usize, &'static str)>>,
    /// One line for each source whose columns are left out.
    pub unread: Vec<&'static str>,
    /// A source still being built, so its columns are left out without having failed.
    pub quiet: Vec<String>,
}

const OPEN_HEADS: [&str; 4] = ["to build", "building", "to land", "on you"];
const DONE_HEADS: [&str; 2] = ["done 1d", "7d"];

pub fn repo_table<'a>(
    lines: &'a [RepoLine],
    chosen: Option<&str>,
    filling: Option<&str>,
) -> RepoTable<'a> {
    let open = |l: &RepoLine| Some([l.to_build?, l.building?, l.to_land?, l.on_you?]);
    let done = |l: &RepoLine| Some([l.day?, l.week?]);
    let open_read = lines.iter().all(|l| open(l).is_some());
    let done_read = lines.iter().all(|l| done(l).is_some());
    let mut t = RepoTable::default();
    if open_read {
        t.heads.extend(OPEN_HEADS);
        let sum = |i: usize| lines.iter().filter_map(open).map(|o| o[i]).sum();
        t.totals = Some((0..4).map(|i| (sum(i), OPEN_HEADS[i])).collect());
    } else {
        t.unread
            .push("to build, building, to land, on you not read: spira-lc list --live failed");
    }
    if done_read {
        t.heads.extend(DONE_HEADS);
    } else if let Some(how_far) = filling {
        t.quiet.push(format!("done 1d, 7d: {how_far}"));
    } else {
        t.unread
            .push("done 1d, 7d not read: spira-lc ops-view ops_landed failed");
    }
    for l in lines {
        let mut figures = Vec::new();
        figures.extend(open(l).filter(|_| open_read).into_iter().flatten());
        figures.extend(done(l).filter(|_| done_read).into_iter().flatten());
        // Open counts that were not read cannot show a repository to have nothing open.
        let busy = chosen == Some(l.repo.as_str())
            || !open_read
            || open(l).is_some_and(|o| o != [0; 4])
            || l.day.is_some_and(|d| d > 0);
        if busy {
            t.busy.push((&l.repo, figures));
        } else {
            t.idle.push((&l.repo, figures));
        }
    }
    t
}

/// The column an open item counts in; an ask hold wins, so none counts twice.
fn column(s: &Snapshot, r: &Row) -> Option<usize> {
    let open = !matches!(
        r.state.as_str(),
        "LANDED" | "DROPPED" | "SUPERSEDED" | "DONE"
    );
    if open && r.holds.iter().any(|h| h == "ask") {
        return Some(3);
    }
    let on_operator = matches!(r.state.as_str(), "READY" | "REWORK")
        && crate::blockers::blockers_of(s, r)
            .iter()
            .any(|b| crate::blockers::to_operator(s, b));
    if on_operator {
        return Some(3);
    }
    match r.state.as_str() {
        "READY" | "REWORK" => Some(0),
        "WORKING" => Some(1),
        "SUBMITTED" | "CERTIFIED" | "IN_DELIVERY" => Some(2),
        _ => None,
    }
}

/// A row per registered repository, and one for the rest only when it holds something.
pub fn repo_lines(s: &Snapshot) -> Vec<RepoLine> {
    if s.repos.is_empty() {
        return Vec::new();
    }
    let is_ask_bead = |id: &str| {
        !s.ask_label.is_empty()
            && s.meta
                .get(id)
                .is_some_and(|m| m.labels.contains(&s.ask_label))
    };
    let other = s.repos.len();
    let at = |repo: &str| s.repos.iter().position(|r| r == repo).unwrap_or(other);
    let mut open = vec![[0usize; 4]; other + 1];
    for r in s.rows.iter().filter(|r| !is_ask_bead(&r.id)) {
        if let Some(c) = column(s, r) {
            open[at(&r.repo)][c] += 1;
        }
    }
    let mut landed = vec![[0usize; 2]; other + 1];
    for l in s.landings.iter().flatten() {
        let age = s.now - l.at;
        if age < 7 * DAY_SECS as i64 {
            landed[at(&l.repo)][1] += 1;
            landed[at(&l.repo)][0] += usize::from(age < DAY_SECS as i64);
        }
    }
    let line = |i: usize, repo: &str| {
        let count = |c: usize| (!s.rows_unread).then_some(open[i][c]);
        RepoLine {
            repo: repo.into(),
            to_build: count(0),
            building: count(1),
            to_land: count(2),
            on_you: count(3),
            day: s.landings.as_ref().map(|_| landed[i][0]),
            week: s.landings.as_ref().map(|_| landed[i][1]),
        }
    };
    let mut out: Vec<RepoLine> = s
        .repos
        .iter()
        .enumerate()
        .map(|(i, r)| line(i, r))
        .collect();
    if open[other] != [0; 4] || landed[other] != [0; 2] {
        out.push(line(other, ""));
    }
    out
}

/// The repository of bead `id`: its row's, else its `repo:` label's; empty when neither names one.
fn repo_of<'a>(s: &'a Snapshot, id: &str) -> &'a str {
    s.rows
        .iter()
        .find(|r| r.id == id)
        .map(|r| r.repo.as_str())
        .filter(|r| !r.is_empty())
        .or_else(|| {
            s.meta
                .get(id)?
                .labels
                .iter()
                .find_map(|l| l.strip_prefix("repo:"))
        })
        .unwrap_or_default()
}

/// Whether `subject`, a bead id or a repository's name, belongs to a repository other than `repo`.
pub fn elsewhere(s: &Snapshot, repo: &str, subject: &str) -> bool {
    let owner = if s.repos.iter().any(|r| r == subject) {
        subject
    } else {
        repo_of(s, subject)
    };
    !owner.is_empty() && owner != repo
}

/// `s` without what belongs to another repository; what names none stays.
fn only(s: &Snapshot, repo: &str) -> Snapshot {
    let theirs = |r: &str| !r.is_empty() && r != repo;
    let their_batches: Vec<&str> = s
        .batches
        .iter()
        .filter(|b| theirs(&b.repo))
        .map(|b| b.id.as_str())
        .collect();
    let their_batch = |name: &str| {
        !name.is_empty()
            && their_batches
                .iter()
                .any(|b| *b == name || b.ends_with(&format!("/{name}")))
    };
    let mut n = s.clone();
    n.rows
        .retain(|r| r.repo == repo || (r.repo.is_empty() && s.on_base.contains_key(&r.id)));
    let kept: HashSet<&str> = n.rows.iter().map(|r| r.id.as_str()).collect();
    n.dwell.retain(|d| kept.contains(d.bead_id.as_str()));
    n.batches.retain(|b| !theirs(&b.repo));
    n.asks.retain(|a| !theirs(repo_of(s, &a.work_bead)));
    if let Some(live) = n.live.as_mut() {
        live.retain(|d| {
            s.rows
                .iter()
                .find(|r| r.holder.as_deref().and_then(holder_pid) == Some(d.pid))
                .is_none_or(|r| !theirs(&r.repo))
        });
    }
    n.epics.retain(|e| !theirs(&e.repo));
    if let Some(stuck) = n.batcher_stuck.as_mut() {
        stuck.retain(|b| !theirs(&b.repo));
    }
    n.vm_runs
        .retain(|v| !their_batch(&v.run) && !v.cmd.iter().any(|a| their_batch(a)));
    n.menders.retain(|m| !their_batch(&m.batch_id));
    if n.progress.as_ref().is_some_and(|p| their_batch(&p.round)) {
        n.progress = None;
    }
    n.inflight.rows.retain(|row| {
        row.split('|')
            .nth(1)
            .is_none_or(|subject| !elsewhere(s, repo, subject))
    });
    n
}

/// The view of the whole, or of `repo` alone. The repository figures and the builder capacity are
/// the whole's either way.
pub fn view_of(s: &Snapshot, repo: Option<&str>) -> View {
    let whole = view(s);
    let Some(repo) = repo else {
        return whole;
    };
    let mut v = view(&only(s, repo));
    v.narrowed = Some(repo.to_string());
    v.working = whole.working;
    v.directed = whole.directed;
    let day = whole
        .repos
        .iter()
        .find(|l| l.repo == repo)
        .map_or_else(|| s.landings.as_ref().map(|_| 0), |l| l.day);
    v.repos = whole.repos;
    v.landed_total = day;
    if let Some((_, n)) = v.flow.iter_mut().find(|(k, _)| k == "LANDED/24h") {
        *n = day;
    }
    if let Some(st) = v.machine.iter_mut().find(|st| st.name == "LANDED") {
        st.count = day.unwrap_or(0);
        st.unknown = day.is_none();
    }
    v
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::lcview::{AskRow, BatchRow, LiveDwarf, StuckBatcher};

    const NOW: i64 = 1_000_000;

    fn row(id: &str, repo: &str, state: &str, holds: &[&str]) -> Row {
        Row {
            id: id.into(),
            repo: repo.into(),
            state: state.into(),
            holds: holds.iter().map(|h| h.to_string()).collect(),
            holder: (state == "WORKING").then(|| format!("dwarf-{id}@{}.1", id.len())),
            ..Default::default()
        }
    }

    fn ask(id: &str, work_bead: &str) -> AskRow {
        AskRow {
            id: id.into(),
            work_bead: work_bead.into(),
            title: format!("question {id}"),
            ..Default::default()
        }
    }

    pub(crate) fn two_repos() -> Snapshot {
        let landed = |repo: &str, ago: i64| Landing {
            repo: repo.into(),
            at: NOW - ago,
        };
        Snapshot {
            now: NOW,
            repos: vec!["alpha".into(), "beta".into(), "idle".into()],
            ceiling: 4,
            live: Some(vec![LiveDwarf {
                pid: 7,
                unit: "dwarf-b".into(),
                ..Default::default()
            }]),
            rows: vec![
                row("sp-a1", "alpha", "READY", &[]),
                row("sp-a2", "alpha", "REWORK", &["wait"]),
                row("sp-a3", "alpha", "CERTIFIED", &[]),
                row("sp-a4", "alpha", "READY", &["ask"]),
                row("sp-beta", "beta", "WORKING", &[]),
                row("sp-b2", "beta", "SUBMITTED", &["ask"]),
            ],
            landings: Some(vec![
                landed("alpha", 60),
                landed("alpha", 2 * DAY_SECS as i64),
                landed("alpha", 8 * DAY_SECS as i64),
                landed("beta", 90),
            ]),
            asks: vec![
                ask("sp-q1", "sp-a4"),
                ask("sp-q2", "sp-b2"),
                ask("sp-q3", ""),
            ],
            batches: vec![BatchRow {
                id: "beta/1".into(),
                repo: "beta".into(),
                state: "OPEN".into(),
                opened_at: NOW - 60,
                ..Default::default()
            }],
            batcher_stuck: Some(vec![StuckBatcher {
                repo: "beta".into(),
                why: "no base".into(),
            }]),
            ..Default::default()
        }
    }

    fn figures(l: &RepoLine) -> (String, [Option<usize>; 6]) {
        (
            l.repo.clone(),
            [l.to_build, l.building, l.to_land, l.on_you, l.day, l.week],
        )
    }

    // covers: UC-cockpit-observability-54
    #[test_id(txq2f4u)]
    #[test]
    fn every_registered_repository_has_a_row_and_each_open_item_counts_once() {
        let n = |a: [usize; 6]| a.map(Some);
        assert_eq!(
            view(&two_repos())
                .repos
                .iter()
                .map(figures)
                .collect::<Vec<_>>(),
            [
                ("alpha".to_string(), n([2, 0, 1, 1, 1, 2])),
                ("beta".to_string(), n([0, 1, 0, 1, 1, 1])),
                ("idle".to_string(), n([0; 6])),
            ]
        );
        let mut s = two_repos();
        s.rows.push(row("sp-x", "", "READY", &[]));
        assert_eq!(
            view(&s).repos.last().map(figures),
            Some((String::new(), n([1, 0, 0, 0, 0, 0])))
        );
    }

    // covers: UC-cockpit-observability-54
    #[test_id(tq2j1a0)]
    #[test]
    fn a_figure_that_was_not_read_is_left_out_and_its_source_named_never_zero() {
        let mut s = two_repos();
        s.rows_unread = true;
        s.landings = None;
        let lines = view_of(&s, Some("alpha")).repos;
        for l in &lines {
            assert_eq!(figures(l).1, [None; 6], "{}", l.repo);
        }
        let t = repo_table(&lines, None, None);
        assert_eq!((t.heads.len(), t.totals, t.unread.len()), (0, None, 2));
        assert!(t.idle.is_empty(), "unread is not nothing open");
        assert!(t.busy.iter().all(|(_, f)| f.is_empty()));
        s.rows_unread = false;
        let lines = view(&s).repos;
        let t = repo_table(&lines, None, None);
        assert_eq!(t.heads, OPEN_HEADS);
        assert_eq!(
            t.unread,
            ["done 1d, 7d not read: spira-lc ops-view ops_landed failed"]
        );
    }

    #[test_id(t3o75bp)]
    #[test]
    fn done_columns_of_a_list_still_filling_are_one_quiet_line_not_an_unread_source() {
        let s = two_repos();
        let mut lines = view(&s).repos;
        for l in &mut lines {
            (l.day, l.week) = (None, None);
        }
        let t = repo_table(
            &lines,
            None,
            Some("the landed list is filling: read 5 of 9"),
        );
        assert!(t.unread.is_empty(), "{:?}", t.unread);
        assert_eq!(
            t.quiet,
            ["done 1d, 7d: the landed list is filling: read 5 of 9"]
        );
        assert_eq!(t.heads, OPEN_HEADS);
        let t = repo_table(&lines, None, None);
        assert_eq!((t.unread.len(), t.quiet.len()), (1, 0));
    }

    // covers: UC-cockpit-observability-54
    #[test_id(tt7w2qe)]
    #[test]
    fn a_repository_with_nothing_open_or_landed_today_is_set_apart_and_the_totals_cover_all() {
        let lines = view(&two_repos()).repos;
        let names = |f: &[Figures]| f.iter().map(|(r, _)| r.to_string()).collect::<Vec<_>>();
        let t = repo_table(&lines, None, None);
        assert_eq!(names(&t.busy), ["alpha", "beta"]);
        assert_eq!(names(&t.idle), ["idle"]);
        assert_eq!(
            t.totals
                .map(|t| t.iter().map(|(n, _)| *n).collect::<Vec<_>>()),
            Some(vec![2, 1, 1, 2])
        );
        let chosen = repo_table(&lines, Some("idle"), None);
        assert!(chosen.idle.is_empty());
    }

    // covers: UC-cockpit-observability-54
    #[test_id(tsordec)]
    #[test]
    fn a_narrowed_view_drops_the_other_repository_and_keeps_what_names_none() {
        let s = two_repos();
        let v = view_of(&s, Some("alpha"));
        assert_eq!(
            v.decide.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            ["sp-q1", "sp-q3"]
        );
        assert!(v.batcher_stuck.is_empty() && v.rounds.is_empty());
        assert!(v.now_items.is_empty(), "beta's builder is not alpha's");
        assert_eq!((v.working, v.ceiling), (1, 4), "capacity is the whole's");
        assert_eq!(v.landed_total, Some(1));
        let b = view_of(&s, Some("beta"));
        assert_eq!((b.now_items.len(), b.rounds.len()), (1, 1));
        assert_eq!(b.batcher_stuck.len(), 1);
        assert_eq!(view_of(&s, None).decide.len(), 3);
    }

    #[test_id(tisbdnd)]
    #[test]
    fn an_item_blocked_by_a_question_to_the_operator_counts_on_you_and_not_to_build() {
        let mut s = Snapshot {
            repos: vec!["spira".into()],
            ..Default::default()
        };
        let mut r = |id: &str, b: &str| {
            s.rows.push(Row {
                id: id.into(),
                state: "READY".into(),
                repo: "spira".into(),
                blocker: Some(b.into()),
                ..Default::default()
            })
        };
        r("sp-x", "sp-qop");
        r("sp-y", "sp-qcon");
        for (id, class) in [("sp-qop", "design"), ("sp-qcon", "")] {
            s.asks.push(AskRow {
                id: id.into(),
                class: class.into(),
                ..Default::default()
            });
        }
        let l = &repo_lines(&s)[0];
        assert_eq!((l.to_build, l.on_you), (Some(1), Some(1)));
    }
}
