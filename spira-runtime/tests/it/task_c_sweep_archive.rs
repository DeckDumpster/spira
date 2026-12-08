//! T1–T6 for `sweep.archive`, from the Acceptance section of
//! `wiki/projects/spira/designs/tasks/sweep-archive.md`. Red until the task is ported.

use std::collections::BTreeMap;

use spira_runtime::tasks::b::kit::{names, testing as t, Input};
use spira_runtime::tasks::c::sweep_archive::{
    self as task, Carry, Index, Phase, Row, Snapshot, Source, SweepArchive as H,
};

const SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "1200")];
const TICK: u64 = 1_200_000;

fn src(rel: &str, size: u64, mtime: u64) -> Source {
    Source {
        rel: rel.into(),
        size,
        mtime,
    }
}

/// Three transcripts, the index already matching each size and mtime.
fn matching() -> Snapshot {
    let sources = vec![
        src("p/a.jsonl", 10, 1),
        src("p/b.jsonl", 20, 2),
        src("q/c.jsonl", 30, 3),
    ];
    let index = sources
        .iter()
        .map(|s| {
            (
                s.rel.clone(),
                Row {
                    bytes: s.size,
                    mtime: s.mtime,
                    body_exists: true,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    Snapshot {
        sources,
        index,
        projects_dir_exists: true,
        projects_dir_configured: false,
        ..Snapshot::default()
    }
}

fn json(s: &Snapshot) -> String {
    serde_json::to_string(s).unwrap()
}

#[test_id(tcnontw)]
#[test]
fn t1_registered_boots_and_arms_a_20min_tick() {
    t::t1_registered_and_boots::<H>(SET, TICK);
}

#[test_id(tgew8qy)]
#[test]
fn t2_an_index_that_matches_every_transcript_journals_nothing() {
    t::t2_silent::<H>(SET, &json(&matching()));
}

#[test_id(tr640j4)]
#[test]
fn t3_a_changed_rel_is_stored_the_index_goes_current_and_an_index_while_storing_is_refused() {
    let h = t::handler::<H>(SET);
    let mut grown = matching();
    grown.sources[0].size = 15;
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(grown), TICK).unwrap();
    assert_eq!(
        (c.rels.get("p/a.jsonl").copied(), names(&acts)),
        (Some(Phase::Storing), vec![task::STORE])
    );
    let refused = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::INDEX.into(),
            ok: true,
            body: String::new(),
        },
        TICK,
    )
    .unwrap_err();
    assert!(refused.contains("storing"), "{refused}");
    let (c, acts) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::STORE.into(),
            ok: true,
            body: "p/a.jsonl".into(),
        },
        TICK,
    )
    .unwrap();
    assert_eq!(
        (c.rels.get("p/a.jsonl").copied(), c.index, names(&acts)),
        (Some(Phase::Stored), Index::Stale, vec![task::INDEX])
    );
    let (c, _) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::INDEX.into(),
            ok: true,
            body: String::new(),
        },
        TICK,
    )
    .unwrap();
    assert_eq!(c.index, Index::Current);
}

