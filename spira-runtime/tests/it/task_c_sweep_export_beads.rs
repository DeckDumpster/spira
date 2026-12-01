//! T1–T6 for `sweep.export_beads`, from the Acceptance section of
//! `wiki/projects/spira/designs/tasks/sweep-export-beads.md`. Red until the task is ported.

use spira_runtime::tasks::b::kit::{names, testing as t, Input};
use spira_runtime::tasks::c::sweep_export_beads::{self as task, Carry, Dump, ExportRender, Phase, Render, Snapshot, SweepExportBeads as H};

const SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "21600"), ("SPIRA_EXPORT_GIT_RETRY_WAIT", "10")];
const TICK: u64 = 21_600_000;

fn dump(ids: &[&str], mirrored_count: usize) -> Dump {
    Dump { content: ids.iter().map(|id| serde_json::json!({"id": id, "title": format!("bead {id}")})).collect(), mirrored_count, ..Dump::default() }
}

fn seen(ids: &[&str], mirrored_count: usize, mirror_sha: &str) -> Snapshot {
    task::probed(dump(ids, mirrored_count), mirror_sha.into(), String::new(), &ExportRender::default())
}

/// A probe whose render is byte-equal to what is mirrored now: the probe reports the sha256 of the
/// mirror's bytes, so an unchanged mirror carries the sha of this very render.
fn current(ids: &[&str], mirrored_count: usize) -> Snapshot {
    let mut s = seen(ids, mirrored_count, "");
    s.mirror_bytes_sha = s.render_sha.clone();
    Snapshot { committed: true, manifest_agrees: true, ..s }
}

fn json(s: &Snapshot) -> String {
    serde_json::to_string(s).unwrap()
}

#[test_id(tsex5s5)]
#[test]
fn t1_registered_boots_and_arms_a_6h_tick() {
    t::t1_registered_and_boots::<H>(SET, TICK);
}

#[test_id(tga32yt)]
#[test]
fn t2_a_render_identical_to_the_mirror_touches_and_commits_nothing() {
    let h = t::handler::<H>(SET);
    let unchanged = current(&["sp-a", "sp-b"], 2);
    let (_, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(unchanged.clone()), TICK).unwrap();
    assert_eq!(names(&acts), [task::TOUCH], "an unchanged pass bumps the mirror's mtime only");
    let mut rig = t::rig::<H>(1, SET, &json(&unchanged));
    t::assert_ported(&rig, task::STREAM);
    rig.advance(TICK).unwrap();
    assert!(rig.requested().iter().all(|q| q.name == task::OBSERVE || q.name == task::TOUCH), "{:?}", rig.requested());
}

#[test_id(ttqpf6t)]
#[test]
fn an_unchanged_pass_touches_the_mirror_and_commits_nothing() {
    let mut rig = t::rig::<H>(1, SET, &json(&current(&["sp-a"], 1))).double(task::TOUCH, |_| Ok("touched".into()));
    rig.advance(TICK).unwrap();
    let warm = rig.journal.commits().len();
    let touches = |r: &runtime::taskrig::TaskRig| r.requested().iter().filter(|q| q.name == task::TOUCH && !q.journaled).count();
    let before = touches(&rig);
    rig.advance(2 * TICK).unwrap();
    assert_eq!(touches(&rig), before + 2, "each unchanged tick still bumps the mirror: {:?}", rig.requested());
    assert_eq!(rig.journal.commits().split_off(warm), vec![]);
}

#[test_id(tukzr9y)]
#[test]
fn t3_rendered_written_committed_published_and_publish_before_committed_is_refused() {
    let h = t::handler::<H>(SET);
    let at = |phase| Carry { phase, sha: Some("s1".into()), ..Carry::default() };
    let ok = |e: &str| Input::Outcome { effect: e.into(), ok: true, body: "s1".into() };
    let (c, acts) = task::decide(&h.cfg, &at(Phase::Rendered), &ok(task::WRITE), TICK).unwrap();
    assert_eq!((c.phase, names(&acts)), (Phase::Written, vec![task::COMMIT]));
    let (c, acts) = task::decide(&h.cfg, &c, &ok(task::COMMIT), TICK).unwrap();
    assert_eq!((c.phase, names(&acts)), (Phase::Committed, vec![task::PUBLISH]));
    let (c, _) = task::decide(&h.cfg, &c, &ok(task::PUBLISH), TICK).unwrap();
    assert_eq!(c.phase, Phase::Published);
    let refused = task::decide(&h.cfg, &at(Phase::Written), &ok(task::PUBLISH), TICK).unwrap_err();
    assert!(refused.contains("written"), "{refused}");
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(seen(&[], 10, "x")), TICK).unwrap();
    assert_eq!((c.phase, c.refused.as_deref(), acts.len()), (Phase::Refused, Some("no-sp"), 0));
}

#[test_id(t2yxn2b)]
#[test]
fn t4_its_effects_are_runnable_and_the_module_spawns_no_spira_lc_or_python3() {
    let sim = sim::doubles::service().names();
    t::t4_runnable::<H>(include_str!("../../src/tasks/c/sweep_export_beads.rs"), &sim.iter().map(String::as_str).collect::<Vec<_>>());
}

#[test_id(t24uery)]
#[test]
fn t5_a_changed_dump_writes_sorted_by_id_and_a_half_shrink_refuses() {
    let h = t::handler::<H>(SET);
    let changed = dump(&["sp-b", "sp-a", "sp-c"], 2);
    let rendered = task::render(&changed).unwrap();
    let lines: Vec<&str> = rendered.text.lines().filter(|l| l.contains("\"id\"")).collect();
    assert!(lines.len() == 3 && lines[0].contains("sp-a") && lines[2].contains("sp-c"), "sorted by id: {lines:?}");
    let (_, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(seen(&["sp-b", "sp-a", "sp-c"], 2, "old")), TICK).unwrap();
    assert_eq!((names(&acts), acts[0].input.as_str()), (vec![task::WRITE], rendered.sha.as_str()));
    assert_eq!(task::render(&dump(&["sp-a"], 10)).unwrap_err(), "shrink");
    assert_eq!(task::render(&dump(&[], 0)).unwrap_err(), "no-sp");
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(seen(&["sp-a"], 10, "old")), TICK).unwrap();
    assert_eq!((c.refused.as_deref(), acts.len()), (Some("shrink"), 0));
}

/// A store of `beads` lifecycle rows, each with content. `retitled` is what `--changed-after`
/// names (with the new title) and `moved` what `event-seq --since` names (with the new state).
#[derive(Default)]
struct Store {
    calls: std::sync::Mutex<Vec<Vec<String>>>,
    beads: usize,
    retitled: Vec<(String, String)>,
    moved: Vec<(String, String)>,
    /// Ids with no content row, and ids with no lifecycle row: a read by id leaves them out.
    gone: Vec<String>,
    stateless: Vec<String>,
    head: u64,
    /// A window of more seconds, or a slice of more revisions, is cut at the request deadline.
    cut_over: Option<(i64, u64)>,
}

impl Store {
    fn new(beads: usize) -> Self {
        Store { beads, head: 7, ..Store::default() }
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().unwrap().clone()
    }

    fn row(&self, id: &str) -> String {
        let title = self.retitled.iter().find(|(i, _)| i == id).map_or_else(|| format!("bead {id}"), |(_, t)| t.clone());
        // Keys out of order, a float and non-ASCII text: the mirror must give each back as it was.
        serde_json::json!({"id": id, "title": title, "metadata": {"z": 0.1, "a": "\u{e9}\u{1f600}"}, "comment_count": 0}).to_string()
    }

    fn state(&self, id: &str) -> String {
        let state = self.moved.iter().find(|(i, _)| i == id).map_or("OPEN", |(_, s)| s.as_str());
        format!("{{\"bead_id\":\"{id}\",\"state\":\"{state}\"}}")
    }
}

impl Store {
    fn cuts(&self, argv: &[&str]) -> bool {
        use spira_runtime::tasks::c::sweep_archive::archive::parse_ts;
        let Some((secs, revs)) = self.cut_over else { return false };
        match argv {
            ["content", "list", "--changed-after", a, "--changed-before", b, ..] => parse_ts(b).unwrap() - parse_ts(a).unwrap() > secs,
            ["content", "list", "--changed-after", a, ..] => spira_runtime::tasks::c::mail_tidy::wall_secs() as i64 - parse_ts(a).unwrap() > secs,
            ["event-seq", "--since", a, "--through", b] => b.parse::<u64>().unwrap() - a.parse::<u64>().unwrap() > revs,
            _ => false,
        }
    }
}

