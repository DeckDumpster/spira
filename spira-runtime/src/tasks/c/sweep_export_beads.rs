//! # sweep.export_beads — contract
//!
//! Family C of the scheduler consolidation, ported. The sections below are the contract page `wiki/projects/spira/designs/tasks/sweep-export-beads.md`;
//! its Acceptance section is the test file `tests/it/task_c_sweep_export_beads.rs`.
//!
//! ## Tick
//!
//! - **Today:** `OnActiveSec=10min`, `OnUnitActiveSec=6h`, `AccuracySec=5min`, `Persistent=true`
//!   (`~/.config/systemd/user/spira-export-beads-prod.timer`). `Persistent=` applies only to
//!   `OnCalendar=`, so it is **inert** here: after downtime the timer does not catch up, it fires
//!   10 min after activation and every 6 h after the last run. (The brief said only
//!   `OnUnitActiveSec`; there is also an `OnActiveSec` anchor.)
//! - **Contract:** interval 6 h; no catch-up rule (monotonic). A restart after a published pass
//!   arms the next tick at that pass plus the interval, at most one interval away, and runs it at
//!   boot only if that is already due. A restart with a pass unfinished or refused, or none
//!   recorded, probes at boot. An unchanged pass records no time. If a missed window matters,
//!   heimdall's `mirror-stale` alarm already says so (`heimdall::hosted::classify`).
//! - **Single-flight:** yes. No `world guard`.
//!
//! ## Observe
//!
//! `sweep.export_beads.observe` (probe, store, deadline 300 s, which only the cold full pass
//! needs) takes the committed cursors, `{"seq", "changed_after", "mirrors"}` or nothing, and returns:
//!
//! ```text
//! Snapshot { render_sha: String, render_beads: usize, newest: String, refused: Option<String>,
//!            lifecycle: BTreeMap<id, state>, memories: BTreeMap<k, v>, watermarks: String,
//!            mirrored_count: usize, mirror_bytes_sha: String, committed: bool,
//!            manifest_agrees: bool, seq: u64, changed_after: String,
//!            content_read: usize, lifecycle_read: usize, full_read: Option<String> }
//! ```
//!
//! - **Incremental** (cursors carried): the mirror's `sp-` lines are the rows. `content list
//!   --changed-after <changed_after> --brief` and `event-seq --since <seq>` name what moved, each
//!   in slices ([`CHANGED_WINDOW_SECS`], [`EVENT_SEQ_SPAN`]), each halved when the door does not
//!   answer it; only
//!   those beads, and any new to the mirror, are read again: content by `--id` chunks, states by
//!   `list --bare --ids` pages, as is a changed bead with no state. The render is byte-equal to a full read's. A bead removed by
//!   `content delete` files no event and stays mirrored until a full pass.
//! - **Cold**, the reason answered as `full_read`: `no-cursor`; `mirror-moved`, a mirror the
//!   cursors were not committed with; `mirror-unreadable`, no `sp-` line or one that does not
//!   parse; `store-behind`, a head behind the cursor. `event-seq --head`, then everything is read.
//! - The next pass's cursors are `seq`, the head read before the rows, and `changed_after`, the
//!   probe's start less [`CHANGED_OVERLAP_SECS`]. They are committed only once the mirror holds
//!   their render, so a cut or failed pass is read again from the old ones.
//!
//! The probe renders the mirror itself. The text stays in the runtime's [`ExportRender`], keyed by
//! its sha, so no effect input, journal row or log record carries it; the answer names the sha, or
//! the refusal (`no-sp`, `shrink`). A successful write, a refusal and an unchanged pass's `touch`
//! drop it.
//!
//! - content = store verb `content list --id <chunk> --all --limit 0 --json`, one query per `CONTENT_CHUNK` ids (cold: of the union of the lifecycle ids and the ids already mirrored); cold `lifecycle` = `list --bare --after <id> --limit <n>`
//!   pages, one request each (`:29`, 120 s); `memories` = `content memories --json` (`:30`, 60 s, absent → `{}`);
//!   `watermarks` = `plane-watermarks --manifest` (`:32`, 5 s). All four through the in-process
//!   `LcClient` (S7a), not the `spira-lc` CLI.
//! - `mirrored_count` / sha: the current `$SPIRA_WIKI/raw/spira-beads/spira.jsonl` (`:35`).
//! - `committed`: the mirror's blob id is HEAD's, read through the git effector without a lock;
//!   true where the wiki is no git checkout. `manifest_agrees`: `manifest.md`'s `Snapshot:` line
//!   names `mirrored_count` beads.
//! - `SPIRA_WIKI` empty → the probe reports `disabled` (`:16-19`).
//!
//! ## Decide
//!
//! `decide(snap) -> Unchanged | Write(sha) | Refuse(reason)`, pure. A render equal to the mirror is
//! `Unchanged` only when the mirror is `committed` and `manifest_agrees`; otherwise it is written
//! again, unless the commit or push in flight for it is the mend. [`render`] is ported from the
//! embedded Python (`:37-55`). **Load-bearing properties, verified in the script:**
//! 1. **sorted by id** — `sorted(issues, key=id)` (`:50`), `sort_keys` per line (`:52`); memories follow, sorted by key (`:53-54`). ✔
//! 2. **commit only when the .jsonl changes** — a commit is made only when the mirror differs from
//!    HEAD's; the manifest alone, its timestamp or a repair, never commits. ✔
//! 3. **refuse without an `sp-` bead** — `if not issues: sys.exit(...)` (`:41-42`). ✔
//! 4. Not in CLAUDE.md but also load-bearing: **refuse to shrink below half** the mirrored count (`:43-44`).
//!
//! **Fixtures:** store dumps of 0 beads, 1 bead, half-shrink, unchanged, changed.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `sweep.export_beads.write` | host | 30 s | `export/<sha of new jsonl>` | a sha whose render is not held; a `SPIRA_WIKI` that is not a directory (`:20`) |
//! | `sweep.export_beads.commit` | git | 30 s (3 tries on `index.lock`, `:82-94`) | `export/commit/<sha>` | a wiki that is not a git checkout (skipped, `:96`) |
//! | `sweep.export_beads.publish` | git | 60 s pull + 60 s push, 2 attempts (`:101-115`) | `export/push/<sha>` | a failed `pull --rebase` (aborts the rebase, `:105-107`) |
//! | `sweep.export_beads.touch` | host | 5 s | `export/touch/<tick>` | — |
//!
//! `write`'s input is the sha. It writes the held render to `spira.jsonl` atomically (`:62`), then
//! `manifest.md` (`:68-80`). A write that failed or timed out is asked for again by the next probe,
//! also when the abandoned runner has since renamed the mirror. Both files are renamed into place.
//! `commit` stages and commits both (`:97-99`), and only when the mirror differs from HEAD's: a
//! rewritten manifest alone stays uncommitted. `publish` pull-rebases and pushes the brain
//! remote when HEAD is ahead of it, and pushes past that uncommitted manifest. `touch` exists
//! because an unchanged pass still bumps the mirror's mtime (`:58`).
//!
//! ## Silence
//!
//! An unchanged pass asks only for `touch`, memory-only (`Command::Quiet`), so it commits
//! nothing; an observed or halted task does not run it. heimdall's `mirror-stale` reads the
//! mirror's mtime, so `touch` stays: a refused pass asks for none, and the mirror ages.
//!
//! ## Replaces
//!
//! - Unit `spira-export-beads-prod.service` / `.timer`; output `run/export-beads.log`.
//! - Children: `bash lib.sh` (`:14`), `spira-lc` ×4, `python3` ×2, `git` (stays), `grep`, `cmp`, `date`, `mktemp`.
//! - Config keys pinned: `SPIRA_WIKI` (default empty),
//!   `SPIRA_EXPORT_GIT_RETRY_WAIT` (default 10).
//! - Commit message `chore: spira beads JSONL mirror <date> (<n> beads)` (`:98`) kept verbatim.
//!
//! ## Reverse
//!
//! Release rollback restores unit and timer. `Observe` shadows `write`/`commit`/`publish`; heimdall's
//! `mirror-stale` fires after its threshold, which is the intended signal.
//!

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use runtime::event::EventKindTag;
use serde::{Deserialize, Serialize};