#[test_id(tq0xbg3)]
#[test]
fn t4_its_effects_are_runnable_and_the_module_spawns_neither_python3_nor_zstd() {
    let sim = sim::doubles::service().names();
    t::t4_runnable::<H>(
        include_str!("../../src/tasks/c/sweep_archive.rs"),
        &sim.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[test_id(tcp9mzy)]
#[test]
fn t5_the_fast_path_stores_new_changed_and_bodiless_rels_and_keeps_vanished_rows() {
    let h = t::handler::<H>(SET);
    let mut snap = matching();
    snap.sources.push(src("r/new.jsonl", 5, 9));
    snap.index.get_mut("p/b.jsonl").unwrap().body_exists = false;
    snap.index.insert(
        "gone/old.jsonl".into(),
        Row {
            bytes: 1,
            mtime: 1,
            body_exists: true,
        },
    );
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    assert_eq!(names(&acts), [task::STORE]);
    let all: Vec<&str> = c
        .rels
        .keys()
        .map(String::as_str)
        .chain(c.queue.iter().map(|q| q.rel.as_str()))
        .collect();
    assert!(
        all.contains(&"r/new.jsonl") && all.contains(&"p/b.jsonl") && all.len() == 2,
        "{all:?}"
    );
    let (_, acts) = task::decide(
        &h.cfg,
        &Carry::default(),
        &Input::Observed(Snapshot {
            projects_dir_exists: false,
            ..Snapshot::default()
        }),
        TICK,
    )
    .unwrap();
    assert!(
        acts.is_empty(),
        "a missing default projects dir stores nothing"
    );
    assert!(
        task::decide(
            &h.cfg,
            &Carry::default(),
            &Input::Observed(Snapshot {
                projects_dir_exists: false,
                projects_dir_configured: true,
                ..Snapshot::default()
            }),
            TICK
        )
        .is_err(),
        "a configured one that is missing refuses"
    );
}

#[test_id(tc1d0fe)]
#[test]
fn t7_one_pass_stores_at_most_a_bounded_batch_so_the_carry_fits_one_journal_record() {
    let h = t::handler::<H>(SET);
    let sources: Vec<Source> = (0..5000)
        .map(|i| {
            src(
                &format!("-home-ryan-spira-run-worktree-sp-{i:06}/{i:036}.jsonl"),
                10,
                1,
            )
        })
        .collect();
    let snap = Snapshot {
        sources,
        index: BTreeMap::new(),
        projects_dir_exists: true,
        projects_dir_configured: false,
        ..Snapshot::default()
    };
    let (carry, acts) =
        task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    assert_eq!(acts.len(), 1);
    assert_eq!(
        carry.rels.len() + carry.queue.len(),
        task::PASS_MAX,
        "one pass stores at most PASS_MAX transcripts; the next pass takes the rest"
    );
    let record = serde_json::to_string(&carry).unwrap();
    assert!(
        record.len() < 64 * 1024,
        "the carry is one journal record and must stay under the store's string limit: {} bytes",
        record.len()
    );
}

#[test_id(txsvuwq)]
#[test]
fn t8_a_pass_of_long_transcript_paths_is_bounded_by_the_carry_bytes_not_by_the_count() {
    let h = t::handler::<H>(SET);
    let sources: Vec<Source> = (0..5000)
        .map(|i| {
            src(
                &format!(
                    "-home-ryan-spira-brain/{i:036}/subagents/agent-{}{i:06}.jsonl",
                    "a".repeat(300)
                ),
                10,
                1,
            )
        })
        .collect();
    let snap = Snapshot {
        sources,
        index: BTreeMap::new(),
        projects_dir_exists: true,
        projects_dir_configured: false,
        ..Snapshot::default()
    };
    let (carry, acts) =
        task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    assert_eq!(acts.len(), 1, "a pass stores something");
    assert!(
        carry.rels.len() + carry.queue.len() > 1
            && carry.rels.len() + carry.queue.len() < task::PASS_MAX
    );
    let record = serde_json::to_string(&carry).unwrap();
    assert!(
        record.len() < 64 * 1024,
        "the carry is one journal record and must stay under the store's string limit: {} bytes",
        record.len()
    );
}

#[test_id(t1lzses)]
#[test]
fn t9_a_pass_of_200_changed_rels_never_has_more_than_one_store_in_flight() {
    let h = t::handler::<H>(SET);
    let sources: Vec<Source> = (0..task::PASS_MAX)
        .map(|i| src(&format!("p/{i:04}.jsonl"), 10, 1))
        .collect();
    let snap = Snapshot {
        sources,
        index: BTreeMap::new(),
        projects_dir_exists: true,
        projects_dir_configured: false,
        ..Snapshot::default()
    };
    let (mut carry, acts) =
        task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    let mut issued = 0;
    let mut pending: Vec<String> = acts
        .iter()
        .map(|a| serde_json::from_str::<task::Store>(&a.input).unwrap().rel)
        .collect();
    while let Some(rel) = pending.pop() {
        issued += 1;
        let (c, acts) = task::decide(
            &h.cfg,
            &carry,
            &Input::Outcome {
                effect: task::STORE.into(),
                ok: true,
                body: rel,
            },
            TICK,
        )
        .unwrap();
        carry = c;
        pending.extend(
            acts.iter()
                .filter(|a| a.name == task::STORE)
                .map(|a| serde_json::from_str::<task::Store>(&a.input).unwrap().rel),
        );
        assert!(
            pending.len() <= 1,
            "at most one store in flight, got {}",
            pending.len()
        );
    }
    assert_eq!(issued, task::PASS_MAX);
    assert!(carry.queue.is_empty());
}

#[test_id(t5gfgin)]
#[test]
fn t10_the_index_waits_for_the_queued_stores_not_just_the_one_in_flight() {
    let h = t::handler::<H>(SET);
    let mut grown = matching();
    grown.sources[0].size = 15;
    grown.sources[1].size = 25;
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(grown), TICK).unwrap();
    assert_eq!(names(&acts), vec![task::STORE]);
    let first = serde_json::from_str::<task::Store>(&acts[0].input)
        .unwrap()
        .rel;
    let (_, acts) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::STORE.into(),
            ok: true,
            body: first,
        },
        TICK,
    )
    .unwrap();
    assert_eq!(
        names(&acts),
        vec![task::STORE],
        "the next store, not the index"
    );
}

const RUN_WT: &str = "-home-ryan-spira-run-worktree-";
const NOW: u64 = 2_000_000;
const WINDOW_SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "1200"), (task::WINDOW_KEY, "5")];
const OLD: u64 = NOW - 6 * 3600;

fn wt_dir(key: &str, name: &str, newest: u64) -> task::WorktreeDir {
    task::WorktreeDir {
        key: key.into(),
        name: name.into(),
        newest,
    }
}

/// Each `(key, name)` directory holds one transcript, archived and older than the window; `sp-live` is live.
fn retired_world(dirs: &[(&str, &str)]) -> Snapshot {
    let mut snap = Snapshot {
        projects_dir_exists: true,
        now: NOW,
        live: vec![format!("{RUN_WT}sp-live")],
        prefix: RUN_WT.into(),
        ..Snapshot::default()
    };
    for (key, name) in dirs {
        let s = src(&format!("{key}/s.jsonl"), 10, OLD);
        snap.index.insert(
            s.rel.clone(),
            Row {
                bytes: 10,
                mtime: OLD,
                body_exists: true,
            },
        );
        snap.sources.push(s);
        snap.dirs.push(wt_dir(key, name, OLD));
    }
    snap
}