impl spira_store::lc_call::Transport for Store {
    fn exchange(&self, argv: &[String], _stdin: Option<&str>, _d: std::time::Duration) -> Result<spira_store::lc_call::Reply, String> {
        self.calls.lock().unwrap().push(argv.to_vec());
        if self.cuts(&argv.iter().map(String::as_str).collect::<Vec<_>>()) {
            return Ok(spira_store::lc_call::Reply { code: 2, out: String::new(), err: "cannot tell: deadline".into(), read_ended: false });
        }
        let out = match argv.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["list", "--bare", "--ids", ids] => format!("[{}]", ids.split(',').filter(|i| !self.stateless.iter().any(|s| s == i)).map(|i| self.state(i)).collect::<Vec<_>>().join(",")),
            ["list", "--bare", rest @ ..] => {
                let (after, limit) = match rest {
                    ["--after", a, "--limit", l] => (Some(*a), l.parse::<usize>().unwrap()),
                    ["--limit", l] => (None, l.parse::<usize>().unwrap()),
                    other => panic!("unexpected list args {other:?}"),
                };
                let rows: Vec<String> = (0..self.beads).map(|n| format!("sp-{n:05}")).filter(|id| after.is_none_or(|a| id.as_str() > a) && !self.stateless.contains(id)).take(limit).map(|id| self.state(&id)).collect();
                format!("[{}]", rows.join(","))
            }
            ["event-seq", "--head"] => format!("{{\"seq\":{},\"keys\":[]}}", self.head),
            ["event-seq", "--since", _, "--through", through] => serde_json::json!({"seq": through.parse::<u64>().unwrap(), "keys": self.moved.iter().map(|(i, _)| i).collect::<Vec<_>>()}).to_string(),
            ["content", "list", "--changed-after", _, "--brief", "--all", "--limit", "0", "--json"] | ["content", "list", "--changed-after", _, "--changed-before", _, "--brief", "--all", "--limit", "0", "--json"] => format!("[{}]", self.retitled.iter().map(|(i, _)| self.row(i)).collect::<Vec<_>>().join(",")),
            ["content", "list", "--id", ids, "--all", "--limit", "0", "--json"] => format!("[{}]", ids.split(',').filter(|i| !self.gone.iter().any(|g| g == i)).map(|i| self.row(i)).collect::<Vec<_>>().join(",")),
            ["content", "memories", ..] => "{}".into(),
            _ => String::new(),
        };
        Ok(spira_store::lc_call::Reply { code: 0, out, err: String::new(), read_ended: false })
    }
}

/// One probe of `store` against `wiki`, from the cursors in `input`.
fn probe_of(store: &std::sync::Arc<Store>, wiki: &testkit::TempDir, held: &ExportRender, input: &str) -> Snapshot {
    let lc = spira_store::lc_call::LcClient::over(store.clone(), true);
    serde_json::from_str(&task::observe(&lc, &Git::absent(), wiki.path().to_str().unwrap(), held, input).unwrap()).unwrap()
}

#[test_id(t8lv1ej)]
#[test]
fn the_probe_reads_content_in_bounded_id_chunks_never_one_whole_store_dump() {
    let wiki = testkit::TempDir::new("export-beads-chunks");
    let store = std::sync::Arc::new(Store::new(2 * task::CONTENT_CHUNK + 1));
    let lc = spira_store::lc_call::LcClient::over(store.clone(), true);
    let held = ExportRender::default();
    let snap: Snapshot = serde_json::from_str(&task::observe(&lc, &Git::absent(), wiki.path().to_str().unwrap(), &held, "").unwrap()).unwrap();
    assert_eq!(snap.render_beads, 2 * task::CONTENT_CHUNK + 1, "every bead is still read");
    let content_lists: Vec<Vec<String>> = store.calls.lock().unwrap().iter().filter(|a| a.starts_with(&["content".into(), "list".into()])).cloned().collect();
    assert_eq!(content_lists.len(), 3);
    for call in &content_lists {
        assert_eq!(call[2], "--id", "{call:?}");
        assert!(call[3].split(',').count() <= task::CONTENT_CHUNK, "a chunk is bounded");
    }
}

fn mirrored_wiki(tag: &str, lines: &[String]) -> testkit::TempDir {
    let wiki = testkit::TempDir::new(tag);
    let out = wiki.path().join(task::REL);
    std::fs::create_dir_all(out.parent().unwrap()).unwrap();
    std::fs::write(out, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    wiki
}

fn bead_line(id: &str) -> String {
    format!("{{\"id\":\"{id}\",\"lifecycle_state\":\"\"}}")
}

#[test_id(ts0xo9x)]
#[test]
fn a_mirrored_bead_without_a_lifecycle_row_is_still_read() {
    let memory = r#"{"_type":"memory","key":"k","value":"v"}"#.to_string();
    let wiki = mirrored_wiki("export-beads-union", &[bead_line("sp-zz001"), bead_line("sp-zz002"), memory]);
    let store = std::sync::Arc::new(Store::new(3));
    let lc = spira_store::lc_call::LcClient::over(store.clone(), true);
    let held = ExportRender::default();
    let snap: Snapshot = serde_json::from_str(&task::observe(&lc, &Git::absent(), wiki.path().to_str().unwrap(), &held, "").unwrap()).unwrap();
    let ids: Vec<String> = held.get(&snap.render_sha).unwrap().text.lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(ids, ["sp-00000", "sp-00001", "sp-00002", "sp-zz001", "sp-zz002"]);
    assert_eq!(snap.mirrored_count, 2);
    let calls = store.calls.lock().unwrap().clone();
    assert!(calls.iter().filter(|a| a.starts_with(&["content".into(), "list".into()])).all(|a| a[3].split(',').count() <= task::CONTENT_CHUNK), "{calls:?}");
}

#[test_id(txfzk2t)]
#[test]
fn a_mirror_over_twice_the_lifecycle_store_is_rewritten_not_refused_as_a_shrink() {
    let n = task::CONTENT_CHUNK;
    let lines: Vec<String> = (0..2 * n + 1).map(|i| bead_line(&format!("sp-{i:05}"))).collect();
    let wiki = mirrored_wiki("export-beads-outgrown", &lines);
    let store = std::sync::Arc::new(Store::new(n));
    let lc = spira_store::lc_call::LcClient::over(store.clone(), true);
    let held = ExportRender::default();
    let snap: Snapshot = serde_json::from_str(&task::observe(&lc, &Git::absent(), wiki.path().to_str().unwrap(), &held, "").unwrap()).unwrap();
    let h = t::handler::<H>(SET);
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap.clone()), TICK).unwrap();
    assert_eq!((c.refused.as_deref(), names(&acts)), (None, vec![task::WRITE]));
    assert_eq!(snap.render_beads, 2 * n + 1, "a bead in both sources is read once");
    let calls = store.calls.lock().unwrap().clone();
    assert!(calls.iter().filter(|a| a.starts_with(&["content".into(), "list".into()])).all(|a| a[3].split(',').count() <= n), "{calls:?}");
}

#[test_id(t7pjl81)]
#[test]
fn an_unreadable_mirror_fails_the_probe_instead_of_reading_as_empty() {
    let wiki = testkit::TempDir::new("export-beads-unreadable");
    std::fs::create_dir_all(wiki.path().join(task::REL)).unwrap();
    let lc = spira_store::lc_call::LcClient::over(std::sync::Arc::new(Store::new(3)), true);
    let err = task::observe(&lc, &Git::absent(), wiki.path().to_str().unwrap(), &ExportRender::default(), "").unwrap_err();
    assert!(err.contains(task::REL), "{err}");
}

#[test_id(t82aaq3)]
#[test]
fn the_lifecycle_store_is_read_as_cursor_pages() {
    let wiki = testkit::TempDir::new("export-beads-pages");
    let store = std::sync::Arc::new(Store::new(2 * 1000 + 1));
    let lc = spira_store::lc_call::LcClient::over(store.clone(), true);
    let held = ExportRender::default();
    let snap: Snapshot = serde_json::from_str(&task::observe(&lc, &Git::absent(), wiki.path().to_str().unwrap(), &held, "").unwrap()).unwrap();
    assert_eq!(snap.lifecycle.len(), 2001);
    let calls = store.calls.lock().unwrap().clone();
    let lists: Vec<&Vec<String>> = calls.iter().filter(|a| a[0] == "list").collect();
    assert_eq!(lists.len(), 3, "{lists:?}");
    assert!(lists.iter().all(|a| a.ends_with(&["--limit".into(), "1000".into()])), "{lists:?}");
    assert_eq!(lists[0], &["list", "--bare", "--limit", "1000"]);
    assert_eq!(lists[1][2..4], ["--after".to_string(), "sp-00999".to_string()]);
    assert_eq!(lists[2][2..4], ["--after".to_string(), "sp-01999".to_string()]);
}

use runtime::taskrig::TaskRig;
use spira_runtime::tasks::a::kit;
use spira_runtime::tasks::b::kit::FIRE;