use std::time::Duration;

use runtime::ports::{Proc, ProcSpec};
use spira_store::lc_call::LcClient;

use crate::tasks::b::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "sweep.export_beads";
pub const STREAM: &str = "task.sweep.export_beads";
pub const TICK: EventKindTag = "sweep.export_beads.tick";
pub const STATE: EventKindTag = "sweep.export_beads.state";

pub const OBSERVE: &str = "sweep.export_beads.observe";
pub const WRITE: &str = "sweep.export_beads.write";
pub const COMMIT: &str = "sweep.export_beads.commit";
pub const PUBLISH: &str = "sweep.export_beads.publish";
pub const TOUCH: &str = "sweep.export_beads.touch";
pub const EFFECTS: &[&str] = &[OBSERVE, WRITE, COMMIT, PUBLISH, TOUCH];

pub const CADENCE_KEY: &str = "SPIRA_RUNTIME_SWEEP_EXPORT_BEADS_SECS";
pub const MIRROR_STALE_KEY: &str = "SPIRA_HEIMDALL_MIRROR_STALE";
pub const KEYS: &[&str] = &[CADENCE_KEY, "SPIRA_WIKI", "SPIRA_EXPORT_GIT_RETRY_WAIT", MIRROR_STALE_KEY];

pub const SPEC: Spec = Spec { name: NAME, stream: STREAM, tick: TICK, state: STATE, probe: OBSERVE, probe_deadline_ms: 300_000, cadence_key: CADENCE_KEY, calendar: false, effects: EFFECTS, keys: KEYS, probe_input_key: None, jitter_key: None };

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    /// The sha of the render held for [`WRITE`]; empty when there is none.
    pub render_sha: String,
    pub render_beads: usize,
    /// The newest `created_at` among the rendered beads.
    pub newest: String,
    /// `no-sp` or `shrink`: [`render`] refused.
    pub refused: Option<String>,
    pub lifecycle: BTreeMap<String, String>,
    pub memories: BTreeMap<String, String>,
    pub watermarks: String,
    pub mirrored_count: usize,
    pub mirror_bytes_sha: String,
    /// The mirror's bytes are HEAD's blob of [`REL`]. True where there is no git checkout.
    pub committed: bool,
    /// [`MANIFEST`] names the mirror's bead count.
    pub manifest_agrees: bool,
    /// `SPIRA_WIKI` empty.
    pub disabled: bool,
    /// With `changed_after`, the cursors the pass after this render starts from.
    pub seq: Option<u64>,
    pub changed_after: Option<String>,
    /// The ids hydrated.
    pub content_read: usize,
    pub lifecycle_read: usize,
    /// Why everything was read; `None` for an incremental pass.
    pub full_read: Option<String>,
}

/// T3.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Rendered,
    Written,
    Committed,
    Published,
    Refused,
}

