use super::*;

const NOW_MS: u64 = 5_000_000;
const WINDOW: u64 = 86_400;

fn turn(carried: &Carry, event: &Event) -> Decision<Carry> {
    Decide.decide(&Input {
        event,
        now_ms: NOW_MS,
        facts: Ok(&decider::Facts::default()),
        delivered: &[],
        carried,
        config: &Config {
            cadence_ms: 1_200_000,
            window_secs: WINDOW,
        },
    })
}

fn answer(name: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: String::new(),
        },
        outcome,
    }
}

fn src(rel: &str, size: u64, mtime: u64) -> Source {
    Source {
        rel: rel.into(),
        size,
        mtime,
    }
}

fn row(bytes: u64, mtime: u64, body_exists: bool) -> IndexRow {
    IndexRow {
        bytes,
        mtime,
        body_exists,
    }
}

fn snap(sources: Vec<Source>, index: &[(&str, IndexRow)]) -> Snapshot {
    Snapshot {
        sources,
        index: index
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        projects_dir_exists: true,
        ..Snapshot::default()
    }
}

fn observed(carry: &Carry, s: &Snapshot) -> Decision<Carry> {
    turn(
        carry,
        &answer(
            OBSERVE,
            Outcome::Succeeded(serde_json::to_string(s).unwrap()),
        ),
    )
}

fn store_of(rel: &str) -> Store {
    Store {
        rel: rel.into(),
        size: 1,
        mtime: 1,
    }
}

fn storing(rels: &[(&str, Phase)], queue: &[Store]) -> Carry {
    Carry {
        rels: rels.iter().map(|(r, p)| (r.to_string(), *p)).collect(),
        queue: queue.to_vec(),
        ..Carry::default()
    }
}

fn requests(d: &Decision<Carry>) -> Vec<(&str, &str, u64)> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some((r.name.as_str(), r.key.as_str(), r.deadline_ms)),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.0).collect()
}

fn nothing(carry: &Carry) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: carry.clone(),
        next_wake_ms: None,
    }
}

#[test_id(triuh77)]
#[test]
fn a_wake_asks_for_the_observe_as_a_probe_with_its_sixty_second_deadline() {
    let d = turn(&Carry::default(), &Event::Woke);
    assert_eq!(
        d.effects,
        [Effect::Probe(Request {
            name: OBSERVE.into(),
            key: OBSERVE.into(),
            input: String::new(),
            deadline_ms: 60_000,
        })]
    );
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tk0vtep)]
#[test]
fn a_transcript_with_no_row_a_moved_size_or_mtime_or_no_body_is_stored_and_a_current_one_is_not() {
    for (source, indexed) in [
        (src("a", 5, 9), None),
        (src("a", 5, 9), Some(row(4, 9, true))),
        (src("a", 5, 9), Some(row(5, 8, true))),
        (src("a", 5, 9), Some(row(5, 9, false))),
    ] {
        let index: Vec<(&str, IndexRow)> = indexed.into_iter().map(|r| ("a", r)).collect();
        let d = observed(&Carry::default(), &snap(vec![source], &index));
        assert_eq!(
            requests(&d),
            [(STORE, "archive/a/5/9", 300_000)],
            "{index:?}"
        );
        assert_eq!(d.carry.rels["a"], Phase::Storing);
    }
    let d = observed(
        &Carry::default(),
        &snap(vec![src("a", 5, 9)], &[("a", row(5, 9, true))]),
    );
    assert_eq!((d.effects, d.carry), (vec![], Carry::default()));
}

#[test_id(tmhmmpe)]
#[test]
fn a_store_carries_the_transcript_at_the_size_and_mtime_the_observe_saw() {
    let d = observed(&Carry::default(), &snap(vec![src("a/b.jsonl", 7, 11)], &[]));
    let Effect::Request(r) = &d.effects[0] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        serde_json::from_str::<Store>(&r.input).unwrap(),
        Store {
            rel: "a/b.jsonl".into(),
            size: 7,
            mtime: 11
        }
    );
}

#[test_id(txu868u)]
#[test]
fn a_pass_stores_one_at_a_time_in_order_names_at_most_the_pass_max_and_says_more_remain() {
    let sources: Vec<Source> = (0..PASS_MAX + 5)
        .map(|i| src(&format!("t{i:03}"), 1, 1))
        .collect();
    let d = observed(&Carry::default(), &snap(sources, &[]));
    assert_eq!(requests(&d), [(STORE, "archive/t000/1/1", 300_000)]);
    assert_eq!(d.carry.queue.len(), PASS_MAX - 1);
    assert_eq!(d.carry.queue.last().unwrap().rel, "t001");
    assert!(d.carry.more);
    let all = observed(&Carry::default(), &snap(vec![src("a", 1, 1)], &[]));
    assert!(!all.carry.more);
}