/// A render written to the mirror whose commit failed; the next world finds the mirror equal to it.
fn written_but_uncommitted() -> TaskRig {
    let ids = ["sp-a", "sp-b"];
    let mut r = TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, kit::cycling(vec![seen(&ids, 2, ""), current(&ids, 2)], 1))
        .double(task::WRITE, |sha| Ok(sha.to_string()))
        .double(task::COMMIT, |_| Err("index.lock exists".into()));
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    r
}

#[test_id(tpgqmhk)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = kit::assert_kept_as_rows(&written_but_uncommitted(), task::NAME);
    for key in ["phase", "sha", "refused", "seq", "changed_after", "mirror_sha", "next_seq", "next_changed_after", "published_at"] {
        assert!(rows.iter().any(|k| k == key), "{key} in {rows:?}");
    }
}

#[test_id(tmxzknp)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_an_unstopped_run(written_but_uncommitted, || t::handler::<H>(SET).registration(), task::STREAM, runtime::event::EventKind::new(task::TICK, FIRE));
}

/// A world whose boot pass at `at` writes, commits and publishes a changed render.
fn published_at(at: u64) -> TaskRig {
    let mut r = TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, kit::cycling(vec![seen(&["sp-a", "sp-b"], 2, "old")], 1))
        .double(task::WRITE, |sha| Ok(sha.to_string()))
        .double(task::COMMIT, |sha| Ok(sha.to_string()))
        .double(task::PUBLISH, |sha| Ok(sha.to_string()));
    r.clock.advance_to(at);
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    assert_eq!(t::recorded::<H>(&r).unwrap().phase, Phase::Published);
    r
}

/// A restart, and the boot tick the new process is handed.
fn restarted(r: &mut TaskRig) {
    r.reopen(t::handler::<H>(SET).registration()).unwrap();
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
}

#[test_id(txei7w1)]
#[test]
fn a_restart_after_a_published_pass_waits_for_the_cadence() {
    const P: u64 = 5_000;
    let mut r = published_at(P);
    r.advance(3_600_000).unwrap();
    let mark = r.requested().len();
    restarted(&mut r);
    assert_eq!(r.requested()[mark..], [], "a restart inside the cadence asks for nothing");
    assert_eq!(r.engine().next_timer_at(), Some(P + TICK));
    r.advance(P + TICK - r.now()).unwrap();
    assert_eq!(r.requested()[mark..].iter().filter(|q| q.name == task::OBSERVE).count(), 1);
}

#[test_id(tgzd7i8)]
#[test]
fn a_restart_with_a_pass_unfinished_probes_at_once() {
    let mut r = written_but_uncommitted();
    r.advance(3_600_000).unwrap();
    let (mark, now) = (r.requested().len(), r.now());
    restarted(&mut r);
    assert!(r.requested()[mark..].iter().any(|q| q.name == task::OBSERVE && q.at == now), "{:?}", &r.requested()[mark..]);
}

#[test_id(tmbq3ya)]
#[test]
fn a_pass_left_unfinished_after_an_earlier_publish_probes_at_once() {
    let renders = vec![seen(&["sp-a", "sp-b"], 2, "old"), seen(&["sp-a", "sp-c"], 2, "old")];
    let commits = std::sync::atomic::AtomicUsize::new(0);
    let mut r = TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, kit::cycling(renders, 1))
        .double(task::WRITE, |sha| Ok(sha.to_string()))
        .double(task::COMMIT, move |sha| match commits.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => Ok(sha.to_string()),
            _ => Err("index.lock exists".into()),
        })
        .double(task::PUBLISH, |sha| Ok(sha.to_string()));
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    r.advance(3_600_000).unwrap();
    r.tick(stream, runtime::event::EventKind::new(task::TICK, FIRE)).unwrap();
    let carry = t::recorded::<H>(&r).unwrap();
    assert_eq!((carry.phase, carry.published_at), (Phase::Written, Some(0)));
    let (mark, now) = (r.requested().len(), r.now());
    restarted(&mut r);
    assert!(r.requested()[mark..].iter().any(|q| q.name == task::OBSERVE && q.at == now), "{:?}", &r.requested()[mark..]);
}

#[test_id(to9lba0)]
#[test]
fn a_restart_with_a_recorded_pass_in_the_future_waits_at_most_one_cadence() {
    let mut r = published_at(3 * TICK);
    // The wall clock stepped back across the restart.
    r.clock = runtime::ports::VirtualClock::new(1_000);
    let mark = r.requested().len();
    restarted(&mut r);
    assert_eq!(r.requested()[mark..], []);
    assert_eq!(r.engine().next_timer_at(), Some(1_000 + TICK));
}

fn lc_double() -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::over(std::sync::Arc::new(Store::new(0)), true)
}

const WRITE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

#[test_id(trodjlz)]
#[test]
fn a_170_mb_render_is_written_inside_its_deadline_and_never_recorded() {
    let line = format!("{{\"description\":\"{}\",\"id\":\"sp-big\"}}\n", "x".repeat(4096));
    let beads = 170_000_000 / line.len() + 1;
    let render = std::sync::Arc::new(Render::new(line.repeat(beads), beads, "2026-01-02T03:04:05Z".into()));
    assert!(render.text.len() >= 170_000_000);
    let held = std::sync::Arc::new(ExportRender::default());
    held.hold((*render).clone());
    let wiki = testkit::TempDir::new("export-beads-big");
    let root = wiki.path().to_str().unwrap().to_string();
    let answered = std::sync::Arc::new(std::sync::Mutex::new(None));
    let snap = Snapshot { render_sha: render.sha.clone(), render_beads: beads, mirror_bytes_sha: "old".into(), ..Snapshot::default() };
    let (writes, kept) = (held.clone(), answered.clone());
    let mut r = TaskRig::new(1, t::handler::<H>(SET).registration()).unwrap().double(task::OBSERVE, kit::cycling(vec![snap], 1)).double(task::WRITE, move |input| {
        let (done, returned) = std::sync::mpsc::channel();
        let (root, writes, sha) = (root.clone(), writes.clone(), input.to_string());
        std::thread::spawn(move || done.send(task::write(&lc_double(), &root, &writes, &sha, 0)));
        let answer = returned.recv_timeout(WRITE_DEADLINE).unwrap_or_else(|e| Err(format!("the write was cut at its Act deadline: {e}"))); // clock-safe: the effect's own cutoff; the write's return is the signal waited on
        *kept.lock().unwrap() = Some(answer.clone());
        answer
    });
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();

    let inputs: Vec<usize> = r.requested().iter().filter(|q| q.name == task::WRITE).map(|q| q.input.len()).collect();
    assert_eq!(inputs, [64], "the WRITE input's length: the sha, not the render");
    assert!(r.requested().iter().any(|q| q.name == task::WRITE && q.input == render.sha));
    let biggest = r.journaled().iter().map(|e| e.kind.body.len()).max().unwrap();
    assert!(biggest <= 4096, "a journaled body of {biggest} bytes");
    assert_eq!(answered.lock().unwrap().clone().expect("the real write ran"), Ok(render.sha.clone()));
    assert!(std::fs::read(wiki.path().join(task::REL)).unwrap() == render.text.as_bytes(), "the mirror differs from the render");
    let manifest = std::fs::read_to_string(wiki.path().join(task::MANIFEST)).unwrap();
    assert!(manifest.contains(&format!("{beads} beads, newest created 2026-01-02T03:04:05Z.")), "{manifest}");
    assert!(held.get(&render.sha).is_none(), "a written render is dropped");
}

#[test_id(tsbg67m)]
#[test]
fn the_manifest_names_the_newest_created_bead_of_the_probed_render() {
    let mut d = dump(&["sp-a", "sp-b"], 0);
    d.content[0]["created_at"] = "2026-03-01T00:00:00Z".into();
    d.content[1]["created_at"] = "2026-02-01T00:00:00Z".into();
    let held = ExportRender::default();
    let snap = task::probed(d, String::new(), String::new(), &held);
    assert_eq!((snap.render_beads, snap.newest.as_str()), (2, "2026-03-01T00:00:00Z"));
    let wiki = testkit::TempDir::new("export-beads-newest");
    task::write(&lc_double(), wiki.path().to_str().unwrap(), &held, &snap.render_sha, 0).unwrap();
    let manifest = std::fs::read_to_string(wiki.path().join(task::MANIFEST)).unwrap();
    assert!(manifest.contains("2 beads, newest created 2026-03-01T00:00:00Z."), "{manifest}");
}

#[test_id(tllqky4)]
#[test]
fn a_render_that_is_not_held_is_refused_by_name_and_nothing_is_written() {
    let held = ExportRender::default();
    held.hold(Render::new("another\n".into(), 1, String::new()));
    let wiki = testkit::TempDir::new("export-beads-unheld");
    let err = task::write(&lc_double(), wiki.path().to_str().unwrap(), &held, "feed", 0).unwrap_err();
    assert_eq!(err, "render feed is not held; the next tick renders again");
    assert_eq!(std::fs::read_dir(wiki.path()).unwrap().count(), 0);
}