/// `state × event → state`. `publish` before `committed` is refused naming `written`.
pub const TRANSITIONS: &[(Phase, &str, Phase)] = &[(Phase::Rendered, "write:ok", Phase::Written), (Phase::Written, "commit:ok", Phase::Committed), (Phase::Committed, "publish:ok", Phase::Published), (Phase::Rendered, "refuse", Phase::Refused), (Phase::Published, "observed:changed", Phase::Rendered), (Phase::Refused, "observed:changed", Phase::Rendered), (Phase::Written, "observed:damaged", Phase::Rendered), (Phase::Committed, "observed:damaged", Phase::Rendered), (Phase::Published, "observed:damaged", Phase::Rendered), (Phase::Refused, "observed:damaged", Phase::Rendered)];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub phase: Phase,
    /// The sha of the render being carried through write → commit → publish.
    pub sha: Option<String>,
    /// `no-sp` or `shrink`.
    pub refused: Option<String>,
    /// With `changed_after`, the committed cursors: the mirror holds everything up to them.
    pub seq: Option<u64>,
    pub changed_after: Option<String>,
    /// The sha of the mirror the committed cursors belong to.
    pub mirror_sha: Option<String>,
    /// The cursors of the render in flight, committed by its write.
    pub next_seq: Option<u64>,
    pub next_changed_after: Option<String>,
    /// When the last pass that wrote was published.
    pub published_at: Option<u64>,
}

impl Carry {
    /// The mirror holds `sha`, the render of these cursors: they are committed and none is in flight.
    fn committing(&self, sha: &str, seq: Option<u64>, changed_after: Option<String>) -> Carry {
        Carry { seq, changed_after, mirror_sha: Some(sha.into()), next_seq: None, next_changed_after: None, ..self.clone() }
    }
}

/// The probe's input: the committed cursors.
#[derive(Serialize, Deserialize)]
struct Cursor {
    seq: u64,
    changed_after: String,
    /// The shas of the mirrors they may build on: the committed one, and a render in flight whose
    /// write may have landed unreported. Any other mirror may be older than they are. None named
    /// checks nothing.
    #[serde(default)]
    mirrors: Vec<String>,
}

/// What [`observe`] is sent for `carry`; empty asks for a full read.
fn cursor_input(carry: &Carry) -> String {
    let in_flight = carry.next_seq.and(carry.sha.as_ref());
    let mirrors: Vec<String> = carry.mirror_sha.iter().chain(in_flight).cloned().collect();
    let cursor = carry.seq.zip(carry.changed_after.clone()).map(|(seq, changed_after)| Cursor { seq, changed_after, mirrors });
    cursor.and_then(|c| serde_json::to_string(&c).ok()).unwrap_or_default()
}

pub struct SweepExportBeads {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

/// The mirror, relative to the wiki checkout.
pub const REL: &str = "raw/spira-beads/spira.jsonl";
pub const MANIFEST: &str = "raw/spira-beads/manifest.md";

/// What [`render`] turns into the mirror.
#[derive(Clone, Debug, Default)]
pub struct Dump {
    /// `content list --id <chunk> --all --limit 0 --json` per chunk, one value per bead (each has an `id`).
    pub content: Vec<serde_json::Value>,
    pub lifecycle: BTreeMap<String, String>,
    pub memories: BTreeMap<String, String>,
    pub mirrored_count: usize,
}

/// One rendered mirror and what its manifest says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Render {
    pub sha: String,
    pub text: String,
    pub beads: usize,
    pub newest: String,
}

impl Render {
    pub fn new(text: String, beads: usize, newest: String) -> Self {
        Render { sha: sha_hex(text.as_bytes()), text, beads, newest }
    }
}

/// The one render the last probe left for [`WRITE`]. It is a field of the runtime's effects, not a
/// static, so each world holds its own.
#[derive(Default)]
pub struct ExportRender(Mutex<Option<Arc<Render>>>);

impl ExportRender {
    fn slot(&self) -> std::sync::MutexGuard<'_, Option<Arc<Render>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()) // loop-safe: held only to move the Arc, on the offload pool
    }

    pub fn hold(&self, render: Render) {
        *self.slot() = Some(Arc::new(render));
    }

    pub fn clear(&self) {
        *self.slot() = None;
    }

    pub fn get(&self, sha: &str) -> Option<Arc<Render>> {
        self.slot().clone().filter(|r| r.sha == sha)
    }

    /// Drops the held render only while it is still `sha`: a later probe's render stays.
    pub fn release(&self, sha: &str) {
        let mut slot = self.slot();
        if slot.as_ref().is_some_and(|r| r.sha == sha) {
            *slot = None;
        }
    }
}

/// The JSONL mirror of `dump`: every `sp-` bead sorted by id, each with its `lifecycle_state`,
/// keys sorted and compact, then the memories sorted by key. `Err` is the refusal: `no-sp`
/// when the store returned no `sp-` bead, `shrink` when it returned fewer than half the beads
/// already mirrored.
pub fn render(dump: &Dump) -> Result<Render, &'static str> {
    use crate::tasks::c::sweep_archive::archive::py_json;
    let id = |v: &serde_json::Value| v.get("id").and_then(|i| i.as_str()).map(str::to_string).unwrap_or_default();
    let mut issues: Vec<serde_json::Value> = dump.content.iter().filter(|v| id(v).starts_with("sp-")).cloned().collect();
    if issues.is_empty() {
        return Err("no-sp");
    }
    if dump.mirrored_count > 0 && issues.len() * 2 < dump.mirrored_count {
        return Err("shrink");
    }
    issues.sort_by_key(|v| id(v));
    let beads = issues.len();
    let newest = issues.iter().filter_map(|v| v.get("created_at").and_then(|c| c.as_str())).max().unwrap_or_default().to_string();
    let mut out = String::new();
    for mut i in issues {
        let state = dump.lifecycle.get(&id(&i)).cloned().unwrap_or_default();
        if let Some(m) = i.as_object_mut() {
            m.insert("lifecycle_state".into(), serde_json::Value::String(state));
        }
        out.push_str(&py_json(&i, ",", ":"));
        out.push('\n');
    }
    for (k, v) in &dump.memories {
        out.push_str(&py_json(&serde_json::json!({"_type": "memory", "key": k, "value": v}), ",", ":"));
        out.push('\n');
    }
    Ok(Render::new(out, beads, newest))
}