fn reclaimed(snap: Snapshot) -> Vec<String> {
    let h = t::handler::<H>(WINDOW_SET);
    let (_, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    let named: Vec<&spira_runtime::tasks::b::kit::Act> =
        acts.iter().filter(|a| a.name == task::RECLAIM).collect();
    assert!(named.len() <= 1, "at most one reclaim act");
    named
        .first()
        .map(|a| {
            serde_json::from_str::<task::Reclaim>(&a.input)
                .unwrap()
                .keys
        })
        .unwrap_or_default()
}

#[test_id(tagfaob)]
#[test]
fn a_retired_worktrees_dir_with_every_transcript_archived_is_reclaimed_in_each_root() {
    let default = format!("{RUN_WT}sp-gone");
    let extra_key = format!("claude-config/builder/{RUN_WT}sp-gone2");
    let snap = retired_world(&[
        (&default, &default),
        (&extra_key, &format!("{RUN_WT}sp-gone2")),
    ]);
    assert_eq!(reclaimed(snap), [default, extra_key]);
}

#[test_id(tqcb4s4)]
#[test]
fn a_dir_with_one_transcript_unarchived_or_changed_is_not_reclaimed_until_stored() {
    let name = format!("{RUN_WT}sp-gone");
    let rel = format!("{name}/s.jsonl");
    type Change = fn(&mut Snapshot, &str);
    let cases: [(&str, Change); 4] = [
        ("no row", |s, rel| {
            s.index.remove(rel);
        }),
        ("different bytes", |s, rel| {
            s.index.get_mut(rel).unwrap().bytes = 11
        }),
        ("different mtime", |s, rel| {
            s.index.get_mut(rel).unwrap().mtime = OLD - 1
        }),
        ("no body", |s, rel| {
            s.index.get_mut(rel).unwrap().body_exists = false
        }),
    ];
    for (why, change) in cases {
        let mut snap = retired_world(&[(&name, &name)]);
        change(&mut snap, &rel);
        assert!(reclaimed(snap.clone()).is_empty(), "{why}");
        let h = t::handler::<H>(WINDOW_SET);
        let (c, acts) =
            task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
        assert_eq!(
            names(&acts),
            [task::STORE],
            "{why}: stored, not reclaimed, in the same pass"
        );
        let (c, acts) = task::decide(
            &h.cfg,
            &c,
            &Input::Outcome {
                effect: task::STORE.into(),
                ok: true,
                body: rel.clone(),
            },
            TICK,
        )
        .unwrap();
        assert_eq!(names(&acts), [task::INDEX], "{why}");
        let (c, _) = task::decide(
            &h.cfg,
            &c,
            &Input::Outcome {
                effect: task::INDEX.into(),
                ok: true,
                body: String::new(),
            },
            TICK,
        )
        .unwrap();
        let (_, acts) = task::decide(
            &h.cfg,
            &c,
            &Input::Observed(retired_world(&[(&name, &name)])),
            TICK,
        )
        .unwrap();
        assert_eq!(names(&acts), [task::RECLAIM], "{why}");
    }
}

#[test_id(tctj9hz)]
#[test]
fn a_non_worktree_or_live_worktree_dir_is_never_reclaimed() {
    let live = format!("{RUN_WT}sp-live");
    let kept = [
        "-home-ryan".to_string(),
        "-home-ryan-spira-run-archivist-cwd".to_string(),
        RUN_WT.trim_end_matches('-').to_string(),
        live.clone(),
        format!("{live}-spira-runtime"),
        format!("{live}-1"),
    ];
    let pairs: Vec<(&str, &str)> = kept.iter().map(|k| (k.as_str(), k.as_str())).collect();
    assert!(reclaimed(retired_world(&pairs)).is_empty());
    let mut unreadable =
        retired_world(&[(&format!("{RUN_WT}sp-gone"), &format!("{RUN_WT}sp-gone"))]);
    unreadable.prefix = String::new();
    assert!(
        reclaimed(unreadable).is_empty(),
        "an unreadable worktree root reclaims nothing"
    );
}

#[test_id(tu16py8)]
#[test]
fn a_dir_touched_inside_the_token_window_is_not_reclaimed() {
    let name = format!("{RUN_WT}sp-gone");
    let mut snap = retired_world(&[(&name, &name)]);
    snap.dirs[0].newest = NOW - 4 * 3600;
    assert!(reclaimed(snap).is_empty());
    let h = t::handler::<H>(&[(task::CADENCE_KEY, "1200"), (task::WINDOW_KEY, "soon")]);
    assert!(
        task::decide(
            &h.cfg,
            &Carry::default(),
            &Input::Observed(retired_world(&[(&name, &name)])),
            TICK
        )
        .is_err(),
        "an unparseable window is an error, not a default"
    );
}

#[test_id(trr0sd2)]
#[test]
fn one_pass_reclaims_at_most_reclaim_pass_max_dirs_and_does_not_re_pass_at_once() {
    let names: Vec<String> = (0..250).map(|i| format!("{RUN_WT}sp-gone{i:04}")).collect();
    let pairs: Vec<(&str, &str)> = names.iter().map(|k| (k.as_str(), k.as_str())).collect();
    assert_eq!(
        reclaimed(retired_world(&pairs)).len(),
        task::RECLAIM_PASS_MAX
    );
    let h = t::handler::<H>(WINDOW_SET);
    let (c, _) = task::decide(
        &h.cfg,
        &Carry::default(),
        &Input::Observed(retired_world(&pairs)),
        TICK,
    )
    .unwrap();
    let (c, acts) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::RECLAIM.into(),
            ok: true,
            body: String::new(),
        },
        TICK,
    )
    .unwrap();
    assert!(acts.is_empty());
    assert!(!c.more);
}