/// A world whose probe renders `sp-a` and `sp-b` against the mirror on disk, and whose WRITE is
/// the real one on the same holder.
#[derive(Clone)]
struct Mirror {
    wiki: std::sync::Arc<testkit::TempDir>,
    held: std::sync::Arc<ExportRender>,
}

impl Mirror {
    fn new(tag: &str) -> Self {
        Mirror { wiki: std::sync::Arc::new(testkit::TempDir::new(tag)), held: Default::default() }
    }

    fn root(&self) -> String {
        self.wiki.path().to_str().unwrap().to_string()
    }

    fn probe(&self) -> Snapshot {
        let on_disk = std::fs::read(self.wiki.path().join(task::REL)).map(|b| task::sha_hex(&b)).unwrap_or_default();
        task::probed(dump(&["sp-a", "sp-b"], 0), on_disk, String::new(), &self.held)
    }

    fn write(&self, sha: &str) -> Result<String, String> {
        task::write(&lc_double(), &self.root(), &self.held, sha, 0)
    }

    fn rig(&self) -> TaskRig {
        let (probe, write) = (self.clone(), self.clone());
        TaskRig::new(1, t::handler::<H>(SET).registration()).unwrap().double(task::OBSERVE, move |_| Ok(json(&probe.probe()))).double(task::WRITE, move |sha| write.write(sha)).double(task::COMMIT, |sha| Ok(sha.to_string())).double(task::PUBLISH, |sha| Ok(sha.to_string()))
    }
}

/// The first WRITE is never answered and times out; `meanwhile` is what its abandoned runner does.
fn next_tick_after_a_timed_out_write(mirror: &Mirror, meanwhile: impl FnOnce(&str)) -> TaskRig {
    let mut r = mirror.rig().hanging(task::WRITE);
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    r.advance(30_000).unwrap();
    assert!(r.journaled().iter().any(|e| e.kind.tag == runtime::event::EFFECT_TIMED_OUT), "the hung write times out at its deadline");
    meanwhile(&r.requested().iter().find(|q| q.name == task::WRITE).unwrap().input.clone());
    r.reopen(t::handler::<H>(SET).registration()).unwrap();
    r.tick(stream, runtime::event::EventKind::new(task::TICK, FIRE)).unwrap();
    r
}

fn assert_finished(mirror: &Mirror, r: &TaskRig) {
    t::assert_ported(r, task::STREAM);
    let asked: Vec<&str> = r.requested().iter().map(|q| q.name.as_str()).filter(|n| *n != task::OBSERVE).collect();
    assert_eq!(asked, [task::WRITE, task::WRITE, task::COMMIT, task::PUBLISH]);
    assert_eq!(t::recorded::<H>(r).unwrap().phase, Phase::Published);
    let written = std::fs::read(mirror.wiki.path().join(task::REL)).unwrap();
    assert_eq!(Some(task::sha_hex(&written)), t::recorded::<H>(r).unwrap().sha);
}

#[test_id(tbh6egj)]
#[test]
fn a_timed_out_write_is_asked_again_on_the_next_tick_and_reaches_published() {
    let mirror = Mirror::new("export-beads-timeout");
    let r = next_tick_after_a_timed_out_write(&mirror, |_| {});
    assert_finished(&mirror, &r);
}

#[test_id(tp1gbkt)]
#[test]
fn a_timed_out_write_that_finished_late_is_still_written_committed_and_published() {
    let mirror = Mirror::new("export-beads-late");
    let r = next_tick_after_a_timed_out_write(&mirror, |sha| {
        mirror.write(sha).unwrap();
    });
    assert_finished(&mirror, &r);
}

#[test_id(tlwugpg)]
#[test]
fn a_failed_write_keeps_its_render_for_the_retry() {
    let mirror = Mirror::new("export-beads-failed");
    let sha = mirror.probe().render_sha;
    let out = mirror.wiki.path().join(task::REL);
    std::fs::create_dir_all(out.join("in-the-way")).unwrap();
    mirror.write(&sha).unwrap_err();
    std::fs::remove_dir_all(&out).unwrap();
    assert_eq!(mirror.write(&sha), Ok(sha));
}

#[test_id(toeaq0c)]
#[test]
fn an_older_writes_release_keeps_the_render_a_later_probe_left() {
    let held = ExportRender::default();
    let later = Render::new("later\n".into(), 1, String::new());
    held.hold(later.clone());
    held.release("an older sha");
    assert!(held.get(&later.sha).is_some());
}

#[test_id(ttmmk1e)]
#[test]
fn a_refused_render_and_an_unchanged_passs_touch_each_drop_the_held_render() {
    let mirror = Mirror::new("export-beads-drop");
    let sha = mirror.probe().render_sha;
    assert!(mirror.held.get(&sha).is_some());
    task::probed(dump(&[], 0), String::new(), String::new(), &mirror.held);
    assert!(mirror.held.get(&sha).is_none(), "a refusal drops it");
    mirror.probe();
    mirror.write(&sha).unwrap();
    mirror.probe();
    assert!(mirror.held.get(&sha).is_some());
    task::touch(&mirror.root(), &mirror.held).unwrap();
    assert!(mirror.held.get(&sha).is_none(), "touch drops it");
}

/// A wiki whose mirror the full read of `store` wrote.
fn fully_mirrored(tag: &str, store: Store) -> testkit::TempDir {
    let wiki = testkit::TempDir::new(tag);
    remirror(&wiki, store);
    wiki
}

fn remirror(wiki: &testkit::TempDir, store: Store) {
    let held = ExportRender::default();
    let snap = probe_of(&std::sync::Arc::new(store), wiki, &held, "");
    task::write(&lc_double(), wiki.path().to_str().unwrap(), &held, &snap.render_sha, 0).unwrap();
}

const CURSOR: &str = r#"{"seq":5,"changed_after":"2026-01-02T03:04:05Z"}"#;

fn asked<'a>(calls: &'a [Vec<String>], head: &[&str]) -> Vec<&'a Vec<String>> {
    calls.iter().filter(|a| a.len() >= head.len() && a.iter().zip(head).all(|(x, y)| x == y)).collect()
}

fn mirror_of(wiki: &testkit::TempDir) -> String {
    std::fs::read_to_string(wiki.path().join(task::REL)).unwrap()
}

/// The lines of `render` that differ from `mirror`'s, both of the same length.
fn changed_lines(mirror: &str, render: &str) -> Vec<String> {
    assert_eq!(mirror.lines().count(), render.lines().count(), "{render}");
    mirror.lines().zip(render.lines()).filter(|(a, b)| a != b).map(|(_, b)| b.to_string()).collect()
}

#[test_id(t5ft7fk)]
#[test]
fn a_pass_after_no_change_hydrates_nothing_and_only_touches() {
    let wiki = fully_mirrored("export-beads-quiet", Store::new(3));
    let store = std::sync::Arc::new(Store::new(3));
    let snap = probe_of(&store, &wiki, &ExportRender::default(), CURSOR);
    let calls = store.calls();
    assert!(asked(&calls, &["content", "list", "--id"]).is_empty() && asked(&calls, &["list"]).is_empty(), "{calls:?}");
    assert_eq!(asked(&calls, &["content", "list", "--changed-after"])[0][3], "2026-01-02T03:04:05Z");
    assert_eq!(asked(&calls, &["event-seq", "--since"]), [&["event-seq", "--since", "5", "--through", "7"].map(String::from).to_vec()]);
    assert_eq!(snap.render_sha, snap.mirror_bytes_sha);
    assert_eq!((snap.content_read, snap.lifecycle_read, snap.seq), (0, 0, Some(7)));
    let h = t::handler::<H>(SET);
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap.clone()), TICK).unwrap();
    assert_eq!(names(&acts), [task::TOUCH]);
    assert_eq!((c.seq, c.changed_after), (snap.seq, snap.changed_after), "the mirror holds this render");
}