#[test_id(tpgwanq)]
#[test]
fn a_pass_stops_naming_transcripts_where_the_carry_would_outgrow_its_byte_bound() {
    let long = "x".repeat(4_000);
    let sources: Vec<Source> = (0..20).map(|i| src(&format!("{long}{i}"), 1, 1)).collect();
    let d = observed(&Carry::default(), &snap(sources, &[]));
    let named = d.carry.queue.len() + 1;
    assert!(
        named < 20 && named * 4_080 <= PASS_CARRY_BYTES + 4_080,
        "{named}"
    );
    assert!(d.carry.more);
}

#[test_id(tgo55r2)]
#[test]
fn a_missing_default_projects_directory_clears_the_pass_and_keeps_the_index_and_a_configured_one_decides_nothing(
) {
    let mut s = snap(vec![src("a", 1, 1)], &[]);
    s.projects_dir_exists = false;
    let carry = Carry {
        index: Index::Stale,
        ..storing(&[("x", Phase::Stored)], &[store_of("q")])
    };
    let d = observed(&carry, &s);
    assert_eq!(
        d,
        Decision {
            effects: vec![],
            carry: Carry {
                index: Index::Stale,
                ..Carry::default()
            },
            next_wake_ms: None,
        }
    );
    s.projects_dir_configured = true;
    assert_eq!(observed(&carry, &s), nothing(&carry));
}

#[test_id(ti54irp)]
#[test]
fn rows_left_unindexed_with_nothing_to_store_ask_for_the_index_and_mark_it_stale() {
    let mut s = snap(vec![src("a", 1, 1)], &[("a", row(1, 1, true))]);
    s.unindexed = true;
    let d = observed(&Carry::default(), &s);
    assert_eq!(requests(&d), [(INDEX, "archive/index", 60_000)]);
    assert_eq!(d.carry.index, Index::Stale);
    s.sources.push(src("b", 1, 1));
    let busy = observed(&Carry::default(), &s);
    assert_eq!(names(&busy), [STORE], "the index waits for the stores");
    assert_eq!(busy.carry.index, Index::Current);
}

#[test_id(tntxret)]
#[test]
fn each_finished_store_asks_the_next_and_the_last_asks_for_the_index() {
    let carry = storing(&[("a", Phase::Storing)], &[store_of("b")]);
    let d = turn(&carry, &answer(STORE, Outcome::Succeeded("a".into())));
    assert_eq!(requests(&d), [(STORE, "archive/b/1/1", 300_000)]);
    assert_eq!(
        (d.carry.rels["a"], d.carry.rels["b"], d.carry.index),
        (Phase::Stored, Phase::Storing, Index::Stale)
    );
    let last = turn(&d.carry, &answer(STORE, Outcome::Succeeded("b\n".into())));
    assert_eq!(requests(&last), [(INDEX, "archive/index", 60_000)]);
    assert_eq!(last.carry.rels["b"], Phase::Stored);
}

#[test_id(tvw5nn0)]
#[test]
fn a_failed_store_goes_back_to_changed_without_marking_the_index_stale() {
    let carry = storing(&[("a", Phase::Storing)], &[]);
    let d = turn(
        &carry,
        &answer(STORE, Outcome::Failed("a: cannot read".into())),
    );
    assert_eq!(
        (d.carry.rels["a"], d.carry.index),
        (Phase::Changed, Index::Current)
    );
    assert!(d.effects.is_empty());
}

#[test_id(tl5aa1v)]
#[test]
fn the_index_waits_for_every_store_in_flight() {
    let carry = Carry {
        index: Index::Stale,
        ..storing(&[("a", Phase::Storing), ("b", Phase::Storing)], &[])
    };
    let d = turn(&carry, &answer(STORE, Outcome::Succeeded("a".into())));
    assert!(d.effects.is_empty());
    assert_eq!(d.carry.rels["a"], Phase::Stored);
}

#[test_id(tn3a4pi)]
#[test]
fn a_store_answer_for_a_transcript_not_storing_or_unknown_changes_nothing() {
    let carry = storing(&[("a", Phase::Stored)], &[]);
    assert_eq!(
        turn(&carry, &answer(STORE, Outcome::Succeeded("a".into()))),
        nothing(&carry)
    );
    let empty = Carry::default();
    assert_eq!(
        turn(&empty, &answer(STORE, Outcome::Succeeded("ghost".into()))),
        nothing(&empty)
    );
}