use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::tasks::b::kit::FIRE;

/// The first pass stores one transcript but the index rewrite fails; the next world has a second transcript whose store fails.
fn index_stale_after_a_failed_rewrite() -> TaskRig {
    let first = Snapshot {
        sources: vec![src("p/a.jsonl", 10, 1)],
        index: BTreeMap::new(),
        projects_dir_exists: true,
        projects_dir_configured: false,
        ..Snapshot::default()
    };
    let mut second = first.clone();
    second.sources.push(src("p/b.jsonl", 20, 2));
    second.index.insert(
        "p/a.jsonl".into(),
        Row {
            bytes: 10,
            mtime: 1,
            body_exists: true,
        },
    );
    let mut r = TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, kit::cycling(vec![first, second], 1))
        .double(task::STORE, |input| {
            let rel = serde_json::from_str::<task::Store>(input).unwrap().rel;
            if rel == "p/a.jsonl" {
                Ok(rel)
            } else {
                Err(format!("{rel}: disk full"))
            }
        })
        .double(task::INDEX, |_| Err("index locked".into()));
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    r
}

#[test_id(t0h6i1c)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&index_stale_after_a_failed_rewrite(), task::NAME);
    for key in ["rels/p/a.jsonl", "queue", "index"] {
        assert!(rows.iter().any(|k| k == key), "{key} in {rows:?}");
    }
}

#[test_id(twlwsac)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_an_unstopped_run(
        index_stale_after_a_failed_rewrite,
        || t::handler::<H>(SET).registration(),
        task::STREAM,
        runtime::event::EventKind::new(task::TICK, FIRE),
    );
}

mod extra_roots {
    use std::path::{Path, PathBuf};

    use runtime::ports::SysProc;
    use spira_runtime::tasks::c::sweep_archive::{archive, paths, Store};

    const SID: &str = "11111111-2222-3333-4444-555555555555";
    const REL: &str = "claude-config/builder/-w-x/11111111-2222-3333-4444-555555555555.jsonl";

    fn line(i: usize) -> String {
        format!("{{\"type\":\"assistant\",\"timestamp\":\"2026-12-01T10:00:{:02}Z\",\"sessionId\":\"{SID}\",\"n\":{i}}}\n", i % 60)
    }

    fn spec(tmp: &Path, acct: Option<&Path>) -> String {
        let key = acct
            .map(|a| format!("claude_config_dir = \"{}\"\n", a.display()))
            .unwrap_or_default();
        let f = tmp.join("spec.toml");
        std::fs::write(
            &f,
            format!("[persona.builder]\nmodel = \"claude-x\"\n{key}"),
        )
        .unwrap();
        f.display().to_string()
    }

    fn resolved(tmp: &Path, acct: Option<&Path>) -> archive::Paths {
        let get = |k: &str| -> Result<String, String> {
            match k {
                "SPIRA_ARCHIVE" => Ok(tmp.join("archive").display().to_string()),
                "SPIRA_TOKEN_PROJECTS" => Ok(tmp.join("projects").display().to_string()),
                "SPIRA_RUN" => Ok(tmp.join("run").display().to_string()),
                other => Err(other.into()),
            }
        };
        paths(&get, &tmp.join("home"), &spec(tmp, acct)).unwrap()
    }

    fn tmp(name: &str) -> (testkit::TempDir, PathBuf) {
        let t = testkit::TempDir::new(name);
        let p = t.path().to_path_buf();
        std::fs::create_dir_all(p.join("projects/-d-e")).unwrap();
        std::fs::write(p.join("projects/-d-e/default.jsonl"), line(0)).unwrap();
        (t, p)
    }

    fn rows(p: &archive::Paths) -> Vec<serde_json::Value> {
        archive::load_index(&p.index())
            .into_iter()
            .map(serde_json::Value::Object)
            .collect()
    }

    fn pass(p: &archive::Paths, rels: &[String]) {
        for rel in rels {
            archive::store(
                p,
                &SysProc,
                &Store {
                    rel: rel.clone(),
                    size: 0,
                    mtime: 0,
                },
                1_800_000_000,
            )
            .unwrap();
        }
        archive::index(p).unwrap();
    }

    fn sha(b: &[u8]) -> String {
        let mut h = archive::Sha::new();
        h.update(b);
        h.hex()
    }

    fn rels(p: &archive::Paths) -> Vec<String> {
        archive::observe(p)
            .sources
            .into_iter()
            .map(|s| s.rel)
            .collect()
    }

    #[test_id(tc3vkt7)]
    #[test]
    fn a_rune_transcript_under_its_own_config_dir_is_archived_under_a_prefixed_source() {
        let (_t, d) = tmp("sweep-extra-store");
        let acct = d.join("acct");
        std::fs::create_dir_all(acct.join("projects/-w-x")).unwrap();
        let body = line(1) + &line(2);
        std::fs::write(
            acct.join("projects/-w-x").join(format!("{SID}.jsonl")),
            &body,
        )
        .unwrap();
        let p = resolved(&d, Some(&acct));
        assert!(rels(&p).contains(&REL.to_string()), "{:?}", rels(&p));
        pass(&p, &rels(&p));
        let row = rows(&p)
            .into_iter()
            .find(|r| r["source"] == REL)
            .expect("a row for the builder transcript");
        assert_eq!(row["sha256"].as_str().unwrap(), sha(body.as_bytes()));
        assert!(p.archive.join(row["path"].as_str().unwrap()).exists());
        assert!(row["path"].as_str().unwrap().starts_with("bodies/"));
    }