#[test_id(tqbjp52)]
#[test]
fn a_pass_after_one_content_change_hydrates_that_one_bead() {
    let wiki = fully_mirrored("export-beads-retitled", Store::new(3));
    let store = std::sync::Arc::new(Store { retitled: vec![("sp-00001".into(), "renamed".into())], ..Store::new(3) });
    let held = ExportRender::default();
    let snap = probe_of(&store, &wiki, &held, CURSOR);
    let calls = store.calls();
    let hydrated = asked(&calls, &["content", "list", "--id"]);
    assert_eq!(hydrated.len(), 1, "{calls:?}");
    assert_eq!(hydrated[0][3], "sp-00001");
    assert!(asked(&calls, &["list"]).is_empty(), "{calls:?}");
    let lines = changed_lines(&mirror_of(&wiki), &held.get(&snap.render_sha).unwrap().text);
    assert!(lines.len() == 1 && lines[0].contains("\"renamed\"") && lines[0].contains("\"sp-00001\""), "{lines:?}");
    let (_, acts) = task::decide(&t::handler::<H>(SET).cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    assert_eq!(names(&acts), [task::WRITE]);
}

#[test_id(t41q5gk)]
#[test]
fn a_pass_after_one_state_change_reads_that_one_lifecycle_row() {
    let wiki = fully_mirrored("export-beads-moved", Store::new(3));
    let store = std::sync::Arc::new(Store { moved: vec![("sp-00002".into(), "WORKING".into())], ..Store::new(3) });
    let held = ExportRender::default();
    let snap = probe_of(&store, &wiki, &held, CURSOR);
    let calls = store.calls();
    assert_eq!(asked(&calls, &["list"]), [&["list", "--bare", "--ids", "sp-00002"].map(String::from).to_vec()]);
    assert!(asked(&calls, &["content", "list", "--id"]).is_empty(), "{calls:?}");
    let mirror = mirror_of(&wiki);
    let lines = changed_lines(&mirror, &held.get(&snap.render_sha).unwrap().text);
    let was = mirror.lines().find(|l| l.contains("sp-00002")).unwrap();
    assert_eq!(lines, [was.replace("\"lifecycle_state\":\"OPEN\"", "\"lifecycle_state\":\"WORKING\"")]);
}

#[test_id(t800xxa)]
#[test]
fn a_bead_new_to_the_mirror_gets_both_its_content_and_its_state_whichever_feed_names_it() {
    for (retitled, moved) in [(vec![("sp-00003".to_string(), "bead sp-00003".to_string())], vec![]), (vec![], vec![("sp-00003".to_string(), "OPEN".to_string())])] {
        let wiki = fully_mirrored("export-beads-new", Store::new(3));
        let store = std::sync::Arc::new(Store { retitled, moved, ..Store::new(4) });
        let held = ExportRender::default();
        let snap = probe_of(&store, &wiki, &held, CURSOR);
        let full = probe_of(&std::sync::Arc::new(Store::new(4)), &wiki, &ExportRender::default(), "");
        assert_eq!(snap.render_sha, full.render_sha, "{:?}", store.calls());
        assert_eq!((snap.content_read, snap.lifecycle_read), (1, 1));
    }
}

#[test_id(tmfmj0h)]
#[test]
fn an_incremental_pass_over_an_unchanged_store_renders_the_full_reads_bytes() {
    let n = task::CONTENT_CHUNK + 1;
    let wiki = fully_mirrored("export-beads-identical", Store::new(n));
    let store = std::sync::Arc::new(Store::new(n));
    let full = probe_of(&store, &wiki, &ExportRender::default(), "");
    let incremental = probe_of(&store, &wiki, &ExportRender::default(), CURSOR);
    assert_eq!(incremental.render_sha, full.render_sha);
}

#[test_id(ttwa14s)]
#[test]
fn a_cursor_over_a_mirror_that_cannot_carry_it_reads_everything() {
    let held = ExportRender::default();
    let torn = mirrored_wiki("export-beads-torn", &[bead_line("sp-00000"), "{\"id\":\"sp-00001\",\"ti".to_string()]);
    let behind = fully_mirrored("export-beads-reset", Store::new(3));
    for (wiki, head) in [(testkit::TempDir::new("export-beads-gone"), 7), (torn, 7), (behind, 4)] {
        let store = std::sync::Arc::new(Store { head, ..Store::new(3) });
        let snap = probe_of(&store, &wiki, &held, CURSOR);
        assert_eq!((snap.render_beads, snap.seq), (3, Some(head)), "{:?}", store.calls());
        assert!(snap.full_read.is_some(), "the answer says why it read everything");
        assert!(!asked(&store.calls(), &["list", "--bare", "--limit"]).is_empty(), "{:?}", store.calls());
    }
}

#[test_id(tgdzk1l)]
#[test]
fn a_stale_cursor_is_caught_up_in_hour_windows_and_bounded_event_slices() {
    use spira_runtime::tasks::c::sweep_archive::archive::{fmt_ts, parse_ts};
    let now = spira_runtime::tasks::c::mail_tidy::wall_secs() as i64;
    let since = fmt_ts(now - 11 * 3600 - 600);
    let wiki = fully_mirrored("export-beads-stale", Store::new(3));
    let head = 5 + 2 * task::EVENT_SEQ_SPAN + 3;
    let store = std::sync::Arc::new(Store { head, retitled: vec![("sp-00001".into(), "renamed".into())], ..Store::new(3) });
    let input = serde_json::json!({"seq": 5, "changed_after": since}).to_string();
    let snap = probe_of(&store, &wiki, &ExportRender::default(), &input);
    let calls = store.calls();
    let windows = asked(&calls, &["content", "list", "--changed-after"]);
    assert_eq!(windows.len(), 12, "{windows:?}");
    let mut from = since;
    for (n, call) in windows.iter().enumerate() {
        assert_eq!(call[3], from, "the windows are contiguous: {windows:?}");
        if n + 1 == windows.len() {
            assert_ne!(call[4], "--changed-before", "the last window is open: {call:?}");
        } else {
            assert_eq!(call[4], "--changed-before", "{call:?}");
            assert_eq!(parse_ts(&call[5]).unwrap() - parse_ts(&from).unwrap(), task::CHANGED_WINDOW_SECS as i64);
            from = call[5].clone();
        }
    }
    let slice = |a: u64, b: u64| ["event-seq", "--since", &a.to_string(), "--through", &b.to_string()].map(String::from).to_vec();
    let (one, two) = (5 + task::EVENT_SEQ_SPAN, 5 + 2 * task::EVENT_SEQ_SPAN);
    assert_eq!(asked(&calls, &["event-seq", "--since"]), [&slice(5, one), &slice(one, two), &slice(two, head)]);
    assert_eq!((snap.seq, snap.content_read, snap.full_read), (Some(head), 1, None));
}

#[test_id(ty93mgh)]
#[test]
fn a_cursor_years_old_still_asks_a_bounded_number_of_windows() {
    let wiki = fully_mirrored("export-beads-ancient", Store::new(3));
    let store = std::sync::Arc::new(Store::new(3));
    probe_of(&store, &wiki, &ExportRender::default(), CURSOR);
    let windows = asked(&store.calls(), &["content", "list", "--changed-after"]).len();
    assert!(windows > 1 && windows <= task::MAX_CHANGE_WINDOWS as usize, "{windows}");
}

#[test_id(tz4fqil)]
#[test]
fn a_slice_the_door_cuts_is_halved_until_it_is_answered() {
    use spira_runtime::tasks::c::sweep_archive::archive::{fmt_ts, parse_ts};
    let now = spira_runtime::tasks::c::mail_tidy::wall_secs() as i64;
    let since = fmt_ts(now - 2 * 3600 - 600);
    let wiki = fully_mirrored("export-beads-cut", Store::new(3));
    let head = 5 + task::EVENT_SEQ_SPAN;
    let (secs, revs) = (1000, task::EVENT_SEQ_SPAN / 3);
    let store = std::sync::Arc::new(Store { head, cut_over: Some((secs, revs)), moved: vec![("sp-00001".into(), "CLOSED".into())], ..Store::new(3) });
    let input = serde_json::json!({"seq": 5, "changed_after": since}).to_string();
    let snap = probe_of(&store, &wiki, &ExportRender::default(), &input);
    assert_eq!((snap.seq, snap.full_read), (Some(head), None));
    let calls = store.calls();
    let answered: Vec<Vec<&str>> = calls.iter().map(|a| a.iter().map(String::as_str).collect()).filter(|a: &Vec<&str>| !store.cuts(a)).collect();
    let (mut from, mut open) = (since, 0);
    for call in answered.iter().filter(|a| a.get(2) == Some(&"--changed-after")) {
        assert_eq!((call[3], open), (from.as_str(), 0), "the answered windows cover the span in order");
        match call[4] {
            "--changed-before" => from = call[5].to_string(),
            _ => open += 1,
        }
    }
    assert!(open == 1 && now - parse_ts(&from).unwrap() <= secs, "{from}");
    let mut at = 5;
    for call in answered.iter().filter(|a| a.starts_with(&["event-seq", "--since"])) {
        assert_eq!(call[2], at.to_string(), "{answered:?}");
        at = call[4].parse().unwrap();
    }
    assert_eq!(at, head);
}

#[test_id(twtbkqx)]
#[test]
fn a_door_that_answers_no_slice_however_narrow_fails_the_pass() {
    let wiki = fully_mirrored("export-beads-dead", Store::new(3));
    let store = std::sync::Arc::new(Store { cut_over: Some((-1, 0)), ..Store::new(3) });
    let lc = spira_store::lc_call::LcClient::over(store.clone(), true);
    let since = spira_runtime::tasks::c::sweep_archive::archive::fmt_ts(spira_runtime::tasks::c::mail_tidy::wall_secs() as i64 - 600);
    let input = serde_json::json!({"seq": 5, "changed_after": since}).to_string();
    let refused = task::observe(&lc, &Git::absent(), wiki.path().to_str().unwrap(), &ExportRender::default(), &input).unwrap_err();
    assert!(refused.contains("deadline"), "{refused}");
    assert!(store.calls().len() <= 20, "{}", store.calls().len());
}

#[test_id(tdeo6ui)]
#[test]
fn a_pass_with_no_cursor_answers_the_cursors_the_next_one_starts_from() {
    let wiki = testkit::TempDir::new("export-beads-cold");
    let store = std::sync::Arc::new(Store::new(3));
    let before = spira_runtime::tasks::c::mail_tidy::wall_secs();
    let snap = probe_of(&store, &wiki, &ExportRender::default(), "");
    let after = spira_runtime::tasks::c::mail_tidy::wall_secs();
    assert_eq!(store.calls()[0], ["event-seq", "--head"], "the head is read before the rows it covers");
    assert_eq!((snap.seq, snap.content_read, snap.lifecycle_read), (Some(7), 3, 3));
    let stamp = |secs: u64| spira_runtime::tasks::c::sweep_archive::archive::fmt_ts((secs - task::CHANGED_OVERLAP_SECS) as i64);
    let since = snap.changed_after.unwrap();
    assert!(stamp(before) <= since && since <= stamp(after), "{since}");
}

#[test_id(t0uvmgi)]
#[test]
fn the_cursors_advance_only_once_the_mirror_holds_their_render() {
    let h = t::handler::<H>(SET);
    let old = Carry { seq: Some(5), changed_after: Some("2026-01-01T00:00:00Z".into()), ..Carry::default() };
    let cursors = |c: &Carry| (c.seq, c.changed_after.clone());
    let snap = Snapshot { seq: Some(9), changed_after: Some("2026-01-02T00:00:00Z".into()), ..seen(&["sp-a"], 1, "stale") };
    let sha = snap.render_sha.clone();
    let (asked, acts) = task::decide(&h.cfg, &old, &Input::Observed(snap.clone()), TICK).unwrap();
    assert_eq!((names(&acts), cursors(&asked)), (vec![task::WRITE], cursors(&old)));
    let outcome = |ok, body: &str| Input::Outcome { effect: task::WRITE.into(), ok, body: body.into() };
    let (failed, _) = task::decide(&h.cfg, &asked, &outcome(false, "disk full"), TICK).unwrap();
    assert_eq!(cursors(&failed), cursors(&old));
    let (written, _) = task::decide(&h.cfg, &asked, &outcome(true, &sha), TICK).unwrap();
    assert_eq!(cursors(&written), (snap.seq, snap.changed_after.clone()));
    let refused = Snapshot { refused: Some("shrink".into()), ..snap };
    let (kept, _) = task::decide(&h.cfg, &old, &Input::Observed(refused), TICK).unwrap();
    assert_eq!(cursors(&kept), cursors(&old));
}

#[test_id(tvkes25)]
#[test]
fn the_next_probe_is_sent_the_committed_cursors_and_a_failed_probe_keeps_them() {
    let first = Snapshot { seq: Some(9), changed_after: Some("2026-01-02T00:00:00Z".into()), ..current(&["sp-a"], 1) };
    let (answers, sent) = (std::sync::atomic::AtomicUsize::new(0), std::sync::Arc::new(std::sync::Mutex::new(Vec::new())));
    let (heard, answer) = (sent.clone(), json(&first));
    let mut r = TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, move |input| {
            heard.lock().unwrap().push(input.to_string());
            match answers.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                0 => Ok(answer.clone()),
                _ => Err("content list failed: REQUEST-CUT".into()),
            }
        })
        .double(task::TOUCH, |_| Ok("touched".into()));
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    r.advance(TICK).unwrap();
    r.advance(TICK).unwrap();
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[0], "");
    let parsed: serde_json::Value = serde_json::from_str(&sent[1]).unwrap();
    assert_eq!(parsed, serde_json::json!({"seq": 9, "changed_after": "2026-01-02T00:00:00Z", "mirrors": [first.render_sha]}));
    assert_eq!(sent[2], sent[1]);
    let carry = t::recorded::<H>(&r).unwrap();
    assert_eq!((carry.seq, carry.changed_after), (first.seq, first.changed_after));
}