/// The probe's answer for `dump`: its render is left in `held`, and only its facts are answered.
pub fn probed(dump: Dump, mirror_bytes_sha: String, watermarks: String, held: &ExportRender) -> Snapshot {
    let rendered = render(&dump);
    let Dump { lifecycle, memories, mirrored_count, .. } = dump;
    let snap = Snapshot { lifecycle, memories, watermarks, mirrored_count, mirror_bytes_sha, ..Snapshot::default() };
    match rendered {
        Ok(r) => {
            let snap = Snapshot { render_sha: r.sha.clone(), render_beads: r.beads, newest: r.newest.clone(), ..snap };
            held.hold(r);
            snap
        }
        Err(why) => {
            held.clear();
            Snapshot { refused: Some(why.into()), ..snap }
        }
    }
}

/// The sha256 of `text`, as lowercase hex: what the probe reports of the mirror's bytes.
pub fn sha_hex(text: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, text).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Rendered => "rendered",
        Phase::Written => "written",
        Phase::Committed => "committed",
        Phase::Published => "published",
        Phase::Refused => "refused",
    }
}

fn act(name: &str, key: String, input: String, deadline_ms: u64) -> Act {
    Act { name: name.into(), key, input, deadline_ms, probe: false }
}

/// `Unchanged | Write(sha) | Refuse(reason)`. An unchanged render finishes a pass a failed
/// write, commit or push left behind before it only touches the mirror.
pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        Input::Observed(s) if s.disabled => Ok((carry.clone(), vec![])),
        Input::Observed(s) => match &s.refused {
            Some(why) => Ok((Carry { phase: Phase::Refused, sha: None, refused: Some(why.clone()), ..carry.clone() }, vec![])),
            None => {
                let sha = s.render_sha.clone();
                let pending = carry.sha.as_deref() == Some(sha.as_str());
                let mirrored = sha == s.mirror_bytes_sha;
                let carry = &if mirrored { carry.committing(&sha, s.seq, s.changed_after.clone()) } else { carry.clone() };
                let sound = s.committed && s.manifest_agrees;
                // The commit of an uncommitted mirror, or the push of a sound one, still in flight.
                let mending = pending
                    && match carry.phase {
                        Phase::Written => s.manifest_agrees,
                        Phase::Committed => sound,
                        _ => false,
                    };
                // A snapshot with no render has nothing to mend a mirror with.
                let damaged = !sha.is_empty() && !(sound || mending);
                // `pending` and still `Rendered`: no write reported, though the mirror may hold the render.
                if !mirrored || (pending && carry.phase == Phase::Rendered) || damaged {
                    let (next_seq, next_changed_after) = (s.seq, s.changed_after.clone());
                    return Ok((Carry { phase: Phase::Rendered, sha: Some(sha.clone()), refused: None, next_seq, next_changed_after, ..carry.clone() }, vec![act(WRITE, format!("export/{sha}"), sha, 30_000)]));
                }
                match carry.phase {
                    Phase::Written if pending => Ok((carry.clone(), vec![act(COMMIT, format!("export/commit/{sha}"), sha, 60_000)])),
                    Phase::Committed if pending => Ok((carry.clone(), vec![act(PUBLISH, format!("export/push/{sha}"), sha, 150_000)])),
                    // Memory-only: a touch records no change, and one that is lost is asked again.
                    _ => Ok((carry.clone(), vec![Act { probe: true, ..act(TOUCH, format!("export/touch/{now_ms}"), String::new(), 5_000) }])),
                }
            }
        },
        Input::Outcome { effect, ok, body } if [WRITE, COMMIT, PUBLISH].contains(&effect.as_str()) => {
            let (want, to, then) = match effect.as_str() {
                WRITE => (Phase::Rendered, Phase::Written, Some((COMMIT, 60_000))),
                COMMIT => (Phase::Written, Phase::Committed, Some((PUBLISH, 150_000))),
                _ => (Phase::Committed, Phase::Published, None),
            };
            if carry.phase != want {
                return Err(format!("{NAME}: in state {} a {effect} outcome is refused; it needs {}", phase_name(carry.phase), phase_name(want)));
            }
            if !*ok {
                return Ok((carry.clone(), vec![]));
            }
            let sha = carry.sha.clone().unwrap_or_default();
            if body.trim() != sha {
                return Err(format!("{NAME}: in state {} the {effect} answered {} for render {sha}", phase_name(carry.phase), body.trim()));
            }
            let carry = if effect == WRITE { carry.committing(&sha, carry.next_seq, carry.next_changed_after.clone()) } else { carry.clone() };
            let published_at = if to == Phase::Published { Some(now_ms) } else { carry.published_at };
            let next = Carry { phase: to, published_at, ..carry };
            Ok((next, then.map(|(n, d)| vec![act(n, format!("export/{}/{sha}", if n == COMMIT { "commit" } else { "push" }), sha, d)]).unwrap_or_default()))
        }
        Input::Outcome { effect, .. } if effect == TOUCH => Ok((carry.clone(), vec![])),
        Input::Outcome { effect, .. } => Err(format!("{NAME}: in state {} no outcome of {effect} is expected", phase_name(carry.phase))),
        Input::Lost(lost) => lost.as_failure(decide, cfg, carry, now_ms),
        Input::Ran(r) => Err(format!("{NAME}: in state {} no unit is expected, got {:?}", phase_name(carry.phase), r.handle)),
    }
}

/// Beads read per content query: one unpaged dump of the whole store is a sort the store
/// spills to its temp spool.
pub const CONTENT_CHUNK: usize = 200;

/// Lifecycle rows per `list --bare` request; each page is its own call under the request deadline.
pub const LIFECYCLE_PAGE: usize = 1_000;

/// The `sp-` id of a mirror line, read without parsing the whole line.
fn mirrored_id(line: &str) -> Option<&str> {
    let value = line.split("\"id\":").nth(1)?.trim_start().strip_prefix('"')?;
    value.starts_with("sp-").then(|| value.split('"').next().unwrap_or(value))
}