    #[test_id(tn2nht1)]
    #[test]
    fn a_grown_rune_transcript_appends_to_its_body_through_the_cursor() {
        let (_t, d) = tmp("sweep-extra-grow");
        let acct = d.join("acct");
        std::fs::create_dir_all(acct.join("projects/-w-x")).unwrap();
        let file = acct.join("projects/-w-x").join(format!("{SID}.jsonl"));
        std::fs::write(&file, line(1)).unwrap();
        let p = resolved(&d, Some(&acct));
        pass(&p, &[REL.to_string()]);
        assert!(p
            .archive
            .join("cursors")
            .join(format!("{REL}.json"))
            .exists());
        let all = line(1) + &line(2);
        std::fs::write(&file, &all).unwrap();
        pass(&p, &[REL.to_string()]);
        let row = rows(&p).into_iter().rfind(|r| r["source"] == REL).unwrap();
        assert_eq!(row["sha256"].as_str().unwrap(), sha(all.as_bytes()));
        assert_eq!(row["bytes"].as_u64().unwrap(), all.len() as u64);
    }

    #[test_id(tk4cz6v)]
    #[test]
    fn an_extra_root_that_does_not_exist_adds_no_sources() {
        let (_t, d) = tmp("sweep-extra-missing");
        let p = resolved(&d, Some(&d.join("never-signed-in")));
        assert_eq!(rels(&p), ["-d-e/default.jsonl"]);
        assert!(archive::observe(&p).projects_dir_exists);
    }

    #[test_id(to1fdpn)]
    #[test]
    fn an_extra_root_alone_is_swept_when_the_default_root_is_missing() {
        let (_t, d) = tmp("sweep-extra-only");
        std::fs::remove_dir_all(d.join("projects")).unwrap();
        let acct = d.join("acct");
        std::fs::create_dir_all(acct.join("projects/-w-x")).unwrap();
        std::fs::write(
            acct.join("projects/-w-x").join(format!("{SID}.jsonl")),
            line(1),
        )
        .unwrap();
        let snap = archive::observe(&resolved(&d, Some(&acct)));
        assert!(snap.projects_dir_exists && snap.projects_dir_configured);
        assert_eq!(
            snap.sources
                .iter()
                .map(|s| s.rel.as_str())
                .collect::<Vec<_>>(),
            [REL]
        );
    }

    #[test_id(tdnmwv3)]
    #[test]
    fn a_claude_config_rel_naming_no_configured_rune_is_refused() {
        let (_t, d) = tmp("sweep-extra-unknown");
        let p = resolved(&d, None);
        let err = archive::store(
            &p,
            &SysProc,
            &Store {
                rel: "claude-config/ghost/-w/x.jsonl".into(),
                size: 0,
                mtime: 0,
            },
            1,
        )
        .unwrap_err();
        assert!(err.contains("outside every transcript root"), "{err}");
    }

    #[test_id(tuumb37)]
    #[test]
    fn a_persona_whose_name_would_break_the_source_key_gets_no_extra_root() {
        let (_t, d) = tmp("sweep-extra-badname");
        let f = d.join("spec.toml");
        std::fs::write(
            &f,
            "[persona.\"a/b\"]\nmodel = \"claude-x\"\nclaude_config_dir = \"/x\"\n",
        )
        .unwrap();
        let get = |k: &str| -> Result<String, String> { Ok(d.join(k).display().to_string()) };
        assert!(paths(&get, &d, &f.display().to_string())
            .unwrap()
            .extra
            .is_empty());
    }

    #[test_id(t2dl9xr)]
    #[test]
    fn a_list_of_directories_gets_one_root_each_keyed_by_account_and_one_directory_keeps_the_plain_key(
    ) {
        let (_t, d) = tmp("sweep-extra-list");
        let (a, b) = (d.join("acc/a"), d.join("acc/b"));
        for acct in [&a, &b] {
            std::fs::create_dir_all(acct.join("projects/-w-x")).unwrap();
            std::fs::write(acct.join(format!("projects/-w-x/{SID}.jsonl")), line(1)).unwrap();
        }
        let f = d.join("spec.toml");
        std::fs::write(
            &f,
            format!(
                "[persona.builder]\nmodel = \"claude-x\"\nclaude_config_dir = [\"{}\", \"{}\"]\n",
                a.display(),
                b.display()
            ),
        )
        .unwrap();
        let get = |k: &str| -> Result<String, String> { Ok(d.join(k).display().to_string()) };
        let p = paths(&get, &d, &f.display().to_string()).unwrap();
        let key = |acct: &Path| {
            format!(
                "claude-config/builder/{}/-w-x/{SID}.jsonl",
                spira_config::claude_usage::account_key(acct)
            )
        };
        let got = rels(&p);
        assert!(got.contains(&key(&a)) && got.contains(&key(&b)), "{got:?}");
        assert_eq!(
            p.source(&key(&b)),
            Some(b.join(format!("projects/-w-x/{SID}.jsonl")))
        );
        let one = resolved(&d, Some(&a));
        assert_eq!(
            one.source(REL),
            Some(a.join(format!("projects/-w-x/{SID}.jsonl")))
        );
    }