#[test_id(t2brh8l)]
#[test]
fn a_cursor_is_used_only_over_the_mirror_it_was_committed_with() {
    let wiki = fully_mirrored("export-beads-restored", Store::new(3));
    let on_disk = task::sha_hex(mirror_of(&wiki).as_bytes());
    for (mirrors, why) in [(vec![on_disk.clone()], None), (vec!["another".to_string(), on_disk], None), (vec!["a newer render".to_string()], Some("mirror-moved"))] {
        let store = std::sync::Arc::new(Store::new(3));
        let input = serde_json::json!({"seq": 5, "changed_after": "2026-01-02T03:04:05Z", "mirrors": mirrors}).to_string();
        let snap = probe_of(&store, &wiki, &ExportRender::default(), &input);
        assert_eq!(snap.full_read.as_deref(), why, "{:?}", store.calls());
    }
}

#[test_id(tmmrmfq)]
#[test]
fn a_bead_or_a_row_asked_for_and_not_answered_leaves_the_mirror_as_a_full_read_would() {
    let id = || vec!["sp-00001".to_string()];
    let moved = || vec![("sp-00001".to_string(), "OPEN".to_string())];
    for (gone, stateless) in [(id(), vec![]), (vec![], id())] {
        let wiki = fully_mirrored("export-beads-unanswered", Store::new(3));
        let store = |moved| std::sync::Arc::new(Store { moved, gone: gone.clone(), stateless: stateless.clone(), retitled: vec![("sp-00001".into(), "bead sp-00001".into())], ..Store::new(3) });
        let incremental = probe_of(&store(moved()), &wiki, &ExportRender::default(), CURSOR);
        // The full read still finds a row-less bead through its mirrored id.
        let full = probe_of(&store(vec![]), &wiki, &ExportRender::default(), "");
        assert_eq!(incremental.render_sha, full.render_sha);
        assert_ne!(incremental.render_sha, incremental.mirror_bytes_sha);
    }
}

#[test_id(t46667v)]
#[test]
fn a_changed_bead_mirrored_before_its_row_was_born_gets_its_state_though_no_event_names_it() {
    let wiki = fully_mirrored("export-beads-born-late", Store::new(3));
    remirror(&wiki, Store { stateless: vec!["sp-00001".into()], ..Store::new(3) });
    assert!(mirror_of(&wiki).lines().any(|l| l.contains("sp-00001") && l.contains("\"lifecycle_state\":\"\"")));
    let store = std::sync::Arc::new(Store { retitled: vec![("sp-00001".into(), "bead sp-00001".into())], ..Store::new(3) });
    let snap = probe_of(&store, &wiki, &ExportRender::default(), CURSOR);
    let full = probe_of(&std::sync::Arc::new(Store::new(3)), &wiki, &ExportRender::default(), "");
    assert_eq!((snap.render_sha, snap.lifecycle_read), (full.render_sha, 1), "{:?}", store.calls());
}

#[test_id(tfixjuq)]
#[test]
fn publish_never_autostashes_another_writers_files() {
    use runtime::ports::{Proc, ProcOutput, ProcSpec};
    #[derive(Default)]
    struct DirtyWiki(std::sync::Mutex<Vec<Vec<String>>>);
    impl Proc for DirtyWiki {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            assert_eq!((spec.prog.as_str(), spec.args[0].as_str()), ("git", "-C"));
            let args = spec.args[2..].to_vec();
            self.0.lock().unwrap().push(args.clone());
            let answer = |code, out: &str, err: &str| Ok(ProcOutput { code: Some(code), stdout: out.into(), stderr: err.into() });
            match args[0].as_str() {
                "rev-parse" => answer(0, ".git\n", ""),
                "remote" => answer(0, "origin\n", ""),
                "pull" => answer(128, "", "error: cannot pull with rebase: You have unstaged changes."),
                _ => answer(0, "", ""),
            }
        }
    }
    let wiki = DirtyWiki::default();
    let err = task::publish(&wiki, "wiki", "s1").unwrap_err();
    let calls = wiki.0.into_inner().unwrap();
    assert!(!calls.iter().flatten().any(|a| a == "--autostash" || a == "stash"), "{calls:?}");
    let pull = calls.iter().position(|a| a[0] == "pull").expect("a pull");
    assert_eq!(calls[pull], ["pull", "--rebase", "--no-autostash"]);
    let after: Vec<String> = calls[pull + 1..].iter().map(|a| a.join(" ")).collect();
    assert_eq!(after, ["rebase --abort", "diff --name-only HEAD"], "abort, a read of what is dirty, and no push");
    assert!(err.contains("cannot pull with rebase"), "{err}");
}