/// How far behind the probe's start the content cursor is left: a row stamped before the read
/// and committed after it is read again.
pub const CHANGED_OVERLAP_SECS: u64 = 60;
/// The span one `content list --changed-after` names, widened only past [`MAX_CHANGE_WINDOWS`].
pub const CHANGED_WINDOW_SECS: u64 = 3600;
pub const MAX_CHANGE_WINDOWS: u64 = 168;
/// The revisions one `event-seq --since` reads, here and in the readiness look.
pub const EVENT_SEQ_SPAN: u64 = 10_000;

/// Contiguous `(after, before]` windows from `since` to `now`, the last one open.
fn change_windows(since: &str, now: i64) -> Vec<(String, Option<String>)> {
    use crate::tasks::c::sweep_archive::archive::{fmt_ts, parse_ts};
    let (mut from, mut windows) = (since.to_string(), Vec::new());
    if let Some(start) = parse_ts(since) {
        let age = u64::try_from(now - start).unwrap_or(0);
        let width = CHANGED_WINDOW_SECS.max(age.div_ceil(MAX_CHANGE_WINDOWS)) as i64;
        let mut end = start + width;
        while end < now {
            let to = fmt_ts(end);
            windows.push((std::mem::replace(&mut from, to.clone()), Some(to)));
            end += width;
        }
    }
    windows.push((from, None));
    windows
}

/// The rows changed in one window. A window the door does not answer is read as its two halves:
/// the cursor moves only when the whole pass does, so a window that stays too wide wedges it.
fn changed_in(lc: &LcClient, after: &str, before: Option<&str>, now: i64, rows: &mut Vec<serde_json::Value>) -> Result<(), String> {
    use crate::tasks::c::sweep_archive::archive::{fmt_ts, parse_ts};
    let mut argv = vec!["content", "list", "--changed-after", after];
    if let Some(before) = before {
        argv.extend(["--changed-before", before]);
    }
    argv.extend(["--brief", "--all", "--limit", "0", "--json"]);
    let refused = match json_rows(lc, &argv, "content list --changed-after") {
        Ok(read) => {
            rows.extend(read);
            return Ok(());
        }
        Err(e) => e,
    };
    match parse_ts(after).zip(before.map_or(Some(now), parse_ts)) {
        Some((from, to)) if to - from > 1 => {
            let mid = fmt_ts(from + (to - from) / 2);
            changed_in(lc, after, Some(&mid), now, rows)?;
            changed_in(lc, &mid, before, now, rows)
        }
        _ => Err(refused),
    }
}

fn changed_rows(lc: &LcClient, since: &str) -> Result<Vec<serde_json::Value>, String> {
    let (mut rows, now) = (Vec::new(), crate::tasks::c::mail_tidy::wall_secs() as i64);
    for (after, before) in change_windows(since, now) {
        changed_in(lc, &after, before.as_deref(), now, &mut rows)?;
    }
    Ok(rows)
}

/// The beads with an event in `(since, through]`, halved like [`changed_in`].
fn moved_in(lc: &LcClient, since: u64, through: u64, moved: &mut Vec<String>) -> Result<(), String> {
    match event_seq(lc, &["--since", &since.to_string(), "--through", &through.to_string()]) {
        Ok((_, keys)) => {
            moved.extend(keys);
            Ok(())
        }
        Err(_) if through - since > 1 => {
            let mid = since + (through - since) / 2;
            moved_in(lc, since, mid, moved)?;
            moved_in(lc, mid, through, moved)
        }
        Err(e) => Err(e),
    }
}

/// The beads with an event after `since` up to `head`.
fn moved_between(lc: &LcClient, since: u64, head: u64) -> Result<Vec<String>, String> {
    let (mut from, mut moved) = (since, Vec::new());
    while from < head {
        let through = head.min(from.saturating_add(EVENT_SEQ_SPAN));
        moved_in(lc, from, through, &mut moved)?;
        from = through;
    }
    Ok(moved)
}

fn json_rows(lc: &LcClient, argv: &[&str], what: &str) -> Result<Vec<serde_json::Value>, String> {
    let page = lc.answer(argv).map_err(|e| format!("{what} failed: {e}"))?;
    serde_json::from_str(page.trim()).map_err(|e| format!("{what} did not answer JSON rows: {e}"))
}

fn text_of<'a>(row: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(|v| v.as_str())
}

/// Adds the `sp-` beads of a lifecycle answer to `states`.
fn keep_states(rows: &[serde_json::Value], states: &mut BTreeMap<String, String>) {
    let pairs = rows.iter().filter_map(|r| text_of(r, "bead_id").zip(text_of(r, "state")));
    states.extend(pairs.filter(|(id, _)| id.starts_with("sp-")).map(|(id, s)| (id.to_string(), s.to_string())));
}

fn hydrate(lc: &LcClient, ids: &[&str]) -> Result<Vec<serde_json::Value>, String> {
    let mut content = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(CONTENT_CHUNK) {
        let ids = chunk.join(",");
        content.extend(json_rows(lc, &["content", "list", "--id", &ids, "--all", "--limit", "0", "--json"], "content list")?);
    }
    Ok(content)
}

fn event_seq(lc: &LcClient, args: &[&str]) -> Result<(u64, Vec<String>), String> {
    let argv: Vec<&str> = std::iter::once("event-seq").chain(args.iter().copied()).collect();
    let text = lc.answer(&argv).map_err(|e| format!("event-seq failed: {e}"))?;
    #[derive(Deserialize)]
    struct Seen {
        seq: u64,
        keys: Vec<String>,
    }
    let seen: Seen = serde_json::from_str(text.trim()).map_err(|e| format!("event-seq did not answer a seq and keys: {e}"))?;
    Ok((seen.seq, seen.keys))
}

/// What one pass read of the beads.
struct Beads {
    content: Vec<serde_json::Value>,
    lifecycle: BTreeMap<String, String>,
    seq: u64,
    content_read: usize,
    lifecycle_read: usize,
}