#[test_id(tpvjt4a)]
#[test]
fn a_failure_or_timeout_naming_no_stored_transcript_moves_the_pass_on_to_its_next_store() {
    let carry = storing(&[], &[store_of("b")]);
    for outcome in [
        Outcome::Failed("ghost: gone".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let d = turn(&carry, &answer(STORE, outcome));
        assert_eq!(names(&d), [STORE]);
        assert_eq!(d.carry.rels["b"], Phase::Storing);
    }
}

#[test_id(tly6lmk)]
#[test]
fn a_store_that_timed_out_leaves_its_transcript_storing_so_the_index_still_waits() {
    let carry = Carry {
        index: Index::Stale,
        ..storing(&[("a", Phase::Storing)], &[])
    };
    let d = turn(
        &carry,
        &answer(
            STORE,
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
    );
    assert_eq!((d.effects, d.carry), (vec![], carry));
}

#[test_id(tcoxp5a)]
#[test]
fn an_index_that_succeeded_ends_staleness_and_a_failed_timed_out_or_lost_one_leaves_it() {
    let stale = Carry {
        index: Index::Stale,
        ..Carry::default()
    };
    assert_eq!(
        turn(&stale, &answer(INDEX, Outcome::Succeeded(String::new())))
            .carry
            .index,
        Index::Current
    );
    for outcome in [
        Outcome::Failed("x".into()),
        Outcome::TimedOut {
            lost_at_restart: false,
        },
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        assert_eq!(turn(&stale, &answer(INDEX, outcome)), nothing(&stale));
    }
}

#[test_id(tcl4gpc)]
#[test]
fn an_index_answer_while_a_store_is_in_flight_changes_nothing() {
    let busy = storing(&[("a", Phase::Storing)], &[]);
    assert_eq!(
        turn(&busy, &answer(INDEX, Outcome::Succeeded(String::new()))),
        nothing(&busy)
    );
}

#[test_id(tppc123)]
#[test]
fn an_index_that_succeeded_wakes_the_task_at_once_only_when_the_pass_left_transcripts_unnamed() {
    let wake = |more, outcome| {
        let carry = Carry {
            more,
            index: Index::Stale,
            ..Carry::default()
        };
        turn(&carry, &answer(INDEX, outcome)).next_wake_ms
    };
    assert_eq!(wake(true, Outcome::Succeeded(String::new())), Some(NOW_MS));
    assert_eq!(wake(false, Outcome::Succeeded(String::new())), None);
    assert_eq!(wake(true, Outcome::Failed("x".into())), None);
    assert_eq!(
        wake(
            true,
            Outcome::TimedOut {
                lost_at_restart: true
            }
        ),
        None
    );
}

#[test_id(tii4duk)]
#[test]
fn a_reclaim_answer_a_shadowed_request_and_a_foreign_answer_change_nothing() {
    let busy = storing(&[("a", Phase::Storing)], &[store_of("b")]);
    for event in [
        answer(RECLAIM, Outcome::Succeeded("kept".into())),
        answer(RECLAIM, Outcome::Failed("x".into())),
        answer(
            RECLAIM,
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ),
        answer(STORE, Outcome::Shadowed),
        answer(INDEX, Outcome::Shadowed),
        answer(OBSERVE, Outcome::Failed("x".into())),
        answer(
            OBSERVE,
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ),
        answer("other.thing", Outcome::Succeeded(String::new())),
        Event::Heard {
            tag: "x".into(),
            body: String::new(),
        },
    ] {
        assert_eq!(turn(&busy, &event), nothing(&busy), "{event:?}");
    }
}

#[test_id(t148q6d)]
#[test]
fn an_observe_answer_that_does_not_read_as_a_snapshot_changes_nothing() {
    let busy = storing(&[("a", Phase::Storing)], &[]);
    assert_eq!(
        turn(&busy, &answer(OBSERVE, Outcome::Succeeded("{".into()))),
        nothing(&busy)
    );
}

#[test_id(t69cxmw)]
#[test]
fn a_change_to_only_whether_more_remain_is_carried_without_being_journaled() {
    let s = snap(vec![src("a", 1, 1), src("b", 1, 1)], &[]);
    let first = observed(&Carry::default(), &s);
    assert!(
        !first.effects.contains(&Effect::CarryUnjournaled),
        "the stores are journaled"
    );
    let carry = Carry {
        more: true,
        ..Carry::default()
    };
    let d = observed(&carry, &snap(vec![], &[]));
    assert_eq!(d.carry, Carry::default());
    assert_eq!(d.effects, [Effect::CarryUnjournaled]);
}

fn dir(key: &str, name: &str, newest: u64) -> WorktreeDir {
    WorktreeDir {
        key: key.into(),
        name: name.into(),
        newest,
    }
}

fn with_dirs(dirs: Vec<WorktreeDir>, sources: Vec<Source>, now: u64) -> Snapshot {
    let mut s = snap(sources, &[]);
    s.prefix = "-w-".into();
    s.live = vec!["-w-live".into()];
    s.dirs = dirs;
    s.now = now;
    s
}

fn reclaim_of(s: &Snapshot) -> Option<((String, String, u64), Reclaim)> {
    let d = observed(&Carry::default(), s);
    d.effects.iter().find_map(|e| match e {
        Effect::Request(r) if r.name == RECLAIM => Some((
            (r.name.clone(), r.key.clone(), r.deadline_ms),
            serde_json::from_str(&r.input).unwrap(),
        )),
        _ => None,
    })
}

#[test_id(t5p478n)]
#[test]
fn a_retired_directory_idle_past_the_window_is_named_for_reclaim_with_the_window_it_must_exceed() {
    let now = 10 * WINDOW;
    let s = with_dirs(
        vec![
            dir("-w-gone", "-w-gone", now - WINDOW - 1),
            dir("-w-live", "-w-live", 0),
            dir("-w-busy", "-w-busy", now - WINDOW),
            dir("other", "other", 0),
        ],
        vec![],
        now,
    );
    let ((name, key, deadline), job) = reclaim_of(&s).expect("a reclaim");
    assert_eq!((name.as_str(), deadline), (RECLAIM, 300_000));
    assert_eq!(
        job,
        Reclaim {
            keys: vec!["-w-gone".into()],
            window_secs: WINDOW
        }
    );
    let sha: String = Sha256::digest(b"-w-gone")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(key, format!("archive/reclaim/{sha}"));
}

#[test_id(t0mah4k)]
#[test]
fn a_directory_with_a_transcript_not_yet_archived_is_not_reclaimed_and_an_archived_one_is() {
    let now = 10 * WINDOW;
    let dirs = vec![dir("-w-a", "-w-a", 0)];
    let pending = with_dirs(dirs.clone(), vec![src("-w-a/s.jsonl", 1, 1)], now);
    assert_eq!(reclaim_of(&pending), None);
    let mut done = pending.clone();
    done.index.insert("-w-a/s.jsonl".into(), row(1, 1, true));
    assert_eq!(reclaim_of(&done).unwrap().1.keys, ["-w-a"]);
}

#[test_id(tpw9fmq)]
#[test]
fn an_unreadable_worktree_root_leaves_an_empty_prefix_and_reclaims_nothing() {
    let mut s = with_dirs(vec![dir("-w-gone", "-w-gone", 0)], vec![], 10 * WINDOW);
    s.prefix = String::new();
    assert_eq!(reclaim_of(&s), None);
}

#[test_id(t2l0txp)]
#[test]
fn a_pass_names_at_most_the_reclaim_pass_max_in_key_order_and_the_same_set_has_the_same_key() {
    let dirs: Vec<WorktreeDir> = (0..RECLAIM_PASS_MAX + 10)
        .rev()
        .map(|i| dir(&format!("-w-{i:03}"), &format!("-w-{i:03}"), 0))
        .collect();
    let s = with_dirs(dirs, vec![], 10 * WINDOW);
    let ((_, key, _), job) = reclaim_of(&s).unwrap();
    assert_eq!(job.keys.len(), RECLAIM_PASS_MAX);
    assert_eq!(job.keys[0], "-w-000");
    assert!(job.keys.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(reclaim_of(&s).unwrap().0 .1, key);
}

#[test_id(te0oe52)]
#[test]
fn a_directory_is_retired_when_no_live_slug_equals_or_begins_it() {
    let live = vec!["-w-live".to_string()];
    assert!(retired("-w-gone", "-w-", &live));
    assert!(!retired("-w-live", "-w-", &live));
    assert!(!retired("-w-live-sub", "-w-", &live));
    assert!(retired("-w-livelier", "-w-", &live));
    assert!(!retired("other", "-w-", &live));
    assert!(!retired("-w-gone", "", &live));
}

#[test_id(t86hkx0)]
#[test]
fn the_window_must_be_a_positive_number_of_hours_and_the_cadence_a_positive_number_of_seconds() {
    let set = |window: &str, cadence: &str| {
        Decide::configure(&Values::of([
            (CADENCE_KEY, cadence),
            (ARCHIVE_KEY, "a"),
            (PROJECTS_KEY, "p"),
            (RUN_KEY, "r"),
            (WINDOW_KEY, window),
        ]))
    };
    assert_eq!(
        set("0.5", "1200"),
        Ok(Config {
            cadence_ms: 1_200_000,
            window_secs: 1_800
        })
    );
    for bad in ["", "soon", "0", "-1", "inf"] {
        assert!(set(bad, "1200").unwrap_err().contains(WINDOW_KEY), "{bad}");
    }
    assert!(set("1", "0").unwrap_err().contains(CADENCE_KEY));
    assert_eq!(Decide::min_gap_ms(&set("1", "7").unwrap()), 7_000);
}