    #[test_id(t436l9f)]
    #[test]
    fn with_no_persona_setting_the_key_the_sources_and_index_are_the_default_roots_alone() {
        let (_t, d) = tmp("sweep-extra-none");
        let p = resolved(&d, None);
        assert!(p.extra.is_empty());
        assert_eq!(rels(&p), ["-d-e/default.jsonl"]);
        pass(&p, &rels(&p));
        let all = rows(&p);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0]["source"], "-d-e/default.jsonl");
    }
}

mod incremental {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use runtime::ports::{Proc, ProcOutput, ProcSpec};
    use spira_runtime::tasks::b::kit::{testing as t, Input};
    use spira_runtime::tasks::c::sweep_archive::{
        self as task, archive, live, live::Sweeper, Carry, Store, SweepArchive as H,
    };

    /// Stands in for the compressor, so a world of a thousand transcripts spawns nothing.
    struct Echo;

    impl Proc for Echo {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            Ok(ProcOutput {
                code: Some(0),
                stdout: spec.stdin.clone(),
                stderr: vec![],
            })
        }
    }

    fn append(path: &Path, text: &str) {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    const DAY: u64 = 86_400;

    fn age(path: &Path, secs: u64) {
        std::fs::File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(secs))
            .unwrap();
    }

    struct World {
        _tmp: testkit::TempDir,
        p: archive::Paths,
    }

    fn rel(i: usize) -> String {
        format!("-d-e/{i:05}.jsonl")
    }

    impl World {
        fn source(&self, rel: &str) -> PathBuf {
            self.p.projects.join(rel)
        }

        /// `n` transcripts, the first written an hour ago and the rest ten days ago, with nothing archived yet.
        fn unarchived(n: usize) -> World {
            let tmp = testkit::TempDir::new("sweep-incremental");
            let d = tmp.path();
            std::fs::create_dir_all(d.join("projects/-d-e")).unwrap();
            std::fs::create_dir_all(d.join("run/worktree")).unwrap();
            let p = archive::Paths {
                archive: d.join("archive"),
                projects: d.join("projects"),
                default_projects: d.join("home"),
                extra: vec![],
                worktree_root: d.join("run/worktree"),
            };
            let w = World { _tmp: tmp, p };
            for i in 0..n {
                std::fs::create_dir_all(w.source(&rel(i)).with_extension("").join("subagents"))
                    .unwrap();
                append(&w.source(&rel(i)), "{\"type\":\"assistant\"}\n");
                age(&w.source(&rel(i)), if i == 0 { 3600 } else { 10 * DAY });
            }
            w
        }

        /// The same, every one archived by a runtime that then found nothing more to do.
        fn archived(n: usize) -> (World, Sweeper) {
            let w = World::unarchived(n);
            let mut s = Sweeper::default();
            while !w.pass(&mut s).is_empty() {}
            w.pass(&mut s);
            (w, s)
        }

        /// One pass as the runtime runs it: observe, decide, each effect it names in turn. Returns the rels stored.
        fn pass(&self, sweeper: &mut Sweeper) -> Vec<String> {
            let cfg = t::handler::<H>(&[(task::CADENCE_KEY, "1200"), (task::WINDOW_KEY, "5")]).cfg;
            let snapshot = sweeper.observe(&self.p).unwrap();
            let (mut carry, mut acts) =
                task::decide(&cfg, &Carry::default(), &Input::Observed(snapshot), 0).unwrap();
            let mut stored = vec![];
            while let Some(act) = acts.pop() {
                let body = match act.name.as_str() {
                    task::STORE => {
                        let job: Store = serde_json::from_str(&act.input).unwrap();
                        stored.push(job.rel.clone());
                        archive::store(&self.p, &Echo, &job, 1_800_000_000).unwrap()
                    }
                    task::INDEX => archive::index(&self.p).unwrap(),
                    task::RECLAIM => task::reclaim(&self.p, &act.input).unwrap(),
                    other => panic!("{other}"),
                };
                let (next, more) = task::decide(
                    &cfg,
                    &carry,
                    &Input::Outcome {
                        effect: act.name,
                        ok: true,
                        body,
                    },
                    0,
                )
                .unwrap();
                carry = next;
                acts.extend(more);
            }
            stored
        }

        fn counted(&self, sweeper: &mut Sweeper) -> (Vec<String>, Vec<(archive::Op, PathBuf)>) {
            archive::trace();
            let stored = self.pass(sweeper);
            (stored, archive::traced())
        }

        fn index_stamp(&self) -> (Vec<u8>, SystemTime) {
            (
                std::fs::read(self.p.index()).unwrap(),
                std::fs::metadata(self.p.index())
                    .unwrap()
                    .modified()
                    .unwrap(),
            )
        }

        fn archived_bytes(&self, rel: &str) -> u64 {
            let rows = archive::load_index(&self.p.index());
            rows.iter()
                .find(|r| r["source"] == rel)
                .map_or(0, |r| r["bytes"].as_u64().unwrap())
        }

        fn len(&self, rel: &str) -> u64 {
            std::fs::metadata(self.source(rel)).unwrap().len()
        }

        /// Blocks until the sweeper's watch has written `rel` to the log the task is woken by.
        fn await_heard(&self, rel: &str) {
            let mut inotify = inotify::Inotify::init().unwrap();
            std::fs::create_dir_all(&self.p.archive).unwrap();
            inotify
                .watches()
                .add(&self.p.archive, inotify::WatchMask::CLOSE_WRITE)
                .unwrap();
            let line = self.source(rel).display().to_string();
            let log = live::heard_log(&self.p);
            while !std::fs::read_to_string(&log).is_ok_and(|t| t.lines().any(|l| l == line)) {
                inotify.read_events_blocking(&mut [0; 4096]).unwrap();
            }
        }
    }

    #[test_id(tvk9p76)]
    #[test]
    fn a_woken_pass_with_nothing_new_asks_the_same_few_questions_of_10_transcripts_and_of_1000() {
        let mut counts = vec![];
        for n in [10, 1000] {
            let (w, mut s) = World::archived(n);
            let before = w.index_stamp();
            let (stored, ops) = w.counted(&mut s);
            assert!(stored.is_empty(), "{stored:?}");
            let bodies = w.p.archive.join("bodies");
            assert!(
                ops.iter()
                    .all(|(_, path)| !path.starts_with(&bodies) && *path != w.p.index()),
                "{ops:?}"
            );
            assert_eq!(w.index_stamp(), before);
            counts.push(ops.len());
        }
        assert_eq!(counts[0], counts[1], "10 and 1000 transcripts");
        assert!(counts[1] <= 8, "{counts:?}");
    }

    #[test_id(t5ll5ot)]
    #[test]
    fn a_woken_pass_over_one_append_among_1000_asks_only_about_the_one() {
        let mut extra = vec![];
        for n in [10, 1000] {
            let (w, mut s) = World::archived(n);
            let (_, quiet) = w.counted(&mut s);
            let one = rel(n / 2);
            append(&w.source(&one), "{\"type\":\"assistant\"}\n");
            let (stored, ops) = w.counted(&mut s);
            assert_eq!(stored, std::slice::from_ref(&one));
            assert_eq!(w.archived_bytes(&one), w.len(&one));
            let others = (0..n).map(rel).filter(|r| *r != one).collect::<Vec<_>>();
            assert!(
                ops.iter().all(|(_, path)| !others
                    .iter()
                    .any(|r| path.to_string_lossy().contains(r.as_str()))),
                "{ops:?}"
            );
            extra.push(ops.len() - quiet.len());
        }
        assert_eq!(
            extra[0], extra[1],
            "one store costs the same beside 9 others and beside 999"
        );
    }

    #[test_id(ty3cwmq)]
    #[test]
    fn the_pass_after_a_start_stores_what_was_appended_while_stopped_whatever_the_history() {
        let mut counts = vec![];
        for n in [10, 1000] {
            let (w, stopped) = World::archived(n);
            drop(stopped);
            let project = w.source("-d-e");
            // A start lists a project directory only if it changed since the last pass, and saves its state only if an mtime's second moved: set both, or the clock decides them.
            let cases = [(10 * DAY, false, 60), (0, true, 0)];
            let asked = cases.map(|(dir_age, changed, transcript_age)| {
                age(&project, dir_age);
                append(&w.source(&rel(0)), "{\"type\":\"assistant\"}\n");
                age(&w.source(&rel(0)), transcript_age);
                let (stored, ops) = w.counted(&mut Sweeper::default());
                assert_eq!(stored, [rel(0)]);
                assert_eq!(w.archived_bytes(&rel(0)), w.len(&rel(0)));
                let listed = ops.contains(&(archive::Op::List, project.clone()));
                assert_eq!(listed, changed, "{ops:?}");
                ops.len()
            });
            counts.push(asked);
        }
        assert_eq!(
            counts[0], counts[1],
            "10 and 1000 transcripts, the directory unchanged and changed"
        );
    }

    #[test_id(ttimd0u)]
    #[test]
    fn the_pass_after_a_start_stores_transcripts_first_written_while_stopped() {
        let (w, stopped) = World::archived(3);
        drop(stopped);
        append(&w.source("-d-e/new.jsonl"), "{}\n");
        std::fs::create_dir_all(w.source("-made/s/subagents")).unwrap();
        append(&w.source("-made/s/subagents/agent.jsonl"), "{}\n");
        let mut stored = w.pass(&mut Sweeper::default());
        stored.sort();
        assert_eq!(stored, ["-d-e/new.jsonl", "-made/s/subagents/agent.jsonl"]);
    }

    #[test_id(t2go5um)]
    #[test]
    fn a_transcript_in_a_directory_made_after_the_start_is_stored_on_the_next_pass_and_so_is_its_growth(
    ) {
        let (w, mut s) = World::archived(3);
        std::fs::create_dir_all(w.source("-made")).unwrap();
        append(&w.source("-made/a.jsonl"), "{}\n");
        assert_eq!(w.pass(&mut s), ["-made/a.jsonl"]);
        append(&w.source("-made/a.jsonl"), "{}\n");
        std::fs::create_dir_all(w.source("-made/a/subagents")).unwrap();
        append(&w.source("-made/a/subagents/agent.jsonl"), "{}\n");
        let mut stored = w.pass(&mut s);
        stored.sort();
        assert_eq!(stored, ["-made/a.jsonl", "-made/a/subagents/agent.jsonl"]);
    }

    #[test_id(t75yo2h)]
    #[test]
    fn a_burst_larger_than_a_pass_is_stored_whole_across_passes_and_across_a_restart() {
        let n = task::PASS_MAX * 2 + 50;
        let (w, mut s) = World::archived(n);
        for i in 0..n {
            append(&w.source(&rel(i)), "{\"more\":1}\n");
        }
        let first = w.pass(&mut s);
        assert_eq!(first.len(), task::PASS_MAX);
        drop(s);
        let mut s = Sweeper::default();
        let mut all = first;
        loop {
            let stored = w.pass(&mut s);
            if stored.is_empty() {
                break;
            }
            assert!(stored.len() <= task::PASS_MAX);
            all.extend(stored);
        }
        all.sort();
        assert_eq!(all, (0..n).map(rel).collect::<Vec<_>>());
    }

    #[test_id(tup95q5)]
    #[test]
    fn a_live_transcript_whose_body_is_gone_is_stored_again_after_a_start() {
        let (w, stopped) = World::archived(3);
        drop(stopped);
        std::fs::remove_file(w.p.archive.join("bodies").join(format!("{}.zst", rel(0)))).unwrap();
        assert_eq!(w.pass(&mut Sweeper::default()), [rel(0)]);
        assert!(w
            .p
            .archive
            .join("bodies")
            .join(format!("{}.zst", rel(0)))
            .exists());
    }

    #[test_id(tqpudyh)]
    #[test]
    fn an_archive_with_an_index_and_no_records_stores_nothing_it_already_holds() {
        let (w, stopped) = World::archived(3);
        drop(stopped);
        std::fs::remove_file(w.p.archive.join("live.json")).unwrap();
        std::fs::remove_file(w.p.archive.join("index.counts.json")).unwrap();
        std::fs::remove_dir_all(w.p.records()).unwrap();
        let mut s = Sweeper::default();
        assert!(w.pass(&mut s).is_empty());
        assert!(w.p.records().join(format!("{}.json", rel(2))).exists());
    }

    #[test_id(t53ort8)]
    #[test]
    fn a_retired_worktrees_directory_is_reclaimed_once_and_not_named_again() {
        let w = World::unarchived(1);
        let name = format!("{}sp-gone", archive::prefix(&w.p.worktree_root));
        let gone = format!("{name}/s.jsonl");
        std::fs::create_dir_all(w.source(&name)).unwrap();
        append(&w.source(&gone), "{}\n");
        age(&w.source(&gone), 10 * DAY);
        let mut s = Sweeper::default();
        assert!(w.pass(&mut s).contains(&gone));
        w.pass(&mut s);
        assert!(!w.source(&name).exists(), "reclaimed once stored");
        assert!(s.observe(&w.p).unwrap().dirs.is_empty());
        assert_eq!(w.archived_bytes(&gone), 3, "its row stays");
    }

    #[test_id(t7abofl)]
    #[test]
    fn a_write_in_a_directory_made_after_the_start_reaches_the_log_the_task_declares() {
        let (w, mut s) = World::archived(3);
        std::fs::create_dir_all(w.source("-made")).unwrap();
        append(&w.source("-made/a.jsonl"), "{}\n");
        assert_eq!(w.pass(&mut s), ["-made/a.jsonl"]);
        append(&w.source("-made/a.jsonl"), "{}\n");
        w.await_heard("-made/a.jsonl");
    }

    #[test_id(ty2kswx)]
    #[test]
    fn an_old_transcript_heard_but_not_yet_passed_when_the_runtime_stops_is_stored_after_the_start()
    {
        let (w, s) = World::archived(3);
        append(&w.source(&rel(2)), "{}\n");
        w.await_heard(&rel(2));
        drop(s);
        assert_eq!(w.pass(&mut Sweeper::default()), [rel(2)]);
    }

    #[test_id(tsokgu4)]
    #[test]
    fn an_old_session_resumed_is_followed_into_its_subagents() {
        let (w, mut s) = World::archived(3);
        let agent = "-d-e/00002/subagents/agent.jsonl";
        append(&w.source(&rel(2)), "{}\n");
        assert_eq!(w.pass(&mut s), [rel(2)]);
        append(&w.source(agent), "{}\n");
        assert_eq!(w.pass(&mut s), [agent]);
    }

    #[test_id(tndv8c3)]
    #[test]
    fn a_watch_that_lost_events_compares_every_source_again() {
        let (w, mut s) = World::archived(3);
        let link = w._tmp.path().join("elsewhere");
        std::fs::hard_link(w.source(&rel(2)), &link).unwrap();
        append(&link, "{}\n");
        assert!(w.pass(&mut s).is_empty(), "nothing was heard");
        s.lose_events();
        assert_eq!(w.pass(&mut s), [rel(2)]);
    }

    #[test_id(t18xx5e)]
    #[test]
    fn a_retired_directory_with_transcripts_beyond_this_pass_is_not_named_for_reclaim() {
        let w = World::unarchived(1);
        let name = format!("{}sp-gone", archive::prefix(&w.p.worktree_root));
        std::fs::create_dir_all(w.source(&name)).unwrap();
        for i in 0..task::PASS_MAX + 5 {
            let file = w.source(&format!("{name}/{i:04}.jsonl"));
            append(&file, "{}\n");
            age(&file, 10 * DAY);
        }
        let mut s = Sweeper::default();
        let snapshot = s.observe(&w.p).unwrap();
        assert!(snapshot.dirs.is_empty(), "{:?}", snapshot.dirs);
        while !w.pass(&mut s).is_empty() {}
        w.pass(&mut s);
        assert!(
            !w.source(&name).exists(),
            "reclaimed once every one is stored"
        );
    }
}