/// Every bead: the lifecycle store in pages, then the content of its ids and the mirrored ones.
fn read_all(lc: &LcClient, mirrored: &[&str]) -> Result<Beads, String> {
    let (seq, _) = event_seq(lc, &["--head"])?;
    let mut lifecycle: BTreeMap<String, String> = BTreeMap::new();
    let mut after: Option<String> = None;
    let limit = LIFECYCLE_PAGE.to_string();
    loop {
        let mut argv = vec!["list", "--bare"]; // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
        argv.extend(after.iter().flat_map(|a| ["--after", a.as_str()]));
        argv.extend(["--limit", &limit]);
        let rows = json_rows(lc, &argv, "lifecycle list")?;
        keep_states(&rows, &mut lifecycle);
        match rows.last().and_then(|r| text_of(r, "bead_id")) {
            Some(l) if rows.len() >= LIFECYCLE_PAGE => after = Some(l.to_string()),
            _ => break,
        }
    }
    // A mirrored bead stays mirrored even with no lifecycle row.
    let ids: Vec<&str> = lifecycle.keys().map(String::as_str).chain(mirrored.iter().copied()).collect::<BTreeSet<_>>().into_iter().collect();
    let content = hydrate(lc, &ids)?;
    let (content_read, lifecycle_read) = (ids.len(), lifecycle.len());
    Ok(Beads { content, lifecycle, seq, content_read, lifecycle_read })
}

/// The mirror's beads by id, each as the store answered it, and the states they were rendered with.
#[derive(Default)]
struct Mirrored {
    content: BTreeMap<String, serde_json::Value>,
    lifecycle: BTreeMap<String, String>,
}

/// `None` when there is no bead line or one does not parse: such a mirror cannot be built on.
fn parse_mirror(text: &str) -> Option<Mirrored> {
    let mut out = Mirrored::default();
    for line in text.lines().filter(|l| mirrored_id(l).is_some()) {
        let mut row: serde_json::Value = serde_json::from_str(line).ok()?;
        let id = text_of(&row, "id")?.to_string();
        let fields = row.as_object_mut()?;
        let state = fields.get("lifecycle_state").and_then(|s| s.as_str()).unwrap_or_default().to_string();
        // `retain`, not `remove`: with key order preserved, `remove` moves the last key.
        fields.retain(|k, _| k != "lifecycle_state");
        if !state.is_empty() {
            out.lifecycle.insert(id.clone(), state);
        }
        out.content.insert(id, row);
    }
    (!out.content.is_empty()).then_some(out)
}

/// `held` with every bead the store says moved since `cursor` read again. `None` when the store's
/// head is behind the cursor: it is not the store the mirror was read from.
fn read_changed(lc: &LcClient, cursor: &Cursor, mut held: Mirrored) -> Result<Option<Beads>, String> {
    let changed = changed_rows(lc, &cursor.changed_after)?;
    let (seq, _) = event_seq(lc, &["--head"])?;
    if seq < cursor.seq {
        return Ok(None);
    }
    let moved = moved_between(lc, cursor.seq, seq)?;
    let sp = |id: &&str| id.starts_with("sp-");
    let changed: BTreeSet<&str> = changed.iter().filter_map(|r| text_of(r, "id")).filter(sp).collect();
    let moved: BTreeSet<&str> = moved.iter().map(String::as_str).filter(sp).collect();
    // A bead new to the mirror needs both halves, whichever feed named it. A row born without an
    // event may follow its content: the cursor's overlap names the bead again, still stateless.
    let new = |id: &&str| !held.content.contains_key(*id);
    let stateless = |id: &&str| !held.lifecycle.contains_key(*id);
    let content_ids: Vec<&str> = changed.iter().copied().chain(moved.iter().copied().filter(new)).collect::<BTreeSet<_>>().into_iter().collect();
    let state_ids: Vec<&str> = moved.iter().copied().chain(changed.iter().copied().filter(stateless)).collect::<BTreeSet<_>>().into_iter().collect();
    let fresh = hydrate(lc, &content_ids)?;
    let mut states = BTreeMap::new();
    for chunk in state_ids.chunks(LIFECYCLE_PAGE) {
        keep_states(&json_rows(lc, &["list", "--bare", "--ids", &chunk.join(",")], "lifecycle list")?, &mut states); // BDQ_READ_CONSIDERED="the spira-lc lifecycle door, not a bd read"
    }
    // An id asked for and not answered is gone, as it would be from a full read.
    for id in &content_ids {
        held.content.remove(*id);
    }
    for id in &state_ids {
        held.lifecycle.remove(*id);
    }
    held.content.extend(fresh.into_iter().filter_map(|r| text_of(&r, "id").map(str::to_string).map(|id| (id, r))));
    held.lifecycle.extend(states);
    Ok(Some(Beads { content: held.content.into_values().collect(), lifecycle: held.lifecycle, seq, content_read: content_ids.len(), lifecycle_read: state_ids.len() }))
}