/// The wiki's git as the exporter asks it, over a checkout with a remote: HEAD's copies of the
/// mirror and manifest are held here, a blob's id is the sha of its bytes, and a pull over a
/// file that differs from HEAD's is refused.
#[derive(Default)]
struct Git {
    /// The wiki, when it is a checkout.
    root: Option<std::path::PathBuf>,
    head: std::sync::Mutex<Option<Vec<u8>>>,
    head_manifest: std::sync::Mutex<Option<Vec<u8>>>,
    unpushed: std::sync::Mutex<usize>,
    /// Another writer's uncommitted tracked file.
    other: Option<&'static str>,
    ran: std::sync::Mutex<Vec<Vec<String>>>,
}

impl Git {
    fn absent() -> Self {
        Git::default()
    }

    /// A checkout whose HEAD holds `head` as the mirror.
    fn over(wiki: &testkit::TempDir, head: Option<Vec<u8>>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Git { root: Some(wiki.path().to_path_buf()), head: std::sync::Mutex::new(head), ..Git::default() })
    }

    /// The files that differ from HEAD's, among those HEAD holds.
    fn dirty(&self, root: &std::path::Path) -> Vec<&'static str> {
        [(task::REL, &self.head), (task::MANIFEST, &self.head_manifest)]
            .into_iter()
            .filter(|(path, head)| head.lock().unwrap().as_ref().is_some_and(|h| std::fs::read(root.join(path)).ok().as_ref() != Some(h)))
            .map(|(path, _)| path)
            .chain(self.other)
            .collect()
    }

    fn verbs(&self, verb: &str) -> Vec<Vec<String>> {
        self.ran.lock().unwrap().iter().filter(|a| a[0] == verb).cloned().collect()
    }
}

impl runtime::ports::Proc for Git {
    fn run(&self, spec: &runtime::ports::ProcSpec) -> Result<runtime::ports::ProcOutput, String> {
        assert_eq!((spec.prog.as_str(), spec.args[0].as_str()), ("git", "-C"), "{spec:?}");
        let args: Vec<String> = spec.args[2..].to_vec();
        self.ran.lock().unwrap().push(args.clone());
        let answer = |code, out: String| Ok(runtime::ports::ProcOutput { code: Some(code), stdout: out.into_bytes(), stderr: vec![] });
        let Some(root) = &self.root else { return answer(128, String::new()) };
        let blob = |bytes: &[u8]| format!("{}\n", task::sha_hex(bytes));
        match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
            ["rev-parse", "--git-dir"] => answer(0, ".git\n".into()),
            ["rev-parse", "--verify", rev] if *rev == format!("HEAD:./{}", task::REL) => match &*self.head.lock().unwrap() {
                Some(bytes) => answer(0, blob(bytes)),
                None => answer(128, String::new()),
            },
            ["hash-object", rel] => match std::fs::read(root.join(rel)) {
                Ok(bytes) => answer(0, blob(&bytes)),
                Err(_) => answer(128, String::new()),
            },
            ["add", ..] | ["rebase", "--abort"] => answer(0, String::new()),
            ["remote"] => answer(0, "origin\n".into()),
            ["rev-list", "--count", "@{u}..HEAD"] => answer(0, format!("{}\n", self.unpushed.lock().unwrap())),
            ["diff", "--name-only", "HEAD"] => answer(0, self.dirty(root).iter().map(|p| format!("{p}\n")).collect()),
            ["pull", "--rebase", "--no-autostash"] if self.dirty(root).is_empty() => answer(0, String::new()),
            ["pull", "--rebase", "--no-autostash"] => answer(128, "error: cannot pull with rebase: You have unstaged changes.".into()),
            ["push"] => {
                *self.unpushed.lock().unwrap() = 0;
                answer(0, String::new())
            }
            ["commit", ..] => {
                let bytes = std::fs::read(root.join(task::REL)).unwrap();
                let mut head = self.head.lock().unwrap();
                if head.as_ref() == Some(&bytes) {
                    return answer(1, "nothing to commit".into());
                }
                *head = Some(bytes);
                *self.head_manifest.lock().unwrap() = std::fs::read(root.join(task::MANIFEST)).ok();
                *self.unpushed.lock().unwrap() += 1;
                answer(0, String::new())
            }
            other => panic!("unexpected git {other:?}"),
        }
    }
}

/// A runtime whose probe, write, commit and publish are the real ones, over `wiki`, three beads
/// in the store and `git`.
fn real_rig(wiki: &std::sync::Arc<testkit::TempDir>, git: &std::sync::Arc<Git>) -> TaskRig {
    let held = std::sync::Arc::new(ExportRender::default());
    let root = wiki.path().to_str().unwrap().to_string();
    let (probe_root, probe_git, probe_held) = (root.clone(), git.clone(), held.clone());
    let (write_root, commit_root, publish_root) = (root.clone(), root.clone(), root);
    let (commit_git, publish_git) = (git.clone(), git.clone());
    let writes = std::sync::atomic::AtomicU64::new(0);
    TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, move |input| {
            let lc = spira_store::lc_call::LcClient::over(std::sync::Arc::new(Store::new(3)), true);
            task::observe(&lc, &*probe_git, &probe_root, &probe_held, input)
        })
        .double(task::WRITE, move |sha| {
            // Each write is a minute later, as the manifest's timestamp is.
            let at = 60 * writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            task::write(&lc_double(), &write_root, &held, sha, at)
        })
        .double(task::COMMIT, move |sha| task::commit(&*commit_git, &commit_root, "0", sha, 0))
        .double(task::PUBLISH, move |sha| task::publish(&*publish_git, &publish_root, sha))
        .double(task::TOUCH, |_| Ok("touched".into()))
}

fn boot_pass(r: &mut TaskRig) {
    let (_, stream, kind) = H::boot();
    r.tick(stream, kind).unwrap();
    r.advance(TICK).unwrap();
}

/// What the passes since `mark` asked for beyond their probes.
fn asked_since(r: &TaskRig, mark: usize) -> Vec<String> {
    r.requested()[mark..].iter().map(|q| q.name.clone()).filter(|n| n != task::OBSERVE).collect()
}

fn manifest_of(wiki: &testkit::TempDir) -> String {
    std::fs::read_to_string(wiki.path().join(task::MANIFEST)).unwrap()
}