/// The runner of [`OBSERVE`]: the mirror brought up to the store from the cursors in `input`
/// (empty reads everything), the memories and the planes' watermarks over the socket, and what
/// is mirrored now. The render is left in `held`.
pub fn observe(lc: &LcClient, proc: &dyn Proc, wiki: &str, held: &ExportRender, input: &str) -> Result<String, String> {
    if wiki.trim().is_empty() {
        return serde_json::to_string(&Snapshot { disabled: true, ..Snapshot::default() }).map_err(|e| e.to_string());
    }
    let cursor: Option<Cursor> = match input.trim() {
        "" => None,
        c => Some(serde_json::from_str(c).map_err(|e| format!("{OBSERVE} input: {e}"))?),
    };
    let changed_after = crate::tasks::c::sweep_archive::archive::fmt_ts(crate::tasks::c::mail_tidy::wall_secs().saturating_sub(CHANGED_OVERLAP_SECS) as i64);
    let mirror = match std::fs::read(std::path::Path::new(wiki).join(REL)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        // Read as empty, it would drop every mirror-only bead and disarm the shrink guard.
        Err(e) => return Err(format!("{REL}: {e}")),
    };
    let text = String::from_utf8_lossy(&mirror);
    let mirrored: Vec<&str> = text.lines().filter_map(mirrored_id).collect();
    let mirrored_count = mirrored.len();
    let mirror_bytes_sha = if mirror.is_empty() { String::new() } else { sha_hex(&mirror) };
    let committed = !is_checkout(proc, wiki) || matches_head(proc, wiki);
    let manifest = std::fs::read_to_string(std::path::Path::new(wiki).join(MANIFEST));
    let manifest_agrees = manifest.ok().and_then(|m| manifest_beads(&m)) == Some(mirrored_count);
    let incremental = match cursor {
        None => Err("no-cursor"),
        Some(c) if !c.mirrors.is_empty() && !c.mirrors.contains(&mirror_bytes_sha) => Err("mirror-moved"),
        Some(c) => match parse_mirror(&text) {
            None => Err("mirror-unreadable"),
            Some(rows) => read_changed(lc, &c, rows)?.ok_or("store-behind"),
        },
    };
    let (Beads { content, lifecycle, seq, content_read, lifecycle_read }, full_read) = match incremental {
        Ok(beads) => (beads, None),
        Err(why) => (read_all(lc, &mirrored)?, Some(why.to_string())),
    };
    let memories = lc
        .answer(&["content", "memories", "--json"])
        .ok()
        .and_then(|t| serde_json::from_str::<BTreeMap<String, serde_json::Value>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())))
        .collect();
    let watermarks = match lc.call(&["plane-watermarks", "--manifest"]) {
        Ok(r) if r.code == 0 => r.text(),
        Ok(r) => format!("Planning watermarks: unreadable ({}).", r.text()),
        Err(e) => format!("Planning watermarks: unreadable ({e})."),
    };
    let snap = probed(Dump { content, lifecycle, memories, mirrored_count }, mirror_bytes_sha, watermarks, held);
    let snap = Snapshot { committed, manifest_agrees, seq: Some(seq), changed_after: Some(changed_after), content_read, lifecycle_read, full_read, ..snap };
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// The bead count of the manifest's `Snapshot:` line.
fn manifest_beads(manifest: &str) -> Option<usize> {
    let line = manifest.lines().find(|l| l.starts_with("Snapshot:"))?;
    line.split_once("— ")?.1.split_once(" beads")?.0.parse().ok()
}

fn mirror_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| l.contains("\"id\":\"sp-"))
}

/// The runner of [`WRITE`]: the mirror replaced atomically with the render held for `sha`, and
/// its manifest rewritten. Answers the sha.
pub fn write(lc: &LcClient, wiki: &str, held: &ExportRender, sha: &str, now_secs: u64) -> Result<String, String> {
    let render = held.get(sha).ok_or_else(|| format!("render {sha} is not held; the next tick renders again"))?;
    let root = std::path::Path::new(wiki);
    if !root.is_dir() {
        return Err(format!("SPIRA_WIKI '{wiki}' is not a directory"));
    }
    let out = root.join(REL);
    let dir = out.parent().unwrap_or(root);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    spira_config::write_atomic(&out, &render.text).map_err(|e| format!("{}: {e}", out.display()))?;
    held.release(sha);
    let Render { beads, newest, .. } = &*render;
    let watermarks = match lc.call(&["plane-watermarks", "--manifest"]) {
        Ok(r) if r.code == 0 => r.text(),
        Ok(r) => format!("Planning watermarks: unreadable ({}).", r.text()),
        Err(e) => format!("Planning watermarks: unreadable ({e})."),
    };
    let stamp = crate::tasks::c::sweep_archive::archive::fmt_ts(now_secs as i64);
    let manifest = format!(
        "# Spira beads — JSONL mirror\n\nMachine-written by `spira-runtime` (task `{NAME}`). **Do not hand-edit**: the next run overwrites it.\n\nSnapshot: **{} {} UTC** — {beads} beads, newest created {newest}.\n\n{watermarks}\n\n`spira.jsonl` is the current mirror. A `spira-pre-*.jsonl` beside it is frozen history from before\na store reset, never current. Each bead carries `lifecycle_state` (authoritative) beside the\ncontent store's `status`; dependencies and comments are not mirrored.\n",
        &stamp[..10],
        &stamp[11..16]
    );
    spira_config::write_atomic(&root.join(MANIFEST), &manifest).map_err(|e| format!("{MANIFEST}: {e}"))?;
    Ok(sha.to_string())
}

/// `git -C <wiki> <args>` through `proc`: its stdout on exit 0, else git's own words.
fn git(proc: &dyn Proc, wiki: &str, args: &[&str], secs: u64) -> Result<String, String> {
    let mut argv = vec!["-C".to_string(), wiki.to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let o = proc.run(&ProcSpec { prog: "git".into(), args: argv, stdin: vec![], deadline: Duration::from_secs(secs) })?;
    let out = String::from_utf8_lossy(&o.stdout);
    if o.code == Some(0) {
        Ok(out.into_owned())
    } else {
        Err(format!("{out}{}", String::from_utf8_lossy(&o.stderr)).trim().to_string())
    }
}

fn is_checkout(proc: &dyn Proc, wiki: &str) -> bool {
    git(proc, wiki, &["rev-parse", "--git-dir"], 10).is_ok()
}

/// Whether [`REL`] on disk is the blob HEAD holds. Neither read takes `index.lock`. An answer git
/// does not give is a no.
fn matches_head(proc: &dyn Proc, wiki: &str) -> bool {
    // `./` resolves against the wiki, which need not be the checkout's root.
    let head = git(proc, wiki, &["rev-parse", "--verify", &format!("HEAD:./{REL}")], 10);
    head.and_then(|head| Ok(head.trim() == git(proc, wiki, &["hash-object", REL], 30)?.trim())).unwrap_or(false)
}

/// A git step retried only on `index.lock` contention, three tries `wait` apart.
fn git_step(proc: &dyn Proc, wiki: &str, args: &[&str], wait: Duration) -> Result<(), String> {
    for n in 1..=3 {
        match git(proc, wiki, args, 30) {
            Ok(_) => return Ok(()),
            Err(e) if n < 3 && e.contains("index.lock") => std::thread::sleep(wait),
            Err(e) => return Err(format!("git {} failed (try {n} of 3): {e}", args[0])),
        }
    }
    Ok(())
}

/// The runner of [`COMMIT`]: the mirror and manifest staged and committed, when the wiki is a
/// git checkout and the mirror differs from HEAD's (otherwise nothing to do). Answers the sha.
pub fn commit(proc: &dyn Proc, wiki: &str, retry_wait: &str, sha: &str, now_secs: u64) -> Result<String, String> {
    if !is_checkout(proc, wiki) {
        return Ok(sha.to_string());
    }
    let wait = Duration::from_secs(retry_wait.trim().parse().map_err(|_| format!("SPIRA_EXPORT_GIT_RETRY_WAIT must be seconds, got {retry_wait:?}"))?);
    let text = std::fs::read_to_string(std::path::Path::new(wiki).join(REL)).map_err(|e| format!("{REL}: {e}"))?;
    if sha_hex(text.as_bytes()) != sha {
        return Err(format!("the mirror is no longer render {sha} — refusing to commit it"));
    }
    if matches_head(proc, wiki) {
        return Ok(sha.to_string());
    }
    let date = &crate::tasks::c::sweep_archive::archive::fmt_ts(now_secs as i64)[..10];
    let msg = format!("chore: spira beads JSONL mirror {date} ({} beads)", mirror_lines(&text).count());
    git_step(proc, wiki, &["add", "--", REL, MANIFEST], wait)?;
    git_step(proc, wiki, &["commit", "-q", "-m", &msg, "--", REL, MANIFEST], wait)?;
    Ok(sha.to_string())
}

/// Whether the one tracked file differing from HEAD is [`MANIFEST`], as a repair leaves it.
fn only_manifest_dirty(proc: &dyn Proc, wiki: &str) -> bool {
    git(proc, wiki, &["diff", "--name-only", "HEAD"], 30).is_ok_and(|out| out.lines().count() == 1 && out.trim().ends_with(MANIFEST))
}

/// The runner of [`PUBLISH`]: pull-rebase and push the brain remote, two attempts; a failed
/// pull aborts its rebase. A pull refused only for the exporter's own uncommitted manifest is
/// pushed without it, which moves no file. Nothing to do without a checkout or a remote, or with
/// no commit ahead of the upstream. Answers the sha.
pub fn publish(proc: &dyn Proc, wiki: &str, sha: &str) -> Result<String, String> {
    if !is_checkout(proc, wiki) || git(proc, wiki, &["remote"], 10).map(|r| r.trim().is_empty()).unwrap_or(true) {
        return Ok(sha.to_string());
    }
    // An upstream git cannot count against is pulled and pushed.
    if git(proc, wiki, &["rev-list", "--count", "@{u}..HEAD"], 10).is_ok_and(|n| n.trim() == "0") {
        return Ok(sha.to_string());
    }
    let mut last = String::new();
    for _ in 0..2 {
        // --no-autostash overrides `rebase.autoStash`: another writer's files are never stashed.
        if let Err(e) = git(proc, wiki, &["pull", "--rebase", "--no-autostash"], 60) {
            let _ = git(proc, wiki, &["rebase", "--abort"], 10);
            if !(spira_config::dirty_checkout::is_dirty_checkout_refusal(&e) && only_manifest_dirty(proc, wiki)) {
                return Err(format!("git pull --rebase failed: {e}"));
            }
        }
        match git(proc, wiki, &["push"], 60) {
            Ok(_) => return Ok(sha.to_string()),
            Err(e) => last = e,
        }
    }
    Err(format!("git push refused or failed: {last}"))
}

/// The runner of [`TOUCH`]: the mirror's mtime bumped. Only a pass with nothing left to write asks
/// for it, so the held render is dropped.
pub fn touch(wiki: &str, held: &ExportRender) -> Result<String, String> {
    held.clear();
    let out = std::path::Path::new(wiki).join(REL);
    std::fs::OpenOptions::new().append(true).open(&out).and_then(|f| f.set_modified(std::time::SystemTime::now())).map_err(|e| format!("{}: {e}", out.display()))?;
    Ok("touched".into())
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Field("phase"), runtime::rows::Part::Field("sha"), runtime::rows::Part::Field("refused"), runtime::rows::Part::Field("seq"), runtime::rows::Part::Field("changed_after"), runtime::rows::Part::Field("mirror_sha"), runtime::rows::Part::Field("next_seq"), runtime::rows::Part::Field("next_changed_after"), runtime::rows::Part::Field("published_at")];

crate::tasks::b::hosted!(
    SweepExportBeads,
    extra = {
        const QUIET: &'static [&'static str] = &[TOUCH];
        fn probe_input(_cfg: &Cfg, carry: &Carry) -> String {
            cursor_input(carry)
        }
        /// The touch is what keeps heimdall's `mirror-stale` quiet, so a pass runs again at half the threshold after one that found nothing to write.
        fn due_after(cfg: &Cfg, _carry: &Carry, snapshot: &Snapshot, now_ms: u64) -> Option<u64> {
            let stale_s = cfg.get(MIRROR_STALE_KEY)?.trim().parse::<u64>().ok().filter(|s| *s > 0)?;
            (!snapshot.disabled && snapshot.refused.is_none()).then_some(now_ms + stale_s * 500)
        }
    },
    failure = crate::tasks::b::kit::plain_failure
);