#[test_id(tbwss62)]
#[test]
fn a_mirror_equal_to_the_render_but_never_committed_is_committed_in_the_same_pass() {
    let h = t::handler::<H>(SET);
    let snap = Snapshot { committed: false, ..current(&["sp-a", "sp-b"], 2) };
    let sha = snap.render_sha.clone();
    let (mut carry, mut acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    for effect in [task::WRITE, task::COMMIT, task::PUBLISH] {
        assert_eq!((names(&acts), acts[0].input.as_str()), (vec![effect], sha.as_str()));
        let done = Input::Outcome { effect: effect.into(), ok: true, body: sha.clone() };
        (carry, acts) = task::decide(&h.cfg, &carry, &done, TICK).unwrap();
    }
    assert_eq!((carry.phase, acts.len()), (Phase::Published, 0));
}

#[test_id(t223pnb)]
#[test]
fn damage_to_a_mirror_is_repaired_whatever_the_carry_of_its_render_says() {
    let h = t::handler::<H>(SET);
    let sound = current(&["sp-a"], 1);
    let sha = sound.render_sha.clone();
    let uncommitted = Snapshot { committed: false, ..sound.clone() };
    let misdescribed = Snapshot { manifest_agrees: false, ..sound.clone() };
    let at = |phase| Carry { phase, sha: Some(sha.clone()), ..Carry::default() };
    for (phase, snap, want) in [
        (Phase::Published, &uncommitted, task::WRITE),
        (Phase::Published, &misdescribed, task::WRITE),
        (Phase::Written, &uncommitted, task::COMMIT),
        (Phase::Written, &misdescribed, task::WRITE),
        (Phase::Committed, &uncommitted, task::WRITE),
        (Phase::Committed, &misdescribed, task::WRITE),
        (Phase::Committed, &sound, task::PUBLISH),
        (Phase::Published, &sound, task::TOUCH),
    ] {
        let (_, acts) = task::decide(&h.cfg, &at(phase), &Input::Observed(snap.clone()), TICK).unwrap();
        assert_eq!(names(&acts), [want], "{phase:?} {snap:?}");
    }
}

#[test_id(tc64gha)]
#[test]
fn a_probe_answer_holding_no_render_asks_for_no_write() {
    let h = t::handler::<H>(SET);
    let empty: Snapshot = serde_json::from_str("{}").unwrap();
    let (_, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(empty), TICK).unwrap();
    assert_eq!(names(&acts), [task::TOUCH]);
}

#[test_id(ttakndy)]
#[test]
fn a_mirror_cut_mid_line_is_rewritten_and_committed() {
    let wiki = std::sync::Arc::new(testkit::TempDir::new("export-beads-cut-mirror"));
    let git = Git::over(&wiki, None);
    let mut r = real_rig(&wiki, &git);
    boot_pass(&mut r);
    let full = mirror_of(&wiki);
    // Cut inside the last record, and HEAD left without it: the repair has a commit to make.
    let whole = full.lines().take(2).map(|l| format!("{l}\n")).collect::<String>();
    *git.head.lock().unwrap() = Some(whole.clone().into_bytes());
    std::fs::write(wiki.path().join(task::REL), &full[..whole.len() + 20]).unwrap();
    let (mark, commits) = (r.requested().len(), git.verbs("commit").len());
    r.advance(TICK).unwrap();
    assert_eq!(asked_since(&r, mark), [task::WRITE, task::COMMIT, task::PUBLISH]);
    assert!(r.requested()[mark].input.contains(&task::sha_hex(full.as_bytes())), "the cursor names the full mirror: {}", r.requested()[mark].input);
    assert_eq!(t::recorded::<H>(&r).unwrap().phase, Phase::Published);
    assert_eq!(mirror_of(&wiki), full);
    assert_eq!(git.verbs("commit").len(), commits + 1);
    assert_eq!(git.head.lock().unwrap().as_deref(), Some(full.as_bytes()));
}

#[test_id(tc2put6)]
#[test]
fn a_cut_working_copy_of_the_committed_mirror_is_restored_and_the_next_pass_touches() {
    let wiki = std::sync::Arc::new(testkit::TempDir::new("export-beads-cut-working-copy"));
    let git = Git::over(&wiki, None);
    let mut r = real_rig(&wiki, &git);
    boot_pass(&mut r);
    let full = mirror_of(&wiki);
    std::fs::write(wiki.path().join(task::REL), &full[..full.len() - 20]).unwrap();
    let (mark, commits) = (r.requested().len(), git.verbs("commit").len());
    r.advance(TICK).unwrap();
    assert_eq!(asked_since(&r, mark), [task::WRITE, task::COMMIT, task::PUBLISH]);
    assert_eq!((mirror_of(&wiki), git.verbs("commit").len()), (full, commits));
    assert_eq!(t::recorded::<H>(&r).unwrap().phase, Phase::Published);
    let mark = r.requested().len();
    r.advance(TICK).unwrap();
    assert_eq!(asked_since(&r, mark), [task::TOUCH]);
}

#[test_id(tpmfvtl)]
#[test]
fn a_publish_with_nothing_ahead_neither_pulls_nor_pushes() {
    let git = Git::over(&testkit::TempDir::new("export-beads-nothing-ahead"), None);
    task::publish(&*git, "wiki", "s1").unwrap();
    assert_eq!((git.verbs("pull").len(), git.verbs("push").len()), (0, 0), "{:?}", git.ran.lock().unwrap());
}

#[test_id(t1q9d4v)]
#[test]
fn another_writers_dirty_file_beside_the_manifest_stops_the_push() {
    let wiki = fully_mirrored("export-beads-two-dirty", Store::new(2));
    let git = Git {
        root: Some(wiki.path().to_path_buf()),
        head_manifest: std::sync::Mutex::new(Some(b"older\n".to_vec())),
        unpushed: std::sync::Mutex::new(1),
        other: Some("log.md"),
        ..Git::default()
    };
    let err = task::publish(&git, wiki.path().to_str().unwrap(), "s1").unwrap_err();
    assert!(err.contains("cannot pull with rebase"), "{err}");
    assert_eq!((git.verbs("push").len(), *git.unpushed.lock().unwrap()), (0, 1));
}

#[test_id(t924mr3)]
#[test]
fn an_unpushed_commit_is_pushed_past_the_manifest_the_exporter_left_uncommitted() {
    let wiki = fully_mirrored("export-beads-unpushed", Store::new(2));
    let committed = |path| Some(std::fs::read(wiki.path().join(path)).unwrap());
    let git = Git::over(&wiki, committed(task::REL));
    *git.head_manifest.lock().unwrap() = committed(task::MANIFEST);
    *git.unpushed.lock().unwrap() = 1;
    std::fs::write(wiki.path().join(task::MANIFEST), "rewritten\n").unwrap();
    task::publish(&*git, wiki.path().to_str().unwrap(), "s1").unwrap();
    assert_eq!((*git.unpushed.lock().unwrap(), git.verbs("push").len()), (0, 1));
    assert_eq!(manifest_of(&wiki), "rewritten\n", "no file is moved to push");
}

#[test_id(t53r2mq)]
#[test]
fn a_manifest_that_disagrees_with_the_mirror_is_rewritten() {
    let wiki = std::sync::Arc::new(testkit::TempDir::new("export-beads-manifest-off"));
    let git = Git::over(&wiki, None);
    let mut r = real_rig(&wiki, &git);
    boot_pass(&mut r);
    assert!(manifest_of(&wiki).contains("UTC** — 3 beads,"), "{}", manifest_of(&wiki));
    // Twice: the second damage finds a carry already published for this very render.
    for _ in 0..2 {
        std::fs::write(wiki.path().join(task::MANIFEST), manifest_of(&wiki).replace(" 3 beads", " 2 beads")).unwrap();
        let (mark, adds, commits) = (r.requested().len(), git.verbs("add").len(), git.verbs("commit").len());
        r.advance(TICK).unwrap();
        assert_eq!(asked_since(&r, mark), [task::WRITE, task::COMMIT, task::PUBLISH]);
        assert!(manifest_of(&wiki).contains(" 3 beads,"), "{}", manifest_of(&wiki));
        assert_eq!((git.verbs("add").len(), git.verbs("commit").len()), (adds, commits), "the manifest alone never commits");
        assert_eq!(t::recorded::<H>(&r).unwrap().phase, Phase::Published, "the manifest left uncommitted stops no publish");
    }
    let mark = r.requested().len();
    r.advance(TICK).unwrap();
    assert_eq!(asked_since(&r, mark), [task::TOUCH]);
}

#[test_id(tig3ff7)]
#[test]
fn a_missing_manifest_is_rewritten() {
    let wiki = std::sync::Arc::new(testkit::TempDir::new("export-beads-manifest-gone"));
    let git = Git::over(&wiki, None);
    let mut r = real_rig(&wiki, &git);
    boot_pass(&mut r);
    std::fs::remove_file(wiki.path().join(task::MANIFEST)).unwrap();
    r.advance(TICK).unwrap();
    assert!(manifest_of(&wiki).contains(" 3 beads,"));
}

#[test_id(t29gzte)]
#[test]
fn the_probe_says_whether_the_mirror_is_the_committed_one() {
    let wiki = fully_mirrored("export-beads-committed", Store::new(3));
    let on_disk = mirror_of(&wiki).into_bytes();
    let probe = |git: &Git| -> Snapshot {
        let lc = spira_store::lc_call::LcClient::over(std::sync::Arc::new(Store::new(3)), true);
        serde_json::from_str(&task::observe(&lc, git, wiki.path().to_str().unwrap(), &ExportRender::default(), "").unwrap()).unwrap()
    };
    for (head, committed) in [(Some(on_disk), true), (Some(b"older\n".to_vec()), false), (None, false)] {
        let snap = probe(&Git::over(&wiki, head.clone()));
        assert_eq!((snap.committed, snap.manifest_agrees), (committed, true), "{head:?}");
    }
    assert!(probe(&Git::absent()).committed, "no checkout: there is nothing to commit");
}

#[test_id(tufh974)]
#[test]
fn the_manifest_is_written_by_rename() {
    let wiki = fully_mirrored("export-beads-manifest-rename", Store::new(2));
    let manifest = wiki.path().join(task::MANIFEST);
    let old = wiki.path().join("old-manifest");
    std::fs::hard_link(&manifest, &old).unwrap();
    let before = std::fs::read_to_string(&old).unwrap();
    remirror(&wiki, Store::new(3));
    assert_eq!(std::fs::read_to_string(&old).unwrap(), before, "the old manifest was written over in place");
    let now = manifest_of(&wiki);
    assert!(now.contains(" 3 beads,") && now.ends_with("not mirrored.\n"), "{now}");
    let mut left: Vec<_> = std::fs::read_dir(manifest.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
    left.sort();
    assert_eq!(left, ["manifest.md", "spira.jsonl"], "no temp file remains");
}
