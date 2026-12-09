//! # batcher.local — contract
//!
//! Unit `spira-rounds-prod` (`batcher rounds-local`, every 30 s, `TimeoutStartSec=7200`), pattern P2, from [[scheduler-consolidation-2026-11-03]] §1 A. Paths are relative to `spira-releases/current`. The `batcher` binary is the `batcher-cut` crate (`batcher-cut/Cargo.toml` `[[bin]] name = "batcher"`); the pure core is the `batcher` crate. The forge half is [[batcher-forge]].
//!
//! **Code vs catalogue.** The catalogue lists `batcher-cut` as a child; it is not — `rounds` calls `cut` in-process (`batcher-cut/src/main.rs:1320-1331`). The real long children are `round-vm run` under `systemd-run --scope` (`batcher-cut/src/vm.rs:381-394`) and the `queue round` verbs (`io.rs:1531`, `:1843`).
//!
//! ## Tick
//!
//! - Cadence 30 s, single-flight **per queue.local repo**. A repo cuts a further round only while fewer than `SPIRA_ROUND_MAX_OPEN` are in flight (default 1): it is assembled on the newest open round's head in a tree of its own, certified beside it, and lands only after the rounds below it (`State::Certified` holds a green round until then).
//! - Admission (today `main.rs:1299-1320`, `:1183-1206`): only `land == queue.local` repos; the home repo only while `SPIRA_BATCHER_ENABLE != 0`.
//! - Wakes, besides the tick (proposed names, none exist today): `bead.certified` (a pool grew), `world.unpaused` for the repo's `rounds` lane, and `unit.ran` for any leg it started, an image build included.
//!
//! ## Observe
//!
//! Probe `batcher.local.observe` (deadline 10 s) returns one snapshot per admitted repo, from:
//!
//! - **LcClient (S7a):** `list --state SUBMITTED,CERTIFIED` — pool and `sifted_tip` (`io.rs:212`, `:928-937`); `list --ids` for blockers (`io.rs:221`); `show <id>` for `stack` and the gate-red mark (`io.rs:244`, `:1614-1626`); `plan items --full --ids` for title, priority and dependencies (`io.rs:372-377`); `plan items --external-prefix basefail:<repo>:` (`io.rs:495`).
//! - **Round projection (S7b):** the open round id, members, head, worktree and phase, read in-process from the store's watched projection (`store_view`, `io::open_rounds`), no `queue round status` — and whether a `round certify` holds the round (`certify-<batch>.lock`, `io.rs:2316-2327`). The snapshot carries the "driven" bit from the projection.
//! - **Config (S10), pinned:** the repo registry (`io.rs:135`; `spira_config::repos`), and the keys below.
//! - Git is read at the edge (allowed child): branch tips `for-each-ref refs/heads/spira/*` (`io.rs:394-412`).
//! - Raw files read today become **carried state**, not observe: `run/rounds-pace/<repo>/{state,pause,refusals}` (`pace.rs:166-194`, `:227`), `queue/<repo>/{base-moved,local-verdict}` (`io.rs:641`, `:1356-1373`, `:1434`, `:1815`), conflict streaks (`io.rs:793-817`). The scoped stop (`spira_config::scoped_stop::stop_for`, `main.rs:227`) is read through the world store verb (unverified that one exists).
//!
//! ## Decide
//!
//! Pure, no IO. Reuses: `screen::cut_pool` (`batcher-cut/src/screen.rs:50`), `base_fix_lane`, `select_round`, `refuse_blocked`, `cap_round(MAX_CUT_MEMBERS)`, `should_cut`, `topo_order`, `stack_sequencing`, `combine`, `round_key`, `stale_retry_due`, `terminal_ready` (`batcher/src/core.rs:44-717`); attribution `drive::attribute_round` (`batcher/src/drive.rs:296`) driven by legs instead of a blocking runner; pacing `pace::hold / classify / advance / orphan_step` (`batcher-cut/src/pace.rs:59-131`), which move into the task. Carry: per repo the pace `State` (infra count, paged/orphan ids), refusal window, base-moved (sha, at), conflict streaks, held round keys, the machine state below. Fixtures: `batcher/src/core/tests.rs`, `batcher/src/attrib/tests.rs`, `pace.rs` tests, `e2e.rs`.
//!
//! **States:** `Idle`, `Held`, `Orphan`, `Assembling`, `Opened`, `Corpus`, `Attributing`, `Mending`, `Certifying`, `Landing`, `Promoting`, `Done`.
//!
//! | State | Event | → State |
//! |---|---|---|
//! | Idle | observe: stopped, cut-held by a hand-landing, or paused with no open round to drive (`pace.rs:77`) | Held (no write) |
//! | Idle | observe: paused, open round not ours | as the open-round rows below (a pause stops only a new cut) |
//! | Idle | observe: open round, driven | Idle |
//! | Idle | observe: open round, undriven, last pass red | Attributing (`adopt_red`: attribute that pass's kept results against the base the round's record names) |
//! | Idle | observe: open round not ours, undriven, phase opened, past `UNDRIVEN_GRACE_S`, fit, every tip, its record's base and the landing ref known, every open round below it this task's, the repo not stopped or cut-held, no `abandon` in flight and no round of this task waiting on `assemble`, `round_open` or `promote`, not adopted before while open (a reached `SPIRA_ROUND_MAX_OPEN` or a pause does not bar it) | Certifying (adopted as one of this task's rounds, on the base its record names, at its place in the queue's order; stacked when a live round is below it, as any of this task's above it then are; nothing is cut on that tick) |
//! | Idle | observe: open round not ours, undriven, above the repo's first open round, fit, not adopted above | Idle (left alone until it is the first) |
//! | Idle | observe: open round, undriven | Orphan (`orphan_step`: Wait / Redrive once / then `abandon` naming why, pace Infra) |
//! | Idle | observe: `should_cut` = None | Idle (silent) |
//! | Idle | observe: trigger | Assembling (`fetch`, `assemble`) |
//! | Assembling | `assemble` ok, merged empty / held key | Idle |
//! | Assembling | `assemble` ok | Opened (`round_open`) |
//! | Opened | `round_open` ok | Certifying (one pass; green is the certificate) |
//! | Corpus, Certifying | the leg is unlisted for two observes with no `unit.ran`, and the queue recorded its pass red | Attributing from that pass's kept results; no pass is started |
//! | Corpus, Attributing, Certifying | the leg's unit fails to start, or is unlisted for two observes with no `unit.ran` | the same state with the leg started once more; the second time Done (`abandon` naming the leg, pace Infra) |
//! | Corpus | `unit.ran` red | Attributing (`eject` + re-run leg) |
//! | Corpus | `unit.ran` green | Mending if menders open, else Certifying |
//! | Attributing | the attribution line says faulted (a red nobody judged, or a stall) | Done (`abandon` as `round-unjudged`: no member charged, each back at its branch head, no pause; the identity — base and members at their tips — is carried until the repo lands) |
//! | Idle, Assembling, Opened | the round it would cut has a carried unjudged identity and no `batcher recut` allows it | nothing is cut; `alarm/round-unjudged:<repo>` is raised once per identity and latest round, and cleared once a round is cut, the repo lands or the override is given |
//! | Corpus, Attributing, Certifying | `unit.ran` exit SIGTERM, or the attribution line says abandoned | Done (not judged: no attribution, no abandon, pace Quiet, no pause) |
//! | Attributing | `unit.ran` (re-run) | Corpus-judged: Mending / Certifying / Done(blocked) |
//! | Corpus, Attributing, Certifying | observe: no leg carries the round, its record names red suites (`red=`), first time on this head | Attributing (the pass's kept results are attributed; pace untouched) |
//! | Corpus, Attributing, Certifying | observe: the same, a second time on the same head | Done (`red_naming` the red suites, pace Red) |
//! | Corpus, Attributing, Certifying | observe: no leg, no recorded red, no verdict | Done (`abandon` as no-driver, pace Infra) |
//! | Mending | `mending.settled` or timer 900 s (`main.rs:368`) | Certifying |
//! | Certifying | `unit.ran` green | Landing (`lc_certify`, `land`) |
//! | Certifying | `unit.ran` red (VM lost, no output, slot held and busy excepted) | Attributing, `after_certify` (the certify pass's own results are the prior); the judge names the cause, this task none |
//! | Certifying | `unit.ran` failed naming no verdict, no suite and no `red-output=`, after the attribution | Done (output kept, round left open, pace Infra) |
//! | Corpus, Attributing, Certifying | observe: the round's open round is green on the carried head | Landing (`land`), or Certified when stacked; the carried leg is stopped in the same tick |
//! | Attributing | observe: the round's record no longer holds a member the leg carries (ejected by another actor; the batcher's own eject is the leg's work: the leg stays carried and adopts the record's moved head) | Certifying for the record's survivors at its head, certify held until no pass runs; the attribution leg is stopped (a batcher eject: stays Attributing) |
//! | Attributing | `unit.ran` land | Certifying, certify held until no pass of the round is running (a scope its pass has left is stopped, not waited on) |
//! | Certifying | `unit.ran` exit 75, the VM lost under the pass | Certifying (`certify` again: same head, a new VM), at most [`LOST_VM_RECERTIFIES`] times; then Done (pace Infra, the round left open, never abandoned) (sp-e30jhh) |
//! | Certifying | `unit.ran` exit 77, the VM produced no output | Certifying (`certify` again, a fresh VM), at most [`NO_OUTPUT_RECERTIFIES`] times; then Done (pace Infra, the round parked open, never abandoned) |
//! | Certifying | `unit.ran` exit 78, the host round slot stayed taken past the run's wall | Certifying (`certify` again: same head), at most [`HOST_SLOT_HELD_RECERTIFIES`] times; then Done (pace Infra, the round left open, one operator note naming the round, its head and the holder) |
//! | Certifying | `unit.ran` exit 81, a mender of the last pass is still working on the same tips | Attributing, `after_certify` (the leg waits for the mender; no pass is run) |
//! | Certifying | `unit.ran` exit 80, another certify of the round is running | Certifying (`certify` held until no pass of the round runs, then again; nothing judged, no pause) |
//! | Landing | observe: no `land` in flight (a restart) | Landing (`lc_certify`, `land` again; each walks the store's own state) |
//! | Landing | observe: batch settled LANDED in the lifecycle | forgotten, after `supersede_reds` with the round's members (ABANDONED: forgotten, nothing asked) |
//! | Landing | land exit 0 / 3 | Promoting if staged else Done (verdict green) |
//! | Landing | land refused (lock busy ×N, or any other refusal) | Done (output kept, round left open, no pause) |
//! | Promoting | promotion named | Certifying for the staged round (`main.rs:1069`) |
//! | Done | — | Idle (`pace.advance` writes carry) |
//!
//! Corpus is entered only by a carry the previous release recorded; its rows stay so that round finishes.
//!
//! Illegal: any leg event whose `round_key` is not the carried round's is refused naming the state.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `batcher.local.observe` | store | 10 s | tick | — (Probe) |
//! | `batcher.local.fetch` | git | 60 s | repo + base sha | — (`io.rs:672`) |
//! | `batcher.local.assemble` | git | 120 s | repo + round_key | dirty lock (`io.rs:698-753`) |
//! | `batcher.local.round_open` | store | 30 s | repo + round_key | members ≠ named (`io.rs:1574-1597`) |
//! | `unit.stop` | unit | `UNIT_START_DEADLINE_MS` | `batcher.local:stop:<leg key>` | — (the leg's later `unit.ran` changes nothing) |
//! | `batcher.local.corpus` | unit (`unit.start`) | `SPIRA_BATCHER_WALL_SECS` | batch + run n | 2nd run while one live (`vm.rs:370`) |
//! | `batcher.local.stage` / `.stage_test` | unit | wall secs | staged batch | hypervisor full (`io.rs:1881`, `:1906`) |
//! | `batcher.local.eject` | store | 30 s | batch + bead | not in round (`io.rs:1600`, `:1628`) |
//! | `batcher.local.eject_red` | store | 30 s | batch + members | not in round |
//! | `batcher.local.withdraw` | store | 30 s | bead + version | state ≠ CERTIFIED, or a tip other than the conflicting one |
//! | `batcher.local.rebase_stale` | unit | 600 s (unverified) | bead + base sha | not due (`io.rs:178`) |
//! | `batcher.local.image_build` | unit (class `image-build`) | `SPIRA_BATCHER_WALL_SECS` | `<repo>:image:<tag>` | a second build of the same tag |
//! | `batcher.local.image_clean` | git | 60 s | `<repo>:image:<tag>:clean` | the tag's build is running (also asked by each tick's sweep of leftover checkouts) |
//! | `batcher.local.image_rework` | store | 30 s | `<repo>:image:<tag>:rework` | a member that moved off its tip or out of SUBMITTED/CERTIFIED is skipped and logged |
//! | `batcher.local.certify` | unit | wall secs | batch | head ≠ worktree (`io.rs:1662`) |
//! | `batcher.local.lc_certify` | store | 10 s | bead + `round:<key>` | state ≠ SUBMITTED (`io.rs:830-849`) |
//! | `batcher.local.land` | host | 900 s (unverified) | batch | not certified; lock busy retried ×`LAND_LOCK_ATTEMPTS` (`io.rs:2002`) |
//! | `batcher.local.abandon` / `.promote` | store | 30 s | batch | already closed (`io.rs:1823`, `:1945`) |
//! | `batcher.local.redrive` | unit | 60 s | batch | once per orphan (`io.rs:1772`) |
//! | `batcher.local.file` (incident/judgement/flip) | store | 30 s | incident ref, e.g. `round-orphan:<repo>:<batch>` | duplicate ref (`io.rs:1780`, `:2066`, `:2129`, `:2178`) |
//! | `batcher.local.supersede_reds` | store | 30 s | repo + landed head + members | none: the close and the registry clearing say their failure and never block the landing |
//! | `queue.step.publish_wanted` (emitted, not an effect) | publish stream | — | repo + `queue.local` | a landing, fresh or recovered, wakes publish at once |
//! | `batcher.local.clear_landed` | store | 30 s | the registry's LANDED beads | none: a failed clear is tried again on the next tick |
//! | `batcher.local.pause` | store | 5 s | repo + lane | — (`pace.rs:248`) |
//! | `batcher.local.pause_ask` | store | 15 s | `<repo>:pause:<since>` | open duplicate ask (`mail`) |
//! | `batcher.local.pause_alarm` | store | 15 s | `<repo>:pause-alarm:<tick>` or `<repo>:unjudged-alarm:<tick>` | a duplicate within the reminder interval is silent (`incident alarm`); a failed raise is tried again on the next tick |
//! | `batcher.local.pause_clear` | store | 15 s | `<repo>:pause-clear:<tick>` or `<repo>:unjudged-clear:<tick>` | none: a failed clear is tried again on the next tick |
//!
//! Metrics (`tsd-write --family batch-round`, `io.rs:2104-2118`) become in-process `spira-otel` pushes, not an effect.
//!
//! ## Silence
//!
//! An idle tick (no trigger, held, or driven round) emits only its probe: no Emit, no Effect. Today the held path prints only (`pace.rs:286`).
//!
//! ## Replaces
//!
//! `spira-rounds-prod.{service,timer}`; children `systemd-run` (`vm.rs:381`), `timeout round-vm run` (`vm.rs:306`), `queue round open|eject|certify|land|abandon|stage|stage-test|promote|status` (`io.rs:1531-1960`), `queue verdict` for a forge batch left by a mode switch (`main.rs:255`, `:1258`), `timeout spira-lc` (`io.rs:197`), `bash lib.sh bead_reopen` (`io.rs:144-154`), `rebase-stale` (`io.rs:180`), `round-recert` (`io.rs:1773`), `incident.sh` (`io.rs:1307`, `:1339`, `:1793`, `:2077`), `bead.sh` (`io.rs:946`, `:2146`, `:2188`), `bash plan-matrix.sh` (`io.rs:1407`), `tsd-write` (`io.rs:2110`), `date` (`io.rs:2198`). Keys pinned: `SPIRA_RUN`, `SPIRA_DB`, `SPIRA_QUEUE_DIR`, `SPIRA_FORGE`, `SPIRA_HYPERVISOR_MEM_MIB`, `SPIRA_ROUND_VM_MEM_MIB`, `SPIRA_CI_RUNNER_MEM_MIB`, `SPIRA_BATCH_MAXPAR`, `SPIRA_BATCHER_WALL_SECS`, `SPIRA_GIT_NAME/EMAIL`, `SPIRA_LC_TIMEOUT`, `SPIRA_BATCHER_ORPHAN_REDRIVE_SECS` (`main.rs:187-223`), `SPIRA_QUEUE_LOCK_WAIT` (`main.rs:261`), `SPIRA_BATCHER_ENABLE`, `SPIRA_ROUNDS_PACING`; unregistered env reads to register:
//! `SPIRA_BATCHER_ROUND_SLOTS`, `_POLL_SECS`, `_LAND_LOCK_ATTEMPTS`, `_LAND_LOCK_WAIT`, `_LAND_UNPAUSE`, `SPIRA_VERDICTS`, `ROUND_CPU_QUOTA` (`main.rs:203-222`, `:378`; `vm.rs:382`).
//!
//! ## Reverse
//!
//! Release rollback restores `spira-rounds-prod`. Per task, `Observe` mode (S4) journals every effect above as `effect.shadowed`. The repo-level stop (`world.sh unpause --repo <r> --lanes rounds`) keeps working in both.
//!

use std::collections::BTreeMap;

use batcher_cut::pace;
use runtime::event::*;
use runtime::units::{RanOutput, UnitFacts, UnitHandle, UnitRan, UnitState, UNIT_FACTS, UNIT_RAN};
use serde::Serialize;

use task_kernel::shape::{self as kit, Act, Shape};

pub use deciders::batcher_local::*;

/// The fixed names a family-A P2 task's handler is driven by.
pub struct P2<'a> {
    pub shape: &'a Shape,
    pub acts: &'a [(&'a str, u64)],
    pub emits: &'a [EventKindTag],
    pub effects: &'a [&'a str],
    /// Hand-offs from other tasks that ask for an observe now, without re-arming the tick.
    pub wakes: &'a [EventKindTag],
}

/// What a family-A P2 task's handler does with each kind of event it hears.
pub struct On<O, U, R, L, D> {
    /// The observe answer.
    pub observed: O,
    /// The outcome of one of its effects.
    pub outcome: U,
    /// A `unit.ran` delivered on its own stream (the source routes each run to the task its unit
    /// name parses to): the leg's end advances the machine at once, not at the next observe.
    pub ran: R,
    /// The unit keys of the legs the carry has in flight: each is read through `unit.facts` on a
    /// tick, so a leg whose `unit.ran` was lost still ends.
    pub legs: L,
    /// The first time (ms) after `now` the carry after a step needs a look at, if any clock in it is still running.
    pub due: D,
}

/// How long a `unit.facts` read may take.
const FACTS_DEADLINE_MS: u64 = 10_000;

fn facts_probe(task: &str, key: &str) -> Option<Command> {
    let handle = UnitHandle::of(task, key).ok()?;
    Some(Command::Probe(EffectSpec::keyed(
        UNIT_FACTS,
        format!("{UNIT_FACTS}/{}", handle.name),
        serde_json::to_string(&handle).ok()?,
        FACTS_DEADLINE_MS,
    )))
}

/// The run `facts` reports for the unit a probe read, when that unit has ended.
fn ran_from_facts(input: &str, body: &str) -> Option<UnitRan> {
    let handle: UnitHandle = serde_json::from_str(input).ok()?;
    let facts: UnitFacts = serde_json::from_str(body).ok()?;
    let ended = matches!(facts.state, UnitState::Inactive | UnitState::Failed);
    Some(UnitRan {
        handle,
        exit: facts.exit.filter(|_| ended)?,
        duration_ms: 0,
    })
}

/// The shared handler body of the family-A P2 tasks: the tick's probe, the observe answer, each
/// outcome of one of `effects`, and the end of each of its own unit legs.
pub fn handle_p2<C, O, U, R, L, D>(
    p: &P2,
    view: &Projection,
    ev: &Event,
    on: On<O, U, R, L, D>,
) -> Vec<Command>
where
    C: Serialize + serde::de::DeserializeOwned + Default + PartialEq,
    O: FnOnce(&C, &str) -> Option<(C, Vec<Act>)>,
    U: FnOnce(&C, &str, bool, &str, &str) -> (C, Vec<Act>),
    R: FnOnce(&C, &UnitRan) -> Option<(C, Vec<Act>)>,
    L: FnOnce(&C) -> Vec<String>,
    D: Fn(&C, u64) -> Option<u64>,
{
    let (shape, acts, emits, effects) = (p.shape, p.acts, p.emits, p.effects);
    let On {
        observed,
        outcome,
        ran,
        legs,
        due,
    } = on;
    let stepped = |carry: &C, next: &C, out: Vec<Act>| {
        let mut cmds = kit::commands(shape, acts, emits, carry, next, out);
        cmds.extend(due(next, ev.at).map(|at| Command::Due { at }));
        cmds
    };
    let stepped_and_looked_again = |carry: &C, next: &C, out: Vec<Act>| {
        let mut cmds = stepped(carry, next, out);
        cmds.push(Command::Due { at: ev.at });
        cmds
    };
    if ev.stream.0 != shape.stream {
        return vec![];
    }
    let carry: C = kit::carry(shape, view);
    if ev.kind.tag == shape.tick {
        let mut out = kit::on_tick(shape, serde_json::to_string(&carry).unwrap_or_default());
        out.extend(
            legs(&carry)
                .iter()
                .filter_map(|key| facts_probe(shape.name, key)),
        );
        return out;
    }
    if p.wakes.contains(&ev.kind.tag.as_str()) {
        return vec![Command::Probe(EffectSpec::probe(
            shape.observe,
            serde_json::to_string(&carry).unwrap_or_default(),
            shape.observe_deadline_ms,
        ))];
    }
    if let Some(r) = UnitRan::from_event_kind(&ev.kind) {
        let Some((next, out)) = ran(&carry, &r) else {
            return vec![];
        };
        return stepped_and_looked_again(&carry, &next, out);
    }
    let Some(spec) = task_kernel::answers::answered_spec(view, ev) else {
        return vec![];
    };
    if spec.name == UNIT_FACTS {
        if ev.kind.tag != EFFECT_SUCCEEDED {
            return vec![];
        }
        let Some((next, out)) =
            ran_from_facts(&spec.input, &ev.kind.body).and_then(|r| ran(&carry, &r))
        else {
            return vec![];
        };
        return stepped_and_looked_again(&carry, &next, out);
    }
    let (next, out) = if spec.name == shape.observe {
        if ev.kind.tag != EFFECT_SUCCEEDED {
            eprintln!(
                "{}: observe did not succeed ({}): {}",
                shape.name, ev.kind.tag, ev.kind.body
            );
            return vec![];
        }
        match observed(&carry, &ev.kind.body) {
            Some(d) => d,
            None => {
                eprintln!(
                    "{}: observe answered something that is not a snapshot",
                    shape.name
                );
                return vec![];
            }
        }
    } else if effects.contains(&spec.name.as_str()) {
        outcome(
            &carry,
            &spec.name,
            ev.kind.tag == EFFECT_SUCCEEDED,
            &ev.kind.body,
            &spec.input,
        )
    } else {
        return vec![];
    };
    stepped(&carry, &next, out)
}

/// The tags every family-A P2 task listens for: its tick, its effects' outcomes, its own
/// units' ends, and the hand-offs that wake it.
pub fn interests(tick: EventKindTag, wakes: &[EventKindTag]) -> Vec<EventKindTag> {
    [
        tick,
        EFFECT_SUCCEEDED,
        EFFECT_FAILED,
        EFFECT_TIMED_OUT,
        UNIT_RAN,
    ]
    .into_iter()
    .chain(wakes.iter().copied())
    .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatcherLocal {
    pub pinned: BTreeMap<String, String>,
    pub policy: Policy,
    interests: Vec<EventKindTag>,
}

impl BatcherLocal {
    pub fn new(pinned: BTreeMap<String, String>) -> Self {
        BatcherLocal {
            policy: Policy::pinned(&pinned),
            pinned,
            interests: interests(TICK, WAKES),
        }
    }

    pub fn from_settings(settings: &impl task_kernel::Settings) -> Self {
        Self::new(kit::pin(settings, NAME, KEYS))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, CADENCE_MS))
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("batcher.local/boot", STREAM, EventKind::new(TICK, ""))
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[runtime::rows::Part::Map {
    name: "repos",
    drop: &[],
}];

impl Handler for BatcherLocal {
    fn interests(&self) -> &[EventKindTag] {
        &self.interests
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let observed = |carry: &Carry, body: &str| {
            serde_json::from_str::<Snapshot>(body).ok().map(|mut snap| {
                in_flight(view, &ev.stream, &mut snap);
                let (mut next, acts) = decide_with(&self.policy, carry, &snap);
                for (name, repo) in &snap.repos {
                    if let Some(rc) = next.repos.get_mut(name) {
                        rc.look_at_ms = snapshot_look(&self.policy, rc, repo, snap.now_ms)
                            .map_or(0, |at| ev.at + (at - snap.now_ms));
                    }
                }
                // law-a-failure-carries-its-own-explanation: a pass that cuts nothing while
                // members wait says why, once each time the reason changes.
                for line in notes(carry, &next) {
                    eprintln!("{line}");
                }
                (next, acts)
            })
        };
        let outcome = |carry: &Carry, effect: &str, ok: bool, body: &str, input: &str| {
            match serde_json::from_str::<Leg>(input) {
                Ok(leg) => on_outcome(carry, effect, ok, body, &leg, ev.at),
                Err(_) => (
                    Carry {
                        repos: carry.repos.clone(),
                    },
                    vec![],
                ),
            }
        };
        let out = RanOutput::from_event_kind(&ev.kind).unwrap_or_default();
        let ran = |carry: &Carry, r: &UnitRan| on_ran_seeing(carry, r, &out, ev.at, &round_now);
        let legs = |carry: &Carry| {
            let rounds = carry
                .repos
                .values()
                .flat_map(|rc| rc.rounds())
                .filter(|r| {
                    matches!(
                        r.state,
                        State::Corpus | State::Attributing | State::Certifying
                    )
                })
                .filter_map(|r| r.leg);
            rounds
                .chain(
                    carry
                        .repos
                        .values()
                        .flat_map(|rc| rc.images.values().filter_map(|w| w.unit.clone())),
                )
                .collect()
        };
        handle_p2(
            &P2 {
                shape: &SHAPE,
                acts: ACTS,
                emits: EMITS,
                effects: EFFECTS,
                wakes: WAKES,
            },
            view,
            ev,
            On {
                observed,
                outcome,
                ran,
                legs,
                due: |carry: &Carry, now| next_due(&self.policy, carry, now),
            },
        )
    }
}

/// The first time after `now_ms` (the snapshot's clock) that a clock only the snapshot shows changes what `decide` does:
/// an open round's undriven grace, a pause's own-lift bound, a cut hold's end.
pub fn snapshot_look(policy: &Policy, rc: &RepoCarry, repo: &Repo, now_ms: u64) -> Option<u64> {
    let undriven = repo
        .open_round
        .as_ref()
        .filter(|o| !o.driven && o.phase == "opened" && o.age_secs < UNDRIVEN_GRACE_S)
        .map(|o| now_ms + (UNDRIVEN_GRACE_S - o.age_secs) * 1000);
    let own_lift = repo
        .paused
        .as_deref()
        .filter(|text| !text.starts_with("hold:") && rc.pace.pause_lifts < pace::PAUSE_LIFTS_MAX)
        .zip(repo.paused_since)
        .map(|(_, since)| (since + policy.pause_lift_s) * 1000);
    let cut_hold = repo.cut_hold_until.map(|until| until * 1000);
    [undriven, own_lift, cut_hold]
        .into_iter()
        .flatten()
        .filter(|at| *at > now_ms)
        .min()
}

/// The first time after `now_ms` that a clock the carry holds runs out: each leg's start grace, its observe-miss spacing and
/// deadline, a waiting round's outcome bound, a stacked round's void grace, an orphan's wait, and the snapshot's look.
pub fn next_due(policy: &Policy, carry: &Carry, now_ms: u64) -> Option<u64> {
    let mut at = vec![];
    for rc in carry.repos.values() {
        at.push(rc.look_at_ms);
        if let Some(since) = rc.pace.orphan.first().map(|_| rc.pace.orphan_since_ms) {
            at.push(since + policy.orphan_wait_s * 1000);
        }
        for r in rc.rounds() {
            if r.leg.is_some()
                && matches!(
                    r.state,
                    State::Corpus | State::Attributing | State::Certifying
                )
            {
                at.push(r.leg_at_ms + LEG_START_GRACE_MS);
                at.push(
                    r.leg_at_ms
                        + leg_deadline_ms(policy, r.state == State::Attributing, r.members.len())
                        + 1,
                );
                if r.leg_missing > 0 && r.leg_missing < LEG_MISSING_OBSERVES {
                    at.push(now_ms + CADENCE_MS);
                }
            }
            if r.stacked {
                at.push(r.leg_at_ms + VOID_GRACE_MS + 1);
            }
            if let Some(w) = r.waiting.filter(|w| w.state == r.state) {
                at.push(w.since_ms + OUTCOME_WAIT_MS + 1);
                at.push(w.since_ms + VOID_GRACE_MS + 1);
            }
        }
    }
    at.into_iter().filter(|at| *at > now_ms).min()
}

/// The round the store's projection holds for `batch` right now; `None` when this process keeps
/// no projection or the round is not open.
fn round_now(repo: &str, batch: &str) -> Option<Round> {
    let views = store_view::shared()?;
    let view = views.round_view(repo).ok()?;
    let open =
        batcher_cut::io::open_round_of(view.value.rounds.iter().find(|r| r.record.id == batch)?, 0);
    Some(Round {
        id: open.id,
        members: open.members,
        tips: open.tips,
        head: open.head,
        ejected: open.ejected,
        ejected_by: open.ejected_by,
        ..Round::default()
    })
}

/// Each repo of `snap` given the effects of this task the stream has asked for and not had answered.
fn in_flight(view: &Projection, stream: &runtime::event::StreamKey, snap: &mut Snapshot) {
    let mut flying = flying_by_repo(view, stream, |input| {
        serde_json::from_str::<Leg>(input).ok().map(|leg| leg.repo)
    });
    for (name, repo) in &mut snap.repos {
        repo.in_flight = Some(flying.remove(name).unwrap_or_default());
    }
}

/// The names of the effects the stream has requested and not had answered, or that a halt holds
/// for it and has not released, by the repo `repo_of` reads from each one's input.
pub fn flying_by_repo(
    view: &Projection,
    stream: &runtime::event::StreamKey,
    repo_of: impl Fn(&str) -> Option<String>,
) -> BTreeMap<String, Vec<String>> {
    let events = view.events(stream);
    let answered: std::collections::BTreeSet<&runtime::event::EventId> = events
        .iter()
        .filter(|e| {
            [EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT].contains(&e.kind.tag.as_str())
        })
        .filter_map(|e| e.cause.as_ref())
        .collect();
    let body = |e: &Event| serde_json::from_str::<serde_json::Value>(&e.kind.body).ok();
    let requested = events
        .iter()
        .filter(|e| e.kind.tag == EFFECT_REQUESTED && !answered.contains(&e.id))
        .filter_map(body);
    // The resume releases everything held before it, including a release the engine refuses.
    let since_resume = view
        .events(&runtime::event::StreamKey(HALT_STREAM.into()))
        .rsplit(|e| e.kind.tag == SCHEDULER_RESUMED)
        .next()
        .unwrap_or_default();
    let held = since_resume
        .iter()
        .filter(|e| e.kind.tag == EFFECT_HELD)
        .filter_map(body)
        .filter(|b| b["stream"] == stream.0.as_str());
    let mut flying: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for b in requested.chain(held) {
        let (Some(name), Some(input)) = (b["spec"]["name"].as_str(), b["spec"]["input"].as_str())
        else {
            continue;
        };
        if let Some(repo) = repo_of(input) {
            flying.entry(repo).or_default().push(name.to_string());
        }
    }
    flying
}

/// The runners: each effect's real work, in this process. The seam is `batcher_cut::io`, the
/// batcher's own IO library (git as a child, the store through `spira-lc`'s socket, the queue's
/// round verbs where the store has no door yet); every long leg is a unit on `Effects::units`.
pub mod edge {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use batcher_cut::io::{self, Env};
    use batcher_cut::pace;
    use runtime::units::{ScopeSpec, UnitSpec, UNIT_RUN_SCOPE, UNIT_START};

    use super::{Assembled, Landed, Leg, Member, Opened, Promoted, Repo, Round, Snapshot};

    /// Each gate-red row's mark, followed by where the gate recorded the failure when it did.
    pub(super) fn with_failing(
        rows: Vec<(String, String, String)>,
        failing: impl Fn(&str, &str) -> Option<String>,
    ) -> Vec<(String, String, String)> {
        rows.into_iter()
            .map(|(id, tip, mark)| match failing(&id, &tip) {
                Some(at) => (id, tip, format!("{mark}; {at}")),
                None => (id, tip, mark),
            })
            .collect()
    }

    use super::Needs;
    use crate::Host;
    use runtime::EffectSpec;

    /// The seam's environment from the pinned config, as the `batcher` binary builds it.
    pub fn env() -> Result<Env, String> {
        let home = spira_config::resolve::locate_home_for_process()?;
        let run = PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?);
        batcher_cut::env_from_cfg(home, run, None)
    }

    pub fn leg(spec: &EffectSpec) -> Result<Leg, String> {
        serde_json::from_str(&spec.input).map_err(|e| format!("{}: bad input: {e}", spec.name))
    }

    fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }

    fn core_members(members: &[(String, String)]) -> Vec<batcher::core::Member> {
        members
            .iter()
            .map(|(id, tip)| batcher::core::Member {
                id: id.clone(),
                tip: tip.clone(),
                title: String::new(),
                priority: None,
                express: false,
                base_fix: false,
                certified_at: 0,
                stack: BTreeMap::new(),
                blocked_by: vec![],
                provisional: false,
                entangled: vec![],
            })
            .collect()
    }

    pub use task_kernel::unit_env::{base_env, leg_env, with_defaults};

    fn with_base_env(vars: Vec<(String, String)>) -> Result<Vec<(String, String)>, String> {
        Ok(base_env(vars, &spira_config::process::spec()?))
    }

    fn logged(task: &str, key: &str, started: Result<String, String>) -> Result<String, String> {
        match &started {
            Ok(_) => eprintln!("{task}: leg {key} started"),
            Err(why) => eprintln!("{task}: leg {key} did not start: {why}"),
        }
        started
    }

    pub fn start_unit(
        e: &impl Needs,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        logged(task, key, start_unit_quiet(e, task, key, argv, vars, cwd))
    }

    fn start_unit_quiet(
        e: &impl Needs,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        let units = e.units().ok_or("no unit manager configured")?;
        let mut vars = with_base_env(vars)?;
        vars.extend(forge::spend::env_for(task));
        let unit = UnitSpec {
            task: task.into(),
            key: key.into(),
            argv,
            env: vars,
            cwd,
        };
        let quota = std::env::var("ROUND_CPU_QUOTA")
            .ok()
            .and_then(|q| q.trim().trim_end_matches('%').parse::<u32>().ok());
        let cpu_weight = spira_config::process::build_cpu_weight()?;
        if quota.is_some() {
            let scope = round_scope_spec(unit.clone(), quota, cpu_weight);
            if let Ok(h) = runtime::units::effect(units, UNIT_RUN_SCOPE, &json(&scope)?) {
                return Ok(h);
            }
        }
        let start = runtime::units::StartSpec {
            unit,
            props: runtime::units::UnitProps {
                cpu_weight: Some(cpu_weight),
                ..Default::default()
            },
        };
        runtime::units::effect(units, UNIT_START, &json(&start)?)
    }

    pub(super) fn round_scope_spec(
        unit: UnitSpec,
        quota: Option<u32>,
        cpu_weight: u64,
    ) -> ScopeSpec {
        ScopeSpec {
            unit,
            cpu_quota_pct: quota,
            cpu_weight: Some(cpu_weight),
            memory_max_bytes: None,
        }
    }



    /// A leg whose stdout comes back on its `unit.ran` (`UNIT_RUN_SCOPE`): the attribution and
    /// certify legs, judged by their own lines. Under the round's CPU quota when one is set.
    pub fn start_scope(
        e: &impl Needs,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        logged(task, key, start_scope_quiet(e, task, key, argv, vars, cwd))
    }

    fn start_scope_quiet(
        e: &impl Needs,
        task: &str,
        key: &str,
        argv: Vec<String>,
        vars: Vec<(String, String)>,
        cwd: Option<PathBuf>,
    ) -> Result<String, String> {
        let units = e.units().ok_or("no unit manager configured")?;
        let mut vars = with_base_env(vars)?;
        vars.extend(forge::spend::env_for(task));
        let quota = std::env::var("ROUND_CPU_QUOTA")
            .ok()
            .and_then(|q| q.trim().trim_end_matches('%').parse::<u32>().ok());
        let scope = round_scope_spec(
            UnitSpec {
                task: task.into(),
                key: key.into(),
                argv,
                env: vars,
                cwd,
            },
            quota,
            spira_config::process::build_cpu_weight()?,
        );
        runtime::units::effect(units, UNIT_RUN_SCOPE, &json(&scope)?)
    }

    fn attribute_argv(batcher: String, round_vm: &Path, run: &Path, leg: &Leg) -> Vec<String> {
        let mut argv = vec![
            batcher,
            "attribute".into(),
            leg.repo.clone(),
            "--members".into(),
            batcher_cut::attribute::members_arg(&leg.members),
            "--wt".into(),
            leg.wt.clone(),
            "--base".into(),
            leg.base.clone(),
            "--round-vm".into(),
            round_vm.display().to_string(),
        ];
        if !leg.batch.is_empty() {
            argv.extend(["--batch".into(), leg.batch.clone()]);
        }
        if !leg.reds.is_empty() {
            argv.extend(["--suites".into(), leg.reds.join(",")]);
        }
        if leg.after_certify && !leg.batch.is_empty() {
            argv.extend([
                "--after-pass".into(),
                batcher_cut::io::round_results_dir(run, &leg.batch)
                    .display()
                    .to_string(),
            ]);
        } else if !leg.after_pass.is_empty() {
            let pass = Path::new(&leg.after_pass);
            let pass = if pass.is_relative() {
                run.parent().unwrap_or(run).join(pass)
            } else {
                pass.to_path_buf()
            };
            argv.extend(["--after-pass".into(), pass.display().to_string()]);
        }
        argv
    }

    /// `batcher attribute` on the red round: `drive::attribute_round` as one captured leg.
    pub fn attribute_for(task: &str, e: &impl Needs, env: &Env, leg: &Leg) -> Result<String, String> {
        let argv = attribute_argv(
            spira_config::release_env::tool("batcher")?,
            &env.round_vm,
            &env.run,
            leg,
        );
        start_scope(e, task, &leg.unit, argv, home_vars(env), None)
    }

    fn home_vars(env: &Env) -> Vec<(String, String)> {
        vec![
            ("SPIRA_HOME".into(), env.home.display().to_string()),
            ("SPIRA_RUN".into(), env.run.display().to_string()),
        ]
    }

    /// The probe: every admitted `queue.local` repo's pool, open round, base and hold.
    pub fn observe(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let carried: super::Carry = serde_json::from_str(&spec.input).unwrap_or_default();
        let env = env()?;
        io::lc_forget(&env);
        let enabled = spira_config::process::cfg("SPIRA_BATCHER_ENABLE")?.trim() != "0";
        let reg = io::registry(&env);
        let mut snap = Snapshot {
            now_ms: spira_config::vtime::now_epoch() * 1000,
            ..Snapshot::default()
        };
        let units = e.units();
        for name in reg
            .names()
            .into_iter()
            .filter(|n| reg.land(n) == "queue.local" && (enabled || n != reg.home_repo()))
        {
            let repo = batcher_cut::find_repo(&env, &name)?;
            let mut seen = observe_repo(&env, &repo, units)?;
            seen.live_legs = live_legs(e);
            seen.scoped_batches = scoped_batches(e, &name, &carried);
            seen.images_present = carried
                .repos
                .get(&name)
                .map(|rc| super::images_held(rc, &host_holds_image))
                .unwrap_or_default();
            seen.image_trees = image_trees(&env.run, &name);
            seen.recuts = overrides(&env.run, &name, carried.repos.get(&name));
            (seen.settled, seen.landed) = carried
                .repos
                .get(&name)
                .map(|rc| settled_batches(&env, rc, &seen))
                .unwrap_or_default();
            snap.repos.insert(name.clone(), seen);
        }
        snap.registry_landed = registry_landed(&env);
        json(&snap)
    }

    /// The overrides the repo's carry can still use; the rest are removed. A repo with no carry
    /// is left alone: nothing then says an override is of no use.
    fn overrides(run: &Path, repo: &str, rc: Option<&super::RepoCarry>) -> Vec<pace::Recut> {
        let files = pace::Files::new(run, repo);
        if let Some(rc) = rc {
            files.prune_recuts(|r| rc.unjudged.iter().any(|u| u.usable(r)));
        }
        files.recuts()
    }

    /// The check round-vm makes of the host store before it places a round there.
    pub fn host_holds_image(tag: &str) -> bool {
        spira_config::bounded::bounded("podman")
            .args(round_vm::host::image_exists_args(tag))
            .output()
            .is_ok_and(|o| o.status.success())
    }

    /// An unreadable unit is an error, never "not running": its checkout may be in use.
    fn unit_running(e: &impl Needs, task: &str, key: &str) -> Result<bool, String> {
        use runtime::units::{UnitFacts, UnitHandle, UnitState};
        let units = e.units().ok_or("no unit manager configured")?;
        let handle = UnitHandle::of(task, key).map_err(|e| e.0)?;
        let facts = runtime::units::effect(units, runtime::units::UNIT_FACTS, &json(&handle)?)?;
        let facts: UnitFacts =
            serde_json::from_str(&facts).map_err(|e| format!("unit facts of {key}: {e}"))?;
        Ok(matches!(
            facts.state,
            UnitState::Active | UnitState::Activating
        ))
    }

    pub fn image_tree(run: &Path, repo: &str, tag: &str) -> PathBuf {
        run.join("worktree").join(format!(".image-{repo}-{tag}"))
    }

    /// The tags of `repo`'s build checkouts under `run`.
    pub fn image_trees(run: &Path, repo: &str) -> Vec<String> {
        let dir = run.join("worktree");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(why) => {
                eprintln!(
                    "{}: cannot list the image checkouts in {}: {why}",
                    super::NAME,
                    dir.display()
                );
                return vec![];
            }
        };
        let prefix = format!(".image-{repo}-");
        let is_tag = |tag: &str| {
            tag.len() == 12 && tag.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        };
        let mut tags: Vec<String> = entries
            .filter_map(|e| {
                let name = e.ok()?.file_name().to_str()?.to_string();
                let rest = name.strip_prefix(&prefix)?;
                let tag = rest.strip_suffix(".log").unwrap_or(rest);
                is_tag(tag).then(|| tag.to_string())
            })
            .collect();
        tags.sort();
        tags.dedup();
        tags
    }

    /// Cuts the build's checkout and starts the build as its own unit, a scope so that what it
    /// wrote comes back on its `unit.ran`. A build of the tag already running is left alone.
    pub fn start_image_build(
        e: &impl Needs,
        repo: &batcher_cut::io::Repo,
        run: &Path,
        testenv: String,
        vars: Vec<(String, String)>,
        leg: &Leg,
    ) -> Result<String, String> {
        if unit_running(e, super::NAME, &leg.unit)? {
            return Ok("{}".into());
        }
        let tree = image_tree(run, &leg.repo, &leg.image);
        let units = e.units().ok_or("no unit manager configured")?;
        let live = || runtime::units::live_repo_round_units(units, &repo.name);
        io::worktree_remove_with(repo, &tree, &live)?;
        io::worktree_reset_with(repo, &tree, &leg.head, &live)?;
        let log = run
            .join("worktree")
            .join(super::image_log_name(&leg.repo, &leg.image));
        let argv = vec![
            testenv,
            "container".into(),
            "image".into(),
            "--tree".into(),
            tree.display().to_string(),
            "--keep-log".into(),
            log.display().to_string(),
        ];
        start_scope(e, super::NAME, &leg.unit, argv, vars, None)
    }

    pub fn image_build(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        start_image_build(
            e,
            &repo_of(&env, &leg)?,
            &env.run,
            spira_config::release_env::tool("testenv")?,
            home_vars(&env),
            &leg,
        )
    }

    pub fn remove_image_tree(
        e: &impl Needs,
        repo: &batcher_cut::io::Repo,
        run: &Path,
        leg: &Leg,
    ) -> Result<String, String> {
        if !unit_running(e, super::NAME, &leg.unit)? {
            let units = e.units().ok_or("no unit manager configured")?;
            io::worktree_remove_with(repo, &image_tree(run, &leg.repo, &leg.image), &|| {
                runtime::units::live_repo_round_units(units, &repo.name)
            })?;
            if !leg.log.is_empty() {
                remove_log(&run.join("worktree").join(&leg.log))?;
            }
        }
        Ok("{}".into())
    }

    fn remove_log(log: &Path) -> Result<(), String> {
        match std::fs::remove_file(log) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("{}: {e}", log.display()))
            }
            _ => Ok(()),
        }
    }

    /// What `image_rework` does to the world: the lifecycle, the bead's notes and the kept log.
    pub trait ReworkIo {
        fn gate_red(
            &mut self,
            id: &str,
            tip: &str,
            step: &str,
            message: &str,
        ) -> Result<(), String>;
        fn send_back(&mut self, id: &str, tip: &str, text: &str) -> Result<(), String>;
        fn note(&mut self, id: &str, text: &str) -> Result<(), String>;
        fn read_log(&self) -> Option<String>;
        fn remove_log(&mut self) -> Result<(), String>;
    }

    struct LiveRework<'a> {
        env: &'a Env,
        log: PathBuf,
    }

    impl ReworkIo for LiveRework<'_> {
        fn gate_red(
            &mut self,
            id: &str,
            tip: &str,
            step: &str,
            message: &str,
        ) -> Result<(), String> {
            io::lc_gate_red_at(
                self.env,
                id,
                tip,
                lifecycle::reason::GateRedReason::ImageBuild.as_str(),
                step,
                message,
            )
        }
        fn send_back(&mut self, id: &str, tip: &str, text: &str) -> Result<(), String> {
            io::lc_send_back(self.env, id, tip, text, "batcher")
        }
        fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
            io::bead_note(self.env, id, text)
        }
        fn read_log(&self) -> Option<String> {
            std::fs::read(&self.log)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        }
        fn remove_log(&mut self) -> Result<(), String> {
            remove_log(&self.log)
        }
    }

    pub fn image_rework(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let log = env.run.join("worktree").join(&leg.log);
        rework_members(&mut LiveRework { env: &env, log }, &leg)
    }

    /// Sends each member of a failed image build back to REWORK at its tip, with the failing step
    /// for its builder; a member that moved is skipped.
    pub fn rework_members(io: &mut dyn ReworkIo, leg: &Leg) -> Result<String, String> {
        let log = io.read_log();
        let step = log.as_deref().map(testenv::container::failing_step);
        let header = step
            .and_then(|s| s.lines().next())
            .filter(|l| testenv::container::is_step_header(l))
            .unwrap_or("")
            .to_string();
        let hand = format!(
            "Build the image by hand from a checkout of {} with `{}`",
            leg.head,
            spira_config::recipe::HAND_BUILD
        );
        let evidence = match (leg.cause.as_str(), step) {
            ("exit", Some(step)) => step.to_string(),
            ("exit", None) => format!(
                "{}\n(the kept build log was absent; this is the build unit's captured output)",
                leg.why
            ),
            ("wall", _) => format!(
                "{}\n{}",
                leg.why,
                if header.is_empty() {
                    "no STEP in the build log".to_string()
                } else {
                    format!("furthest step: {header}")
                }
            ),
            _ => format!(
                "The build harness failed and the tree is not known red: {}",
                leg.why
            ),
        };
        let note = format!(
            "The testenv image {} did not build.\n{evidence}\n{hand}",
            leg.image
        );
        let summary = if header.is_empty() {
            leg.why.lines().next().unwrap_or("").to_string()
        } else {
            header
        };
        for (id, tip) in &leg.members {
            if let Err(why) = io.gate_red(id, tip, "image-build", &summary) {
                if !why.contains("moved since screening") {
                    return Err(format!("{id}: {why}"));
                }
                eprintln!("{}: image rework of {id} skipped: {why}", super::NAME);
                continue;
            }
            let sent = io
                .send_back(id, tip, &note)
                .and_then(|()| io.note(id, &note));
            if let Err(why) = sent {
                eprintln!(
                    "{}: {id} sent back for image {} but its evidence was not written: {why}",
                    super::NAME,
                    leg.image
                );
            }
        }
        io.remove_log()?;
        Ok("{}".into())
    }

    pub fn image_clean(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        remove_image_tree(e, &repo_of(&env, &leg)?, &env.run, &leg)
    }

    /// The batches of `rc`'s leg-driven rounds that the queue no longer holds open and the
    /// lifecycle reports LANDED or ABANDONED; a batch the store cannot say is not settled.
    fn settled_batches(
        env: &Env,
        rc: &super::RepoCarry,
        seen: &Repo,
    ) -> (Vec<String>, Vec<String>) {
        let settled: Vec<(String, bool)> = rc
            .rounds()
            .into_iter()
            .filter(|r| super::lifecycle_driven(r.state))
            .filter_map(|r| r.batch)
            .filter(|b| !seen.open_rounds().any(|o| &o.id == b))
            .filter_map(|b| {
                let shown = io::lcq_held(env, &["show-batch", &b])
                    .ok()
                    .and_then(|out| serde_json::from_str::<serde_json::Value>(&out).ok());
                match shown
                    .as_ref()
                    .and_then(|v| v.get("state"))
                    .and_then(|s| s.as_str())
                {
                    Some("LANDED") => Some((b, true)),
                    Some("ABANDONED") => Some((b, false)),
                    _ => None,
                }
            })
            .collect();
        let landed = settled
            .iter()
            .filter(|(_, l)| *l)
            .map(|(b, _)| b.clone())
            .collect();
        (settled.into_iter().map(|(b, _)| b).collect(), landed)
    }

    /// The beads the registry's rows name that the lifecycle reports LANDED; empty, said on stderr, when either read fails.
    fn registry_landed(env: &Env) -> Vec<String> {
        if env.test_registry_bin.is_none() {
            return vec![];
        }
        let ids = match batcher_cut::io::registry_row_beads(env) {
            Ok(ids) => ids,
            Err(why) => {
                eprintln!("{}: cannot read the registry's rows: {why}", super::NAME);
                return vec![];
            }
        };
        match batcher_cut::io::lc_rows_of(env, &ids) {
            Ok(rows) => rows
                .iter()
                .filter(|r| r.get("state").and_then(|s| s.as_str()) == Some("LANDED"))
                .filter_map(|r| r.get("id").and_then(|i| i.as_str()))
                .map(String::from)
                .collect(),
            Err(why) => {
                eprintln!(
                    "{}: cannot read the lifecycle state of the registry's beads: {why}",
                    super::NAME
                );
                vec![]
            }
        }
    }

    /// The keys of this task's leg units the manager lists as running; `None` when it cannot say.
    fn live_legs(e: &impl Needs) -> Option<Vec<String>> {
        let units = e.units()?;
        let listed = runtime::units::effect(
            units,
            runtime::units::UNIT_LIST,
            &json(&runtime::units::task_glob(super::NAME)).ok()?,
        )
        .ok()?;
        let all: Vec<runtime::units::UnitDetail> = serde_json::from_str(&listed).ok()?;
        Some(super::running_legs(&all))
    }

    /// Of the carried batches, those with a pass running; `None` when the manager cannot say.
    /// A scope whose pass has exited is stopped here, said on stderr, so a daemon left in it
    /// cannot hold the round's certify.
    fn scoped_batches(e: &impl Needs, repo: &str, carried: &super::Carry) -> Option<Vec<String>> {
        scoped_batches_in(e.units()?, repo, carried)
    }

    pub fn scoped_batches_in(
        units: &dyn runtime::units::Units,
        repo: &str,
        carried: &super::Carry,
    ) -> Option<Vec<String>> {
        let mut live = vec![];
        for batch in carried
            .repos
            .get(repo)?
            .rounds()
            .into_iter()
            .filter_map(|r| r.batch)
        {
            match runtime::units::stop_ended_pass_scopes(units, repo, &batch) {
                Ok(lines) => lines
                    .iter()
                    .for_each(|l| eprintln!("batcher.local: {repo} {batch}: {l}")),
                Err(why) => eprintln!(
                    "batcher.local: {repo} {batch}: cannot stop an ended pass scope: {why}"
                ),
            }
            if runtime::units::round_scope_live(units, repo, &batch).ok()? {
                live.push(batch);
            }
        }
        Some(live)
    }

    /// Whether the manager runs round-recert's driver unit for `batch`, bare or under a lease token.
    /// A manager that errs reads as driven: no land is started on a guess; with none, undriven.
    pub fn recert_driven(units: Option<&dyn runtime::units::Units>, batch: &str) -> bool {
        let Some(units) = units else { return false };
        let bare = release::round_recert::unit_for(batch);
        [format!("{bare}.service"), format!("{bare}-*.service")]
            .iter()
            .any(|glob| units.list(glob).map_or(true, |l| super::recert_live(&l)))
    }

    /// The queue's open round as the task sees it, with what only the host can say about it.
    pub fn round_of(
        r: io::OpenRound,
        driven: bool,
        unfit: Option<String>,
        gate_red: Vec<(String, String, String)>,
    ) -> Round {
        Round {
            id: r.id,
            members: r.members,
            tips: r.tips,
            head: r.head,
            base: r.base,
            worktree: r.worktree,
            driven,
            red: r.red,
            red_suites: r.red_suites,
            ejected: r.ejected,
            ejected_by: r.ejected_by,
            age_secs: r.age_secs,
            unfit,
            phase: r.phase,
            gate_red,
        }
    }

    fn observe_repo(
        env: &Env,
        repo: &batcher_cut::io::Repo,
        units: Option<&dyn runtime::units::Units>,
    ) -> Result<Repo, String> {
        let sifted = io::sifted_tips(env)?;
        let (certified, left_out) = io::certified_pool_left_out(env, repo)?;
        let pool: Vec<Member> = certified
            .into_iter()
            .map(|m| {
                let sifted = sifted.get(&m.id).cloned();
                Member::read(m, sifted)
            })
            .collect();
        let blockers = pool.iter().flat_map(|m| m.deps.clone()).collect();
        let branch_tips = pool.iter().map(|m| (m.id.clone(), m.tip.clone())).collect();
        let mut open = io::open_rounds(env, repo)?.into_iter().map(|r| {
            let driven = io::certify_driven(env, &repo.name, &r.id) || recert_driven(units, &r.id);
            let unfit = io::round_certifiable(env, repo, &r.id).err();
            let queue = landing_pass::gateq::GateQueue::new(&env.run);
            let gate_red = with_failing(io::gate_red_rows(env, &r.members), |id, tip| {
                queue.failing_at(&repo.name, &format!("spira/{id}"), tip)
            });
            round_of(r, driven, unfit, gate_red)
        });
        let open_round = open.next();
        let open_above: Vec<Round> = open.collect();
        let Holds {
            stopped,
            stop_why,
            paused,
            paused_since,
            unread: holds_unread,
            persons_stop,
        } = holds(&env.run, &repo.name);
        let pause_evidence = paused
            .as_deref()
            .filter(|p| !p.starts_with("hold:"))
            .and_then(|_| io::red_test_line(&env.run));
        let cut_hold = cut_hold_in_force(&env.queue_dir, &repo.name);
        let cut_hold_until = cut_hold_until(&env.queue_dir, &repo.name);
        let unfit = open_round.as_ref().and_then(|r| r.unfit.clone());
        let base_sha = if open_round.is_some() {
            io::resolve_base_sha(repo).unwrap_or_default()
        } else {
            io::resolve_base_sha(repo)?
        };
        Ok(Repo {
            pool,
            blockers,
            branch_tips,
            open_round,
            open_above,
            base_sha,
            stopped,
            stop_why,
            cut_hold,
            cut_hold_until,
            paused,
            paused_since,
            pause_evidence,
            holds_unread,
            persons_stop,
            unfit,
            left_out,
            conditions_over: io::conditions_over(env, repo),
            ..Repo::default()
        })
    }

    pub fn refuse_if_cut_held(queue_dir: &std::path::Path, repo: &str) -> Result<(), String> {
        match cut_hold_in_force(queue_dir, repo) {
            Some(h) => Err(format!(
                "{repo}: cut held by {h} — no cut until it lifts or its holder ends"
            )),
            None => Ok(()),
        }
    }

    pub fn cut_hold_until(queue_dir: &std::path::Path, repo: &str) -> Option<u64> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        spira_config::cut_hold::held(queue_dir, repo, now).map(|h| h.until)
    }

    pub fn cut_hold_in_force(queue_dir: &std::path::Path, repo: &str) -> Option<String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        spira_config::cut_hold::held(queue_dir, repo, now)
            .map(|h| format!("{} ({}) until {}", h.owner, h.reason, h.until))
    }

    pub(super) struct Holds {
        pub stopped: bool,
        pub stop_why: Option<String>,
        pub paused: Option<String>,
        pub paused_since: Option<u64>,
        pub unread: bool,
        pub persons_stop: bool,
    }

    /// The repo's holds: the scoped stop of its `rounds` lane (and its reason), and the pace's
    /// pause file's text — each told apart, so the hold the pass names is the one that stands.
    pub(super) fn holds(run: &Path, repo: &str) -> Holds {
        let files = batcher_cut::pace::Files::new(run, repo);
        let record = spira_config::scoped_stop::stop_for(run, repo, "rounds");
        let persons_stop = record
            .as_ref()
            .is_some_and(|s| s.owner != batcher_cut::pace::PACE_OWNER);
        let stop = record.map(|s| format!("{}: {} (until: {})", s.owner, s.reason, s.until));
        let read = std::fs::read_to_string(files.pause_file());
        let pause_unread = read
            .as_ref()
            .is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
        let paused = files
            .pause_file()
            .exists()
            .then(|| read.unwrap_or_default());
        // `repo_stops_strict` reads a directory it cannot list as empty.
        let unlisted = std::fs::read_dir(spira_config::scoped_stop::dir(run))
            .is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
        let unread =
            pause_unread || unlisted || spira_config::scoped_stop::repo_stops_strict(run).is_err();
        Holds {
            stopped: stop.is_some(),
            stop_why: stop,
            paused,
            paused_since: files.pause_since(),
            unread,
            persons_stop,
        }
    }

    fn repo_of(env: &Env, leg: &Leg) -> Result<batcher_cut::io::Repo, String> {
        batcher_cut::find_repo(env, &leg.repo)
    }

    pub fn fetch(e: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let repo = repo_of(&env, &leg)?;
        e.refs().fetching(&repo.name, &repo.path, &repo.base, || {
            io::fetch_base(&repo)
        })?;
        Ok("{}".into())
    }

    /// The cut's git half (`cut_new_round_inner` up to the open): the round tree reset to the
    /// base, each member merged in topological order, the core's `combine` over the merges.
    pub fn assemble(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        json(&assemble_on(&env, &repo_of(&env, &leg)?, &leg)?)
    }

    /// The ids of `ahead` that touched one of `files`; every one of them when git ties none to it.
    fn touching(
        repo: &batcher_cut::io::Repo,
        base: &str,
        files: &[String],
        ahead: &[(String, String)],
    ) -> Vec<String> {
        let ids = |m: &[(String, String)]| m.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let touched: Vec<(String, String)> = ahead
            .iter()
            .filter(|m| io::sibling_conflict(repo, base, files, std::slice::from_ref(*m)).is_some())
            .cloned()
            .collect();
        if touched.is_empty() {
            ids(ahead)
        } else {
            ids(&touched)
        }
    }

    /// [`assemble`] on a resolved repo.
    pub fn assemble_on(
        env: &Env,
        repo: &batcher_cut::io::Repo,
        leg: &Leg,
    ) -> Result<Assembled, String> {
        let Some(_lock) = io::try_lock(env, &repo.name)? else {
            return Err(format!("{}: another operation holds the lock", repo.name));
        };
        refuse_if_cut_held(&env.queue_dir, &repo.name)?;
        let base = io::resolve_base_sha(repo)?;
        let sorted = batcher::core::topo_order(&core_members(&leg.members));
        let sequenced = batcher::core::stack_sequencing(&sorted);
        let (wt, at) = if leg.onto.is_empty() {
            (
                env.run
                    .join("worktree")
                    .join(format!(".batcher-{}", repo.name)),
                base.clone(),
            )
        } else {
            (
                env.run.join("worktree").join(format!(
                    ".batcher-{}-{}",
                    repo.name,
                    &super::digest(&leg.round_key)[..12]
                )),
                leg.onto.clone(),
            )
        };
        let cleared = io::worktree_reset(repo, &wt, &at)?;
        let named: Vec<&str> = sorted.iter().map(|m| m.id.as_str()).collect();
        let round = format!("{} of {}", leg.key, named.join(" "));
        let mut merges = BTreeMap::new();
        let mut conflicts = Vec::new();
        let mut base_conflicts = Vec::new();
        let mut details = BTreeMap::new();
        let mut ahead = leg.below.clone();
        for m in &sorted {
            let merged = io::merge_member(env, &wt, &m.id, &m.tip);
            match merged {
                batcher::core::MergeResult::Ok => ahead.push((m.id.clone(), m.tip.clone())),
                batcher::core::MergeResult::Conflict => {
                    let with_base = io::base_conflict(repo, &base, &m.tip);
                    if with_base.is_some() {
                        base_conflicts.push(m.id.clone());
                    }
                    conflicts.push((m.id.clone(), m.tip.clone()));
                    let round_files = io::conflict_files(&wt, "HEAD", &m.tip).unwrap_or_default();
                    let ahead = touching(repo, &base, &round_files, &ahead);
                    details.insert(
                        m.id.clone(),
                        io::MergeConflict {
                            tip: m.tip.clone(),
                            base: base.clone(),
                            landing_ref: repo.base.clone(),
                            round: round.clone(),
                            base_files: with_base.unwrap_or_default(),
                            round_files,
                            ahead,
                        },
                    );
                }
                _ => {}
            }
            merges.insert(m.id.clone(), merged);
        }
        let combined = batcher::core::combine(&batcher::core::CombineInput {
            pool: &sorted,
            merges: &merges,
            deleted_suites: &BTreeMap::new(),
            sequenced: &sequenced,
            siblings: &BTreeMap::new(),
        });
        Ok(Assembled {
            merged: combined
                .merged
                .iter()
                .map(|m| (m.id.clone(), m.tip.clone()))
                .collect(),
            own_testenv: batcher_cut::declares_own_testenv(&wt),
            wt: wt.display().to_string(),
            base,
            conflicts,
            base_conflicts,
            details,
            cleared,
        })
    }

    /// What the machine is told of an opened round; one an override allowed says so on record.
    pub(super) fn opened_on(run: &Path, leg: &Leg, batch: String) -> Opened {
        if !leg.recut.is_empty() {
            pace::Files::new(run, &leg.repo).record_recut_use(
                "cut",
                &batch,
                &leg.recut,
                spira_config::vtime::now_epoch(),
            );
        }
        Opened {
            batch,
            ..Opened::default()
        }
    }

    pub fn round_open(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let repo = repo_of(&env, &leg)?;
        let Some(_lock) = io::try_lock(&env, &repo.name)? else {
            return Err(format!("{}: another operation holds the lock", repo.name));
        };
        io::reap_attribution_branches(super::NAME, &repo);
        match io::round_open_or_refused(
            &env,
            &repo,
            std::path::Path::new(&leg.wt),
            &core_members(&leg.members),
        )? {
            io::OpenOutcome::Opened(batch) => json(&opened_on(&env.run, &leg, batch)),
            io::OpenOutcome::Refused(refused, line) => {
                for r in &refused {
                    eprintln!(
                        "{} {}: queue round open refused {} ({}): {} — cutting without it",
                        super::NAME,
                        repo.name,
                        r.id,
                        r.kind,
                        r.why
                    );
                }
                eprintln!("{} {}: {line}", super::NAME, repo.name);
                json(&opened_refusing(refused))
            }
        }
    }

    /// What the machine is told of a refused open.
    pub fn opened_refusing(refused: Vec<io::Refused>) -> Opened {
        let images = refused
            .iter()
            .filter_map(|r| Some((r.id.clone(), r.image.clone()?)))
            .collect();
        Opened {
            refused: refused.into_iter().map(|r| (r.id, r.kind, r.why)).collect(),
            images,
            ..Opened::default()
        }
    }

    /// The corpus leg: `round-vm run` on the round tree, as a unit; it ends on its `unit.ran`.
    pub fn corpus(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        corpus_for(super::NAME, e, spec)
    }

    /// The corpus leg of `task`'s round.
    pub fn corpus_for(task: &str, e: &impl Needs, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        if leg.why == super::ATTRIBUTE {
            return attribute_for(task, e, &env, &leg);
        }
        let repo = repo_of(&env, &leg)?;
        if !leg.batch.is_empty() {
            io::try_round_pass_start(&env, &repo, &leg.batch)?;
        }
        let wt = PathBuf::from(&leg.wt);
        let results = super::round_results(&leg.wt, &leg.unit);
        let argv = corpus_argv(
            &env.round_vm,
            [env.wall_secs.to_string(), env.maxpar.to_string()],
            &wt,
            &results,
            &repo.base,
            &leg.batch,
        );
        start_unit(e, task, &leg.unit, argv, home_vars(&env), None)
    }

    fn corpus_argv(
        round_vm: &Path,
        [wall_secs, maxpar]: [String; 2],
        wt: &Path,
        results: &Path,
        base: &str,
        batch: &str,
    ) -> Vec<String> {
        ["timeout", "-k", "10", &wall_secs]
            .iter()
            .map(|s| s.to_string())
            .chain([
                round_vm.display().to_string(),
                "run".into(),
                wt.display().to_string(),
                "--maxpar".into(),
                maxpar,
                "--results-dir".into(),
                results.display().to_string(),
                "--base".into(),
                base.to_string(),
            ])
            .chain(
                (!batch.is_empty())
                    .then(|| ["--lint-batch", batch, "--progress-batch", batch].map(str::to_string))
                    .into_iter()
                    .flatten(),
            )
            .collect()
    }

    /// A round staged behind the open one: `queue round stage`, as a unit.
    pub fn stage(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let file = env.run.join(format!("round-stage-{}.members", leg.unit));
        std::fs::write(
            &file,
            leg.members
                .iter()
                .map(|(i, t)| format!("{i}:{t}\n"))
                .collect::<String>(),
        )
        .map_err(|e| format!("{}: {e}", file.display()))?;
        let argv = vec![
            env.queue_bin.display().to_string(),
            "round".into(),
            "stage".into(),
            leg.repo.clone(),
            "--members-file".into(),
            file.display().to_string(),
            "--worktree".into(),
            leg.wt.clone(),
            "--by".into(),
            "batcher".into(),
        ];
        start_unit(e, super::NAME, &leg.unit, argv, home_vars(&env), None)
    }

    /// The staged round's own pass: `queue round stage-test`, as a unit.
    pub fn stage_test(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let argv = vec![
            env.queue_bin.display().to_string(),
            "round".into(),
            "stage-test".into(),
            leg.repo.clone(),
            "--by".into(),
            "batcher".into(),
        ];
        start_unit(e, super::NAME, &leg.unit, argv, home_vars(&env), None)
    }

    /// Records the red tip, then ejects: a refused eject still keeps the tip out of the next cut.
    pub fn record_then_eject(
        run: &Path,
        repo: &str,
        id: &str,
        tip: &str,
        eject: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        batcher_cut::redtip::record(run, repo, id, tip);
        eject()
    }

    pub fn eject(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        if leg.key.ends_with(super::RELEASE_KEY) {
            io::round_eject_release_refused(
                &env,
                &repo_of(&env, &leg)?,
                &leg.batch,
                &leg.bead,
                &leg.why,
            )?;
            return Ok("{}".into());
        }
        if let Some(held) = &leg.held {
            io::round_eject_held(&env, &repo_of(&env, &leg)?, &leg.batch, held)?;
            return Ok("{}".into());
        }
        Err(format!(
            "eject {}: it is neither a refused release nor a held eject",
            leg.key
        ))
    }

    pub fn eject_gate_red(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let repo = repo_of(&env, &leg)?;
        for (i, id) in leg.bead.split(',').filter(|s| !s.is_empty()).enumerate() {
            io::round_eject_gate_red(
                &env,
                &repo,
                &leg.batch,
                id,
                leg.reds.get(i).map_or("", String::as_str),
            )?;
        }
        Ok("{}".into())
    }

    pub fn withdraw(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        withdraw_on(&env, &leg);
        Ok("{}".into())
    }

    /// [`withdraw`] in a resolved environment.
    pub fn withdraw_on(env: &Env, leg: &Leg) {
        io::lc_withdraw_conflict(env, &leg.bead, &leg.conflict, &leg.why);
    }

    /// `rebase-stale <bead> <repo>`, as a unit.
    pub fn rebase_stale(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let argv = vec![
            env.rebase_stale_bin.display().to_string(),
            leg.bead.clone(),
            leg.repo.clone(),
        ];
        start_unit(e, super::NAME, &leg.unit, argv, home_vars(&env), None)
    }

    /// `queue round certify <batch> <repo>`, as a unit: the repo's own testenv or the gate.
    pub fn certify(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let argv = super::certify_argv(&env.queue_bin.display().to_string(), &leg);
        start_scope(e, super::NAME, &leg.unit, argv, home_vars(&env), None)
    }

    pub fn lc_certify(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        io::lc_certify_round(&env, &leg.members, &leg.round_key);
        Ok("{}".into())
    }

    /// The base `batch`'s record names, which a base-moved refusal rebuilt the round on.
    pub fn rebuilt_base(rounds: &[io::OpenRound], batch: &str) -> Result<String, String> {
        rounds
            .iter()
            .find(|r| r.id == batch)
            .map(|r| r.base.clone())
            .filter(|b| !b.is_empty())
            .ok_or_else(|| no_rebuilt_base(batch))
    }

    fn no_rebuilt_base(batch: &str) -> String {
        format!("round {batch} was refused base-moved and its record carries no base")
    }

    /// What [`land`] answers to a base-moved refusal: [`rebuilt_base`] of the records read now.
    /// `views` is read afresh because a watched projection may not yet hold what `round land` has
    /// just written, and would not refuse.
    pub fn base_moved_landed(
        views: Result<store_view::Projection, String>,
        repo: &str,
        batch: &str,
    ) -> Result<Landed, String> {
        let unread = |e: String| format!("{}: {e}", no_rebuilt_base(batch));
        let views = views.map_err(unread)?;
        let view = views
            .refresh_batches()
            .and_then(|()| views.round_view(repo))
            .map_err(|e| unread(e.to_string()))?;
        let rounds: Vec<_> = view
            .value
            .rounds
            .iter()
            .map(|r| io::open_round_of(r, 0))
            .collect();
        Ok(Landed {
            base_moved: Some(rebuilt_base(&rounds, batch)?),
            ..Landed::default()
        })
    }

    /// `queue round land`, retried while another operation holds the lock; a refusal is an `Err`.
    pub fn land(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let repo = repo_of(&env, &leg)?;
        let run = io::round_land(&env, &repo, &leg.batch)?;
        if io::land_base_moved(run.code) {
            eprintln!(
                "{} {}: queue round land refused base-moved for {} ({}) — certifying it again",
                super::NAME,
                repo.name,
                leg.batch,
                run.refusal
            );
            // A private projection: refreshing the shared watched one would drop its held bead rows.
            let views = spira_store::lc_call::LcClient::configured()
                .and_then(store_view::Projection::configured);
            return json(&base_moved_landed(views, &repo.name, &leg.batch)?);
        }
        if io::land_release_refused(run.code) {
            eprintln!(
                "{} {}: queue round land refused the release of {} ({})",
                super::NAME,
                repo.name,
                leg.batch,
                run.refusal
            );
            let changed: Vec<(String, Vec<String>)> = leg
                .members
                .iter()
                .map(|(id, tip)| (id.clone(), io::changed_paths(&repo, &leg.base, tip)))
                .collect();
            let implicated = io::implicated(&run.refusal, &changed);
            return json(&Landed {
                release_refused: Some(super::ReleaseRefused {
                    line: run.refusal,
                    implicated,
                }),
                ..Landed::default()
            });
        }
        match run.outcome {
            io::LandOutcome::Refused => Err(run.refusal),
            io::LandOutcome::Landed | io::LandOutcome::DeployFault => json(&Landed::default()),
        }
    }

    pub fn abandon(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        if leg.bead == super::NO_DRIVER {
            eprintln!(
                "batcher.local {}: abandoning round {}: {}",
                leg.repo, leg.batch, leg.why
            );
            io::round_abandon(
                &env,
                &repo_of(&env, &leg)?,
                &leg.batch,
                &leg.why,
                super::NO_DRIVER,
            );
            return Ok("{}".into());
        }
        if leg.bead == super::ROUND_UNJUDGED {
            eprintln!(
                "batcher.local {}: abandoning round {}: {}",
                leg.repo, leg.batch, leg.why
            );
            io::round_release_unjudged(&env, &repo_of(&env, &leg)?, &leg.batch, &leg.why);
            return Ok("{}".into());
        }
        if leg.bead == super::ROUND_FLIP_LIMIT {
            eprintln!(
                "batcher.local {}: abandoning round {}: {}",
                leg.repo, leg.batch, leg.why
            );
            io::round_abandon_considered(
                &env,
                &repo_of(&env, &leg)?,
                &leg.batch,
                &leg.why,
                super::ROUND_FLIP_LIMIT,
                &leg.why,
            );
            return Ok("{}".into());
        }
        let why = io::keep_red_evidence(
            &env.run,
            &leg.batch,
            &leg.why,
            &leg.reds,
            spira_config::process::cfg_parse::<u32>("SPIRA_SENDBACK_KEEP_DAYS"),
        );
        io::round_abandon_ejecting(
            &env,
            &repo_of(&env, &leg)?,
            &leg.batch,
            &why,
            "red",
            leg.ejected,
        );
        io::write_local_verdict(&env, &leg.repo, "red", &why);
        Ok("{}".into())
    }

    pub fn promote(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let p = io::round_promote(&env, &repo_of(&env, &leg)?)
            .ok_or("queue round promote named no round")?;
        json(&Promoted {
            batch: p.batch,
            members: p.members,
            attested: p.attested,
        })
    }

    /// `round-recert`: it starts the round's driver in its own unit and returns.
    pub fn redrive(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        io::redrive_round(&repo_of(&env, &leg)?, &leg.batch)?;
        Ok("{}".into())
    }

    /// The incident for a round left open with no driver, keyed by the round.
    pub fn file(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        io::file_orphan_round_incident(&env, &repo_of(&env, &leg)?, &leg.batch, &leg.why)
    }

    /// A round landed: the repo's open local-red incidents are over, and the landed head names the close.
    pub fn supersede_reds(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let repo = repo_of(&env, &leg)?;
        let head = io::resolve_base_sha(&repo)?;
        batcher_cut::io::close_superseded_reds(&repo, &leg.batch, &head);
        Ok("{}".into())
    }

    /// Clears the registry rows of beads the lifecycle reports LANDED; a failure leaves the rows for the next tick.
    pub fn clear_landed(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let ids: Vec<String> = leg.members.iter().map(|(id, _)| id.clone()).collect();
        let cleared = batcher_cut::io::clear_landed_rows(&env, &ids)?;
        if !cleared.is_empty() {
            println!(
                "{}: re-drove the registry clearing for {}: cleared {}",
                super::NAME,
                ids.join(" "),
                cleared.join(" ")
            );
        }
        Ok("{}".into())
    }

    /// Notes each bead the cut left out, once per (cause, tip), as the legacy cut does.
    pub fn note_left_out(_: &impl Host, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let left: Vec<batcher_cut::io::LeftOut> =
            serde_json::from_str(&leg.why).map_err(|e| format!("{}: bad list: {e}", spec.name))?;
        match batcher_cut::io::announce_left_out(&env, &repo_of(&env, &leg)?, &left) {
            0 => Ok("{}".into()),
            n => Err(format!("{n} left-out note(s) failed; they are tried again")),
        }
    }

    /// Ends every live `round-vm` scope of the leg's round, which the stopped leg's own unit does not hold.
    pub fn stop_scopes(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let leg = leg(spec)?;
        if leg.batch.is_empty() {
            return Err(
                "the stopped leg names no round, so no scope of it can be told from another's"
                    .into(),
            );
        }
        let units = e.units().ok_or("no unit manager configured")?;
        runtime::units::stop_pass_scopes(units, &leg.repo, &leg.batch)?;
        Ok("{}".into())
    }

    /// Keeps a certify leg's full output where `leg.key` (relative to the run dir's parent) names it.
    pub fn keep_certify_output(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        let name = std::path::Path::new(&leg.key)
            .file_name()
            .ok_or("no file name to keep the output under")?;
        let dir = env.run.join("rounds");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(name);
        std::fs::write(&path, &leg.why).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok("{}".into())
    }

    /// Files the unattended-pause ask through the alarms delivery path, as the floor ask is filed.
    pub fn pause_ask(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        e.send_ask(&spec.input)
    }

    /// `incident alarm` on the hold's reference, as the sweep's escalations raise theirs.
    pub fn pause_alarm(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let db = spira_config::process::cfg("SPIRA_DB")?;
        raise_pause(
            &db,
            leg(spec)?,
            |r| e.clear_alarm(r),
            |f| e.raise_alarm(f),
        )
    }

    fn raise_pause(
        db: &str,
        leg: Leg,
        clear: impl FnOnce(&str) -> Result<String, String>,
        alarm: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<String, String> {
        if leg.replaces {
            clear(&leg.bead)?;
        }
        let finding = watchtower::incident::Finding {
            actor: "batcher".into(),
            ..watchtower::incident::Finding::new(db, &leg.repo, &leg.why, &leg.why)
        }
        .reference(leg.bead);
        alarm(&serde_json::to_string(&finding).map_err(|e| e.to_string())?)
    }

    /// One serialised finding as `incident alarm`: a deduplicated `alarm/<reference>` condition.
    pub fn alarm(input: &str) -> Result<String, String> {
        let f: watchtower::incident::Finding =
            serde_json::from_str(input).map_err(|e| format!("alarm: {e}"))?;
        match watchtower::incident::alarm_outcome(&f) {
            watchtower::incident::AlarmOutcome::Noted => Ok(format!("noted {}", f.title)),
            watchtower::incident::AlarmOutcome::Deduped => Ok(format!("deduped {}", f.title)),
            watchtower::incident::AlarmOutcome::Failed => {
                Err(format!("incident alarm failed for {}", f.title))
            }
        }
    }

    /// `incident alarm --clear`: the condition `reference` ended.
    pub fn clear(reference: &str) -> Result<String, String> {
        watchtower::incident::clear(reference).map(|()| format!("cleared {reference}"))
    }

    pub fn pause_clear(e: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let run = PathBuf::from(spira_config::process::cfg("SPIRA_RUN")?);
        clear_condition(&run, leg(spec)?, |r| e.clear_alarm(r))
    }

    fn clear_condition(
        run: &Path,
        leg: Leg,
        clear: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<String, String> {
        let said = clear(&leg.bead)?;
        if !leg.recut.is_empty() {
            pace::Files::new(run, &leg.repo).record_recut_use(
                "clear",
                "",
                &leg.recut,
                spira_config::vtime::now_epoch(),
            );
        }
        Ok(said)
    }

    /// The pace's hold: the pause file on a red, the scoped stop on repeated infra faults.
    pub fn pause(_: &impl Needs, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let (env, leg) = (env()?, leg(spec)?);
        apply_pause(&env.run, &leg, spira_config::vtime::now_epoch())?;
        Ok("{}".into())
    }

    fn apply_pause(run: &Path, leg: &Leg, now: u64) -> Result<(), String> {
        let files = batcher_cut::pace::Files::new(run, &leg.repo);
        if leg.bead == "stop" {
            files.stop_rounds(&leg.why, now)?;
        } else if leg.bead == "lift" {
            // A landing past the base the red round's pause was seen on: the pause is the loop's
            // own and ends here; a person's `hold:` is left as it stands.
            match std::fs::read_to_string(files.pause_file()) {
                Ok(text) if !text.starts_with("hold:") => {
                    files.lift_pause("batcher", &leg.why, now)?;
                    eprintln!("{} {}: {}", super::NAME, leg.repo, leg.why);
                }
                _ => {}
            }
        } else {
            files.set_pause(&leg.why, "batcher", &leg.why, now)?;
        }
        Ok(())
    }









}



// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    /// Files an operator ask through the host's alarm delivery; `input` is an [`Ask`].
    fn send_ask(&self, input: &str) -> Result<String, String>;
    /// Raises an `incident alarm` from a serialised finding.
    fn raise_alarm(&self, input: &str) -> Result<String, String>;
    /// Ends the alarm condition `reference`.
    fn clear_alarm(&self, reference: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn units(&self) -> Option<&dyn runtime::units::Units> {
        None
    }
    fn send_ask(&self, _: &str) -> Result<String, String> {
        unreachable!()
    }
    fn raise_alarm(&self, _: &str) -> Result<String, String> {
        unreachable!()
    }
    fn clear_alarm(&self, _: &str) -> Result<String, String> {
        unreachable!()
    }
}

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["batch-ids/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: BatcherLocal::boot,
        cadence_ms: |_| CADENCE_MS,
        files: |s| {
            [
                task_kernel::dirs::repo_map_files(s),
                run_files(s),
                task_kernel::dirs::repo_dirs(|r| s.run_dir().join("rounds-pace").join(r)),
                task_kernel::dirs::repo_dirs(|r| s.queue_dir().join(r)),
                vec![s.run_dir().join("rounds"), s.run_dir().join("worktree")],
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::GATE_JOBS,
            task_kernel::topics::LAND_REF_TOPICS,
            task_kernel::topics::SPIRA_BRANCH_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: EFFECTS,
        runners: {
            use edge as x;
            &[
                (OBSERVE, x::observe),
                (FETCH, x::fetch),
                (ASSEMBLE, x::assemble),
                (ROUND_OPEN, x::round_open),
                (CORPUS, x::corpus),
                (STAGE, x::stage),
                (STAGE_TEST, x::stage_test),
                (NOTE_LEFT_OUT, x::note_left_out),
                (EJECT, x::eject),
                (EJECT_GATE_RED, x::eject_gate_red),
                (WITHDRAW, x::withdraw),
                (REBASE_STALE, x::rebase_stale),
                (CERTIFY, x::certify),
                (LC_CERTIFY, x::lc_certify),
                (LAND, x::land),
                (ABANDON, x::abandon),
                (PROMOTE, x::promote),
                (REDRIVE, x::redrive),
                (FILE, x::file),
                (SUPERSEDE_REDS, x::supersede_reds),
                (CLEAR_LANDED, x::clear_landed),
                (PAUSE, x::pause),
                (PAUSE_ASK, x::pause_ask),
                (PAUSE_ALARM, x::pause_alarm),
                (PAUSE_CLEAR, x::pause_clear),
                (KEEP_CERTIFY_OUTPUT, x::keep_certify_output),
                (STOP_SCOPES, x::stop_scopes),
                (IMAGE_BUILD, x::image_build),
                (IMAGE_CLEAN, x::image_clean),
                (IMAGE_REWORK, x::image_rework),
            ]
        },
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| BatcherLocal::from_settings(s).registration(),
    };
}

fn run_files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
    vec![
        run.to_path_buf(),
        run.join(spira_config::stack_conflict::DIR),
    ]
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("batcher.local.abandon", Store),
        ("batcher.local.assemble", Git),
        ("batcher.local.certify", Unit),
        ("batcher.local.corpus", Unit),
        ("batcher.local.eject", Store),
        ("batcher.local.eject_red", Store),
        ("batcher.local.fetch", Git),
        ("batcher.local.file", Store),
        ("batcher.local.image_build", Unit),
        ("batcher.local.image_clean", Git),
        ("batcher.local.image_rework", Store),
        ("batcher.local.land", Host),
        ("batcher.local.lc_certify", Store),
        ("batcher.local.note_left_out", Store),
        ("batcher.local.observe", Store),
        ("batcher.local.pause", Store),
        ("batcher.local.pause_ask", Store),
        ("batcher.local.pause_alarm", Store),
        ("batcher.local.pause_clear", Store),
        ("batcher.local.promote", Git),
        ("batcher.local.rebase_stale", Unit),
        ("batcher.local.keep_certify_output", Host),
        ("batcher.local.stop_scopes", Unit),
        ("batcher.local.redrive", Unit),
        ("batcher.local.round_open", Store),
        ("batcher.local.stage_test", Git),
        ("batcher.local.supersede_reds", Store),
        ("batcher.local.clear_landed", Store),
        ("batcher.local.stage", Unit),
        ("batcher.local.withdraw", Store),
    ]
};

#[cfg(test)]
mod decisions {
    use super::*;
    use batcher::core;
    use batcher_cut::attribute::Attribution;
    use runtime::units::Exit;

    const R: &str = "repo-a";
    const NOW: u64 = 1_000_000_000;

    fn member(id: &str) -> Member {
        Member {
            id: id.into(),
            state: "CERTIFIED".into(),
            tip: format!("tip-{id}"),
            sifted_tip: Some(format!("tip-{id}")),
            ..Member::default()
        }
    }

    fn pooled(ids: &[&str]) -> Repo {
        Repo {
            pool: ids.iter().map(|i| member(i)).collect(),
            base_sha: "base0".into(),
            ..Repo::default()
        }
    }

    fn snap(repo: Repo) -> Snapshot {
        Snapshot {
            repos: [(R.to_string(), repo)].into(),
            now_ms: NOW,
            ..Snapshot::default()
        }
    }

    fn rc(c: &Carry) -> &RepoCarry {
        c.repos.get(R).expect("a carry for the repo")
    }

    fn state_of(c: &Carry) -> State {
        c.repos.get(R).map(|r| r.state).unwrap_or_default()
    }

    fn effects(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.effect.as_str()).collect()
    }

    fn leg_of(acts: &[Act], effect: &str) -> Leg {
        let a = acts.iter().find(|a| a.effect == effect).expect(effect);
        serde_json::from_str(&a.input).expect("leg input")
    }

    fn members(ids: &[&str]) -> Vec<(String, String)> {
        ids.iter()
            .map(|i| (i.to_string(), format!("tip-{i}")))
            .collect()
    }

    fn assembled_body(ids: &[&str]) -> String {
        serde_json::to_string(&Assembled {
            merged: members(ids),
            wt: "wt0".into(),
            base: "base0".into(),
            ..Assembled::default()
        })
        .unwrap()
    }

    fn opened_body(batch: &str) -> String {
        serde_json::to_string(&Opened {
            batch: batch.into(),
            ..Opened::default()
        })
        .unwrap()
    }

    fn cut(ids: &[&str]) -> (Carry, Leg) {
        let (carry, acts) = decide(&Carry::default(), &snap(pooled(ids)));
        (carry, leg_of(&acts, ASSEMBLE))
    }

    fn opened(ids: &[&str]) -> (Carry, Vec<Act>) {
        let (carry, leg) = cut(ids);
        on_outcome(&carry, ASSEMBLE, true, &assembled_body(ids), &leg, NOW)
    }

    fn certifying(ids: &[&str]) -> (Carry, Vec<Act>) {
        let (carry, _) = opened(ids);
        let leg = Leg::on(R);
        on_outcome(&carry, ROUND_OPEN, true, &opened_body("B1"), &leg, NOW)
    }

    fn ran(carry: &Carry, exit: Exit, said: &str) -> Option<(Carry, Vec<Act>)> {
        let key = rc(carry).leg.clone().expect("a carried leg");
        let r = UnitRan {
            handle: UnitHandle::of(NAME, &key).unwrap(),
            exit,
            duration_ms: 1,
        };
        let out = RanOutput {
            stdout_tail: Some(said.into()),
            stderr_tail: None,
        };
        on_ran_with(carry, &r, &out, NOW + 10)
    }

    fn attributing(ids: &[&str]) -> Carry {
        let (carry, _) = certifying(ids);
        ran(&carry, Exit::Code(1), "").unwrap().0
    }

    fn landing(ids: &[&str]) -> Carry {
        let (carry, _) = certifying(ids);
        ran(&carry, Exit::Code(0), "").unwrap().0
    }

    fn machine(rc: RepoCarry, below: bool) -> Machine<'static> {
        Machine {
            repo: R,
            rc,
            acts: vec![],
            now_ms: NOW,
            below,
        }
    }

    // ---- the cut

    #[test_id(tunxqls)]
    #[test]
    fn an_idle_repo_with_a_pool_cuts_a_round_by_fetching_then_assembling_in_merge_order() {
        let mut repo = pooled(&["b1", "b2"]);
        repo.pool[0].deps = vec!["b2".into()];
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        assert_eq!(state_of(&carry), State::Assembling);
        assert_eq!(effects(&acts), [FETCH, ASSEMBLE]);
        let fetch = leg_of(&acts, FETCH);
        assert_eq!(
            (fetch.base.as_str(), acts[0].key.as_str()),
            ("base0", "repo-a:base0")
        );
        let asked = leg_of(&acts, ASSEMBLE);
        assert_eq!(asked.members, members(&["b1", "b2"]));
        assert_eq!(
            rc(&carry).round_key.as_deref(),
            Some(asked.round_key.as_str())
        );
        assert!(asked.onto.is_empty());
    }

    #[test_id(tmybxx8)]
    #[test]
    fn an_idle_repo_with_no_pool_cuts_nothing_and_keeps_no_carry() {
        let (carry, acts) = decide(&Carry::default(), &snap(pooled(&[])));
        assert!(acts.is_empty());
        assert!(carry.repos.is_empty());
    }

    #[test_id(thknf8k)]
    #[test]
    fn a_member_with_no_sift_pass_at_its_tip_is_left_out_and_noted() {
        let mut repo = pooled(&["b1", "b2"]);
        repo.pool[0].sifted_tip = Some("older".into());
        let (_, acts) = decide(&Carry::default(), &snap(repo));
        assert_eq!(effects(&acts), [NOTE_LEFT_OUT, FETCH, ASSEMBLE]);
        assert_eq!(leg_of(&acts, ASSEMBLE).members, members(&["b2"]));
        assert!(leg_of(&acts, NOTE_LEFT_OUT).why.contains("b1"));
    }

    #[test_id(tvz45hb)]
    #[test]
    fn a_member_blocked_by_an_unlanded_prerequisite_is_not_cut_and_is_recorded_blocked() {
        let mut repo = pooled(&["b1"]);
        repo.pool[0].deps = vec!["dep".into()];
        repo.blockers = vec!["dep".into()];
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        assert!(!effects(&acts).contains(&ASSEMBLE));
        assert_eq!(rc(&carry).blocked["b1"], "dep");
        assert!(rc(&carry).skip_why.as_deref().unwrap().contains("dep"));
    }

    #[test_id(tu7n923)]
    #[test]
    fn the_cut_is_capped_at_the_policys_member_count() {
        let policy = Policy {
            max_members: 2,
            ..Policy::default()
        };
        let (_, acts) = decide_with(
            &policy,
            &Carry::default(),
            &snap(pooled(&["b1", "b2", "b3"])),
        );
        assert_eq!(leg_of(&acts, ASSEMBLE).members.len(), 2);
        assert!(leg_of(&acts, NOTE_LEFT_OUT).why.contains("b3"));
    }

    #[test_id(t5vfsdm)]
    #[test]
    fn a_stopped_repo_is_held_and_cuts_nothing_until_the_stop_is_lifted() {
        let stopped = Repo {
            stopped: true,
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(stopped));
        assert_eq!(state_of(&carry), State::Held);
        assert_eq!(effects(&acts), [PAUSE_ALARM]);
        assert!(rc(&carry).skip_why.is_some());
        let (carry, acts) = decide(&carry, &snap(pooled(&["b1"])));
        assert_eq!(state_of(&carry), State::Assembling);
        assert_eq!(effects(&acts), [FETCH, ASSEMBLE, PAUSE_CLEAR]);
        assert!(rc(&carry).pause_alarm.is_some());
    }

    #[test_id(tqadcj1)]
    #[test]
    fn a_standing_stop_is_announced_once_and_a_persons_stop_is_never_announced() {
        let stopped = Repo {
            stopped: true,
            ..pooled(&["b1"])
        };
        let (carry, first) = decide(&Carry::default(), &snap(stopped.clone()));
        assert!(leg_of(&first, PAUSE_ALARM).why.contains(R));
        let (_, again) = decide(&carry, &snap(stopped.clone()));
        assert!(again.is_empty());
        let persons = Repo {
            persons_stop: true,
            ..stopped
        };
        let (_, acts) = decide(&Carry::default(), &snap(persons));
        assert!(acts.is_empty());
    }

    #[test_id(t1vlzfn)]
    #[test]
    fn an_alarm_whose_delivery_failed_is_raised_again_on_the_next_tick() {
        let stopped = Repo {
            stopped: true,
            ..pooled(&["b1"])
        };
        let (carry, first) = decide(&Carry::default(), &snap(stopped.clone()));
        let (carry, _) = on_outcome(
            &carry,
            PAUSE_ALARM,
            false,
            "no",
            &leg_of(&first, PAUSE_ALARM),
            NOW,
        );
        assert!(rc(&carry).pause_alarm.as_ref().unwrap().undelivered);
        let (_, again) = decide(&carry, &snap(stopped));
        assert_eq!(effects(&again), [PAUSE_ALARM]);
        assert!(leg_of(&again, PAUSE_ALARM).replaces);
    }

    #[test_id(t81ppxy)]
    #[test]
    fn a_hand_landings_cut_hold_bars_the_cut() {
        let held = Repo {
            cut_hold: Some("ann (landing by hand) until 5".into()),
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(held));
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Held);
        assert!(rc(&carry).skip_why.as_deref().unwrap().contains("ann"));
    }

    #[test_id(to5shrl)]
    #[test]
    fn an_operators_hold_pause_bars_the_cut_however_long_it_stands() {
        let held = Repo {
            paused: Some("hold: maintenance".into()),
            paused_since: Some(1),
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(held));
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Held);
    }

    #[test_id(t3rr4dg)]
    #[test]
    fn a_red_pause_bars_the_cut_while_the_base_is_unmoved_and_lifts_when_it_moves() {
        let paused = Repo {
            paused: Some("red round".into()),
            paused_since: Some(NOW / 1000 - 10),
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(paused.clone()));
        assert_eq!(effects(&acts), [PAUSE_ALARM]);
        assert_eq!(rc(&carry).paused_on.as_deref(), Some("base0"));
        let moved = Repo {
            base_sha: "base1".into(),
            ..paused
        };
        let (carry, acts) = decide(&carry, &snap(moved));
        assert_eq!(leg_of(&acts, PAUSE).bead, "lift");
        assert!(effects(&acts).contains(&ASSEMBLE));
        assert_eq!(state_of(&carry), State::Assembling);
    }

    #[test_id(to5pqsa)]
    #[test]
    fn a_red_pause_held_past_its_own_bound_lifts_itself_once() {
        let policy = Policy {
            pause_lift_s: 100,
            ..Policy::default()
        };
        let paused = Repo {
            paused: Some("red round".into()),
            paused_since: Some(NOW / 1000 - 101),
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide_with(&policy, &Carry::default(), &snap(paused));
        let lift = leg_of(&acts, PAUSE);
        assert_eq!(lift.bead, "lift");
        assert!(lift.key.contains("expired"));
        assert_eq!(rc(&carry).pace.pause_lifts, 1);
        assert!(effects(&acts).contains(&ASSEMBLE));
    }

    #[test_id(tta9dtu)]
    #[test]
    fn a_round_key_whose_cut_assembled_nothing_is_not_cut_again_until_the_pool_changes() {
        let (carry, leg) = cut(&["b1"]);
        let (held, _) = on_outcome(&carry, ASSEMBLE, true, &assembled_body(&[]), &leg, NOW);
        let (same, acts) = decide(&held, &snap(pooled(&["b1"])));
        assert!(!effects(&acts).contains(&ASSEMBLE));
        assert!(rc(&same).skip_why.is_some());
        let (changed, acts) = decide(&held, &snap(pooled(&["b1", "b2"])));
        assert!(effects(&acts).contains(&ASSEMBLE));
        assert_eq!(state_of(&changed), State::Assembling);
    }

    #[test_id(t6jrwqs)]
    #[test]
    fn a_driven_round_in_the_queue_bars_a_further_cut_while_max_open_is_one() {
        let open = Round {
            id: "B9".into(),
            members: vec!["x".into()],
            tips: vec!["tx".into()],
            head: "h9".into(),
            driven: true,
            ..Round::default()
        };
        let repo = Repo {
            open_round: Some(open),
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(t1rr81u)]
    #[test]
    fn a_second_round_is_cut_onto_the_head_of_the_one_below_when_max_open_allows() {
        let open = Round {
            id: "B1".into(),
            members: vec!["b1".into()],
            tips: vec!["tip-b1".into()],
            head: "h1".into(),
            base: "base0".into(),
            driven: true,
            phase: "opened".into(),
            ..Round::default()
        };
        let repo = Repo {
            open_round: Some(open),
            branch_tips: [("b1".to_string(), "tip-b1".to_string())].into(),
            ..pooled(&["b1", "b2"])
        };
        let (mut carry, _) = certifying(&["b1"]);
        carry.repos.get_mut(R).unwrap().head = "h1".into();
        let policy = Policy {
            max_open: 2,
            ..Policy::default()
        };
        let (_, one) = decide(&carry, &snap(repo.clone()));
        assert!(!effects(&one).contains(&ASSEMBLE));
        let (next, acts) = decide_with(&policy, &carry, &snap(repo));
        let asked = leg_of(&acts, ASSEMBLE);
        assert_eq!(asked.members, members(&["b2"]));
        assert_eq!(asked.onto, "h1");
        assert_eq!(asked.below, members(&["b1"]));
        assert_eq!(rc(&next).rounds().len(), 2);
        assert!(rc(&next).rounds()[1].state == State::Assembling);
    }

    // ---- the assemble and open outcomes

    #[test_id(t3clafw)]
    #[test]
    fn a_merged_round_is_opened_in_the_queue_with_the_assembled_tree() {
        let (carry, acts) = opened(&["b1", "b2"]);
        assert_eq!(state_of(&carry), State::Opened);
        assert_eq!(effects(&acts), [ROUND_OPEN]);
        let open = leg_of(&acts, ROUND_OPEN);
        assert_eq!((open.wt.as_str(), open.base.as_str()), ("wt0", "base0"));
        assert_eq!(open.members, members(&["b1", "b2"]));
        assert_eq!(rc(&carry).members, members(&["b1", "b2"]));
    }

    #[test_id(toicuit)]
    #[test]
    fn an_assemble_that_merged_nothing_holds_its_key_and_goes_idle() {
        let (carry, leg) = cut(&["b1"]);
        let (carry, acts) = on_outcome(&carry, ASSEMBLE, true, &assembled_body(&[]), &leg, NOW);
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
        assert_eq!(rc(&carry).held_keys, [leg.round_key]);
        assert!(rc(&carry).round_key.is_none());
    }

    #[test_id(t46itzx)]
    #[test]
    fn the_held_keys_kept_are_bounded() {
        let mut carry = Carry::default();
        for n in 0..HELD_KEYS + 3 {
            let (c, leg) = {
                let (c, acts) = decide(&carry, &snap(pooled(&[&format!("b{n}")])));
                (c, leg_of(&acts, ASSEMBLE))
            };
            carry = on_outcome(&c, ASSEMBLE, true, &assembled_body(&[]), &leg, NOW).0;
        }
        assert_eq!(rc(&carry).held_keys.len(), HELD_KEYS);
    }

    #[test_id(thsk7l9)]
    #[test]
    fn a_failed_assemble_goes_idle_naming_the_error_and_counting_the_repeats() {
        let (carry, leg) = cut(&["b1"]);
        let (carry, acts) = on_outcome(&carry, ASSEMBLE, false, " git broke ", &leg, NOW);
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
        assert_eq!(rc(&carry).assemble_failed, Some(("git broke".into(), 1)));
        assert!(rc(&carry).held_keys.is_empty());
        let (carry, _) = decide(&carry, &snap(pooled(&["b1"])));
        let (carry, _) = on_outcome(&carry, ASSEMBLE, false, "git broke", &leg, NOW);
        assert_eq!(rc(&carry).assemble_failed, Some(("git broke".into(), 2)));
        let (carry, _) = decide(&carry, &snap(pooled(&["b1"])));
        let (carry, _) = on_outcome(&carry, ASSEMBLE, true, &assembled_body(&["b1"]), &leg, NOW);
        assert!(rc(&carry).assemble_failed.is_none());
    }

    #[test_id(tybrhul)]
    #[test]
    fn an_assemble_lost_at_a_restart_forgets_the_round_so_it_is_cut_again() {
        let (carry, leg) = cut(&["b1"]);
        let (carry, acts) = on_outcome(
            &carry,
            ASSEMBLE,
            false,
            runtime::engine::LOST_AT_RESTART,
            &leg,
            NOW,
        );
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
        assert!(carry
            .repos
            .get(R)
            .is_none_or(|r| r.round_key.is_none() && r.assemble_failed.is_none()));
    }

    #[test_id(tj8zv3a)]
    #[test]
    fn a_conflict_counts_a_streak_per_tip_and_withdraws_the_member_at_the_limit() {
        assert_eq!(conflict_streak(None, "t"), 1);
        assert_eq!(conflict_streak(Some(("t", 1)), "t"), 2);
        assert_eq!(conflict_streak(Some(("t", 1)), "u"), 1);
        let (carry, leg) = cut(&["b1", "b2"]);
        let body = serde_json::to_string(&Assembled {
            merged: members(&["b1"]),
            base: "base0".into(),
            wt: "wt0".into(),
            conflicts: vec![("b2".into(), "tip-b2".into())],
            ..Assembled::default()
        })
        .unwrap();
        let leg = Leg {
            versions: [("b2".to_string(), 4)].into(),
            ..leg
        };
        let (carry, acts) = on_outcome(&carry, ASSEMBLE, true, &body, &leg, NOW);
        assert_eq!(rc(&carry).conflict_streaks["b2"], ("tip-b2".to_string(), 1));
        assert!(!effects(&acts).contains(&WITHDRAW));
        let again = Carry {
            repos: [(
                R.to_string(),
                RepoCarry {
                    state: State::Assembling,
                    ..rc(&carry).clone()
                },
            )]
            .into(),
        };
        let leg = Leg {
            round_key: rc(&again).round_key.clone().unwrap(),
            ..leg
        };
        let (after, acts) = on_outcome(&again, ASSEMBLE, true, &body, &leg, NOW);
        let w = acts.iter().find(|a| a.effect == WITHDRAW).unwrap();
        assert_eq!(w.key, "b2:4");
        assert_eq!(leg_of(&acts, WITHDRAW).bead, "b2");
        assert!(!rc(&after).conflict_streaks.contains_key("b2"));
    }

    #[test_id(tovhe6o)]
    #[test]
    fn a_member_that_merges_clears_its_conflict_streak() {
        let (mut carry, leg) = cut(&["b1"]);
        carry.repos.get_mut(R).unwrap().conflict_streaks =
            [("b1".to_string(), ("tip-b1".to_string(), 1))].into();
        let (carry, _) = on_outcome(&carry, ASSEMBLE, true, &assembled_body(&["b1"]), &leg, NOW);
        assert!(rc(&carry).conflict_streaks.is_empty());
    }

    #[test_id(tww338z)]
    #[test]
    fn a_member_conflicting_with_the_base_is_sent_to_rebase_on_it() {
        let (carry, leg) = cut(&["b1", "b2"]);
        let body = serde_json::to_string(&Assembled {
            merged: members(&["b1"]),
            base: "base0".into(),
            wt: "wt0".into(),
            base_conflicts: vec!["b2".into()],
            ..Assembled::default()
        })
        .unwrap();
        let (_, acts) = on_outcome(&carry, ASSEMBLE, true, &body, &leg, NOW);
        assert_eq!(effects(&acts), [REBASE_STALE, ROUND_OPEN]);
        let rebase = leg_of(&acts, REBASE_STALE);
        assert_eq!(
            (rebase.bead.as_str(), rebase.base.as_str()),
            ("b2", "base0")
        );
        assert_eq!(rebase.key, rebase.unit);
    }

    #[test_id(trhx6w1)]
    #[test]
    fn a_moved_base_is_recorded_with_the_time_it_was_seen() {
        let (carry, _) = opened(&["b1"]);
        assert_eq!(rc(&carry).base_moved, Some(("base0".into(), NOW)));
    }

    #[test_id(tkxit1c)]
    #[test]
    fn a_named_round_starts_its_certify_leg_and_carries_the_leg_unit() {
        let (carry, acts) = certifying(&["b1"]);
        assert_eq!(state_of(&carry), State::Certifying);
        assert_eq!(effects(&acts), [CERTIFY]);
        let leg = leg_of(&acts, CERTIFY);
        assert_eq!(rc(&carry).batch.as_deref(), Some("B1"));
        assert_eq!(rc(&carry).leg.as_deref(), Some(leg.unit.as_str()));
        assert_eq!(acts[0].key, leg.unit);
        assert_eq!(rc(&carry).leg_at_ms, NOW);
        assert_eq!(leg.batch, "B1");
    }

    #[test_id(t5xf5b6)]
    #[test]
    fn a_round_open_that_names_no_batch_and_refuses_none_ends_the_cut() {
        let (carry, _) = opened(&["b1"]);
        let (carry, acts) = on_outcome(&carry, ROUND_OPEN, true, "{}", &Leg::on(R), NOW);
        assert!(!effects(&acts).contains(&CERTIFY));
        assert_eq!(state_of(&carry), State::Idle);
        assert!(carry.repos.get(R).is_none_or(|r| r.batch.is_none()));
    }

    #[test_id(tbetrfs)]
    #[test]
    fn a_round_open_that_fails_ends_the_cut_too() {
        let (carry, _) = opened(&["b1"]);
        let (carry, acts) =
            on_outcome(&carry, ROUND_OPEN, false, "queue refused", &Leg::on(R), NOW);
        assert!(!effects(&acts).contains(&CERTIFY));
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(tml36q6)]
    #[test]
    fn a_round_open_lost_at_a_restart_changes_nothing() {
        let (carry, _) = opened(&["b1"]);
        let (after, acts) = on_outcome(
            &carry,
            ROUND_OPEN,
            false,
            runtime::engine::LOST_AT_RESTART,
            &Leg::on(R),
            NOW,
        );
        assert!(acts.is_empty());
        assert_eq!(after, carry);
    }

    #[test_id(tpz3pwt)]
    #[test]
    fn members_the_queue_refuses_are_set_aside_and_the_round_is_asked_for_again_with_the_rest() {
        let (carry, _) = opened(&["b1", "b2"]);
        let body = serde_json::to_string(&Opened {
            refused: vec![("b2".into(), "round-conflict".into(), "why".into())],
            ..Opened::default()
        })
        .unwrap();
        let (carry, acts) = on_outcome(
            &carry,
            ROUND_OPEN,
            true,
            &body,
            &leg_with_key(&rc(&carry).round_key.clone().unwrap()),
            NOW,
        );
        assert_eq!(state_of(&carry), State::Opened);
        assert_eq!(rc(&carry).members, members(&["b1"]));
        assert_eq!(rc(&carry).refused["b2"].2, "round-conflict");
        assert_eq!(leg_of(&acts, ROUND_OPEN).members, members(&["b1"]));
    }

    fn leg_with_key(round_key: &str) -> Leg {
        Leg {
            round_key: round_key.into(),
            ..Leg::on(R)
        }
    }

    #[test_id(t9cdnzk)]
    #[test]
    fn a_refusal_of_every_member_ends_the_cut_with_nothing_abandoned() {
        let (carry, _) = opened(&["b1"]);
        let body = serde_json::to_string(&Opened {
            refused: vec![("b1".into(), "round-conflict".into(), "why".into())],
            ..Opened::default()
        })
        .unwrap();
        let (carry, acts) = on_outcome(
            &carry,
            ROUND_OPEN,
            true,
            &body,
            &leg_with_key(&rc(&carry).round_key.clone().unwrap()),
            NOW,
        );
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(tk7go3z)]
    #[test]
    fn a_refused_pool_read_kind_leaves_only_this_leg_and_is_not_remembered() {
        let (carry, _) = opened(&["b1", "b2"]);
        let body = serde_json::to_string(&Opened {
            refused: vec![("b2".into(), "held".into(), "why".into())],
            ..Opened::default()
        })
        .unwrap();
        let (carry, _) = on_outcome(
            &carry,
            ROUND_OPEN,
            true,
            &body,
            &leg_with_key(&rc(&carry).round_key.clone().unwrap()),
            NOW,
        );
        assert!(rc(&carry).refused.is_empty());
        assert_eq!(rc(&carry).members, members(&["b1"]));
    }

    // ---- the end of a leg

    #[test_id(t7vy08d)]
    #[test]
    fn a_certify_that_ends_green_asks_the_lifecycle_certify_then_the_land() {
        let (carry, _) = certifying(&["b1"]);
        let (carry, acts) = ran(&carry, Exit::Code(0), "").unwrap();
        assert_eq!(state_of(&carry), State::Landing);
        assert_eq!(effects(&acts), [LC_CERTIFY, LAND]);
        assert_eq!(acts[1].key, "B1");
    }

    #[test_id(tewg13c)]
    #[test]
    fn a_certify_that_ends_green_with_a_round_below_waits_to_land() {
        let (carry, _) = certifying(&["b1"]);
        let mut m = machine(rc(&carry).clone(), true);
        m.leg_ended(Exit::Code(0));
        assert_eq!(m.rc.state, State::Certified);
        assert!(m.acts.is_empty());
        let mut m = machine(m.rc, false);
        m.observe(&Policy::default(), &Repo::default());
        assert_eq!(m.rc.state, State::Landing);
        assert_eq!(effects(&m.acts), [LC_CERTIFY, LAND]);
    }

    #[test_id(t23jxy1)]
    #[test]
    fn a_certify_that_ends_red_is_attributed_from_its_own_kept_results() {
        let (carry, _) = certifying(&["b1"]);
        let (carry, acts) = ran(&carry, Exit::Code(1), "pass red: suite-x").unwrap();
        assert_eq!(state_of(&carry), State::Attributing);
        assert!(rc(&carry).attributed);
        let leg = leg_of(&acts, CORPUS);
        assert_eq!(leg.why, ATTRIBUTE);
        assert!(leg.after_certify);
    }

    #[test_id(tgnhoad)]
    #[test]
    fn a_leg_ended_with_a_signal_term_is_stopped_with_no_verdict() {
        let (carry, _) = certifying(&["b1"]);
        let (carry, acts) = ran(&carry, Exit::Signal(SIGTERM), "").unwrap();
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
        assert!(carry.repos.get(R).is_none_or(|r| r.batch.is_none()));
    }

    #[test_id(t4hs0v9)]
    #[test]
    fn a_leg_lost_with_the_vm_is_certified_again_until_the_limit_then_parked() {
        let mut carry = certifying(&["b1"]).0;
        for n in 1..=LOST_VM_RECERTIFIES {
            let (c, acts) = ran(&carry, Exit::Code(queue::ops::round::VM_LOST), "").unwrap();
            assert_eq!(effects(&acts), [CERTIFY]);
            assert_eq!(rc(&c).lost_vms, n);
            assert_eq!(state_of(&c), State::Certifying);
            carry = c;
        }
        let (c, acts) = ran(&carry, Exit::Code(queue::ops::round::VM_LOST), "").unwrap();
        assert!(!effects(&acts).contains(&CERTIFY));
        assert_eq!(state_of(&c), State::Idle);
    }

    #[test_id(tvmt0hb)]
    #[test]
    fn a_vm_that_never_produced_output_is_certified_once_more_then_parked() {
        let carry = certifying(&["b1"]).0;
        let (c, acts) = ran(&carry, Exit::Code(queue::ops::round::VM_NO_OUTPUT), "").unwrap();
        assert_eq!(effects(&acts), [CERTIFY]);
        assert_eq!(rc(&c).no_output_vms, NO_OUTPUT_RECERTIFIES);
        let (c, acts) = ran(&c, Exit::Code(queue::ops::round::VM_NO_OUTPUT), "").unwrap();
        assert!(!effects(&acts).contains(&CERTIFY));
        assert_eq!(state_of(&c), State::Idle);
    }

    #[test_id(tftfm96)]
    #[test]
    fn a_certify_refused_as_busy_waits_with_no_leg_and_no_act() {
        let carry = certifying(&["b1"]).0;
        let (c, acts) = ran(&carry, Exit::Code(queue::ops::round::CERTIFY_BUSY), "").unwrap();
        assert!(acts.is_empty());
        assert!(rc(&c).certify_held);
        assert!(rc(&c).leg.is_none());
        assert_eq!(state_of(&c), State::Certifying);
    }

    #[test_id(ti495au)]
    #[test]
    fn a_leg_that_is_no_carried_leg_changes_nothing() {
        let carry = certifying(&["b1"]).0;
        let r = UnitRan {
            handle: UnitHandle::of(NAME, "some-other-leg").unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        };
        assert!(on_ran(&carry, &r, NOW).is_none());
        let foreign = UnitRan {
            handle: UnitHandle::of("other.task", "x").unwrap(),
            ..r
        };
        assert!(on_ran(&carry, &foreign, NOW).is_none());
    }

    #[test_id(tihwlxe)]
    #[test]
    fn a_leg_started_for_an_earlier_head_has_its_result_discarded() {
        let carry = certifying(&["b1"]).0;
        let key = rc(&carry).leg.clone().unwrap();
        let mut stale = carry.clone();
        let r = stale.repos.get_mut(R).unwrap();
        r.leg_head = "h-old".into();
        r.head = "h-new".into();
        let ran = UnitRan {
            handle: UnitHandle::of(NAME, &key).unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        };
        assert!(on_ran(&stale, &ran, NOW).is_none());
    }

    #[test_id(tmehm43)]
    #[test]
    fn an_attribution_that_lands_survivors_certifies_them_again_on_the_next_free_slot() {
        let carry = attributing(&["b1", "b2"]);
        let said = Attribution::Land {
            members: members(&["b1"]),
            attribution_secs: Some(3),
            mended: false,
            head: "h2".into(),
        }
        .line();
        let (carry, acts) = ran(&carry, Exit::Code(0), &said).unwrap();
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Certifying);
        assert!(rc(&carry).certify_held);
        assert_eq!(rc(&carry).members, members(&["b1"]));
        assert_eq!(rc(&carry).certify_head, "h2");
        assert_eq!(
            rc(&carry).round_key,
            Some(core::round_key(&members(&["b1"])))
        );
    }

    #[test_id(tni41ov)]
    #[test]
    fn an_attribution_that_ejected_every_member_ends_the_round_quietly() {
        let carry = attributing(&["b1"]);
        let said = Attribution::Land {
            members: vec![],
            attribution_secs: None,
            mended: false,
            head: String::new(),
        }
        .line();
        let (carry, acts) = ran(&carry, Exit::Code(0), &said).unwrap();
        assert!(
            acts.iter().all(|a| a.effect == ABANDON),
            "{:?}",
            effects(&acts)
        );
        assert_eq!(state_of(&carry), State::Idle);
        assert!(carry.repos.get(R).is_none_or(|r| r.batch.is_none()));
    }

    #[test_id(tiu9fl6)]
    #[test]
    fn an_attribution_blocked_before_ci_ends_the_round_red_and_pauses_the_repo() {
        let carry = attributing(&["b1"]);
        let said = Attribution::Blocked("no mender".into()).line();
        let (carry, acts) = ran(&carry, Exit::Code(0), &said).unwrap();
        assert!(effects(&acts).contains(&ABANDON));
        let pause = leg_of(&acts, PAUSE);
        assert_eq!(pause.bead, "pause");
        assert!(pause.why.contains("no mender"));
        assert_eq!(state_of(&carry), State::Idle);
        assert!(rc(&carry).pause_cause.is_some());
    }

    #[test_id(t2z2qhw)]
    #[test]
    fn an_attribution_that_flipped_too_many_tests_abandons_uncharged_with_no_pause() {
        let carry = attributing(&["b1"]);
        let said = Attribution::FlipLimit(vec!["t1".into(), "t2".into()]).line();
        let (carry, acts) = ran(&carry, Exit::Code(0), &said).unwrap();
        let abandon = leg_of(&acts, ABANDON);
        assert!(abandon.why.contains("2 tests"));
        assert!(!effects(&acts).contains(&PAUSE));
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(t82b8qb)]
    #[test]
    fn an_attribution_that_could_not_judge_the_red_abandons_uncharged_and_remembers_the_round() {
        let carry = attributing(&["b1"]);
        let said = Attribution::Faulted("grader died".into()).line();
        let (carry, acts) = ran(&carry, Exit::Code(0), &said).unwrap();
        assert!(effects(&acts).contains(&ABANDON));
        assert!(!effects(&acts).contains(&PAUSE));
        assert_eq!(rc(&carry).unjudged.len(), 1);
    }

    #[test_id(tw141z0)]
    #[test]
    fn an_attribution_that_said_nothing_ends_the_round_red_with_the_leg_text_in_the_pause() {
        let carry = attributing(&["b1"]);
        let (carry, acts) = ran(&carry, Exit::Code(2), "last words").unwrap();
        let pause = leg_of(&acts, PAUSE);
        assert!(
            pause.why.contains("no outcome") && pause.why.contains("last words"),
            "{}",
            pause.why
        );
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(t8pcv42)]
    #[test]
    fn an_attribution_that_found_the_round_abandoned_ends_without_a_verdict() {
        let carry = attributing(&["b1"]);
        let (carry, acts) = ran(&carry, Exit::Code(0), &Attribution::Abandoned.line()).unwrap();
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
    }

    // ---- landing and promoting

    fn landed_with(body: &str) -> (Carry, Vec<Act>) {
        let carry = landing(&["b1"]);
        let leg = Leg {
            batch: "B1".into(),
            members: members(&["b1"]),
            ..Leg::on(R)
        };
        on_outcome(&carry, LAND, true, body, &leg, NOW)
    }

    #[test_id(t0sbwmd)]
    #[test]
    fn a_landed_round_supersedes_its_reds_and_wakes_publish() {
        let (carry, acts) = landed_with("{}");
        assert_eq!(
            effects(&acts),
            [SUPERSEDE_REDS, task_kernel::shape::PUBLISH_WANTED]
        );
        assert_eq!(acts[0].key, "supersede:B1");
        assert_eq!(acts[1].key, format!("{R}/landed/{NOW}"));
        assert_eq!(state_of(&carry), State::Idle);
        assert!(carry.repos.get(R).is_none_or(|r| r.batch.is_none()));
    }

    #[test_id(todejd4)]
    #[test]
    fn a_landing_that_staged_a_promotion_promotes_it_and_certifies_the_promoted_round() {
        let (carry, acts) = landed_with(r#"{"staged":"B2"}"#);
        assert_eq!(state_of(&carry), State::Promoting);
        let promote = acts.iter().find(|a| a.effect == PROMOTE).unwrap();
        assert_eq!(promote.key, "B2");
        let body = serde_json::to_string(&Promoted {
            batch: "B2".into(),
            members: members(&["b3"]),
            attested: false,
        })
        .unwrap();
        let (carry, acts) = on_outcome(&carry, PROMOTE, true, &body, &Leg::on(R), NOW);
        assert_eq!(state_of(&carry), State::Certifying);
        assert_eq!(effects(&acts), [CERTIFY]);
        assert_eq!(rc(&carry).batch.as_deref(), Some("B2"));
        assert_eq!(rc(&carry).members, members(&["b3"]));
    }

    #[test_id(tv18esg)]
    #[test]
    fn a_promotion_that_names_no_round_ends_quietly() {
        let (carry, _) = landed_with(r#"{"staged":"B2"}"#);
        let (carry, acts) = on_outcome(&carry, PROMOTE, false, "gone", &Leg::on(R), NOW);
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(txaehuq)]
    #[test]
    fn a_landing_refused_for_a_moved_base_certifies_again_once_per_base() {
        let (carry, acts) = landed_with(r#"{"base_moved":"base7"}"#);
        assert_eq!(state_of(&carry), State::Certifying);
        assert_eq!(effects(&acts), [CERTIFY]);
        assert_eq!(rc(&carry).recertified_on.as_deref(), Some("base7"));
        assert_eq!(rc(&carry).base, "base7");
        let mut again = carry.clone();
        again.repos.get_mut(R).unwrap().state = State::Landing;
        let leg = Leg {
            batch: "B1".into(),
            ..Leg::on(R)
        };
        let (after, acts) = on_outcome(&again, LAND, true, r#"{"base_moved":"base7"}"#, &leg, NOW);
        assert!(effects(&acts).contains(&ABANDON));
        assert_eq!(state_of(&after), State::Idle);
    }

    #[test_id(tz46djv)]
    #[test]
    fn a_landing_refused_keeps_the_output_and_ends_with_a_page() {
        let carry = landing(&["b1"]);
        let leg = Leg {
            batch: "B1".into(),
            ..Leg::on(R)
        };
        let (carry, acts) = on_outcome(&carry, LAND, false, "refused: dirty", &leg, NOW);
        let kept = leg_of(&acts, KEEP_CERTIFY_OUTPUT);
        assert_eq!(kept.why, "refused: dirty");
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(tbydxs8)]
    #[test]
    fn a_release_refused_naming_members_ejects_them_and_never_lands_that_head_again() {
        let body = serde_json::json!({"release_refused": {"line": "release failed", "implicated": ["b1"]}}).to_string();
        let mut carry = landing(&["b1"]);
        carry.repos.get_mut(R).unwrap().head = "h-bad".into();
        let leg = Leg {
            batch: "B1".into(),
            ..Leg::on(R)
        };
        let (carry, acts) = on_outcome(&carry, LAND, true, &body, &leg, NOW);
        let eject = leg_of(&acts, EJECT);
        assert_eq!(
            (eject.bead.as_str(), eject.why.as_str()),
            ("b1", "release failed")
        );
        assert_eq!(rc(&carry).release_refused, ["h-bad"]);
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(tnkun0e)]
    #[test]
    fn a_land_whose_outcome_is_gone_after_a_restart_is_asked_again() {
        let mut carry = landing(&["b1"]);
        carry.repos.get_mut(R).unwrap().waiting = None;
        let repo = Repo {
            in_flight: Some(vec![]),
            ..pooled(&[])
        };
        let (_, acts) = decide(&carry, &snap(repo));
        assert!(effects(&acts).contains(&LAND));
    }

    // ---- the observe of a carried round

    #[test_id(twim0kp)]
    #[test]
    fn a_leg_past_its_deadline_with_no_unit_ran_is_judged_lost_and_attributed() {
        let (carry, _) = certifying(&["b1"]);
        let at = rc(&carry).leg_at_ms;
        let deadline = leg_deadline_ms(&Policy::default(), false, 1);
        let mut late = snap(Repo {
            live_legs: Some(vec![]),
            ..pooled(&[])
        });
        late.now_ms = at + deadline;
        let (still, acts) = decide(&carry, &late);
        assert!(!effects(&acts).contains(&CORPUS));
        assert_eq!(state_of(&still), State::Certifying);
        late.now_ms = at + deadline + 1;
        let (after, acts) = decide(&carry, &late);
        assert_eq!(state_of(&after), State::Attributing);
        assert!(effects(&acts).contains(&CORPUS));
    }

    #[test_id(tu1ae0s)]
    #[test]
    fn a_certify_unit_the_manager_lists_is_never_judged_lost_on_the_batchers_wall() {
        let (carry, _) = certifying(&["b1"]);
        let key = rc(&carry).leg.clone().unwrap();
        let mut late = snap(Repo {
            live_legs: Some(vec![key]),
            ..pooled(&[])
        });
        late.now_ms = rc(&carry).leg_at_ms + leg_deadline_ms(&Policy::default(), false, 1) + 1;
        let (after, acts) = decide(&carry, &late);
        assert!(acts.is_empty());
        assert_eq!(state_of(&after), State::Certifying);
    }

    #[test_id(tdh0bo9)]
    #[test]
    fn a_leg_the_manager_never_lists_is_started_once_more_after_two_misses_then_abandoned() {
        let (carry, _) = certifying(&["b1"]);
        let at = rc(&carry).leg_at_ms;
        let tick = |carry: &Carry, now: u64| {
            let mut s = snap(Repo {
                live_legs: Some(vec![]),
                ..pooled(&[])
            });
            s.now_ms = now;
            decide(carry, &s)
        };
        let (early, acts) = tick(&carry, at + LEG_START_GRACE_MS - 1);
        assert!(acts.is_empty());
        assert_eq!(rc(&early).leg_missing, 0);
        let (first, acts) = tick(&carry, at + LEG_START_GRACE_MS);
        assert!(acts.is_empty());
        assert_eq!(rc(&first).leg_missing, 1);
        let (second, acts) = tick(&first, at + LEG_START_GRACE_MS + CADENCE_MS);
        assert_eq!(effects(&acts), [CERTIFY]);
        assert_eq!(rc(&second).leg_restarts, 1);
        let restarted_at = rc(&second).leg_at_ms;
        let (miss1, acts) = tick(&second, restarted_at + LEG_START_GRACE_MS);
        assert!(acts.is_empty());
        let (third, acts) = tick(&miss1, restarted_at + LEG_START_GRACE_MS + CADENCE_MS);
        assert_eq!(leg_of(&acts, ABANDON).bead, NO_DRIVER);
        assert_eq!(state_of(&third), State::Idle);
    }

    #[test_id(ti1jkym)]
    #[test]
    fn an_assemble_the_scheduler_holds_no_request_for_is_forgotten_and_cut_again() {
        let (carry, _) = cut(&["b1"]);
        let repo = Repo {
            in_flight: Some(vec![]),
            ..pooled(&["b1"])
        };
        let (after, acts) = decide(&carry, &snap(repo));
        assert_eq!(effects(&acts), [FETCH, ASSEMBLE]);
        assert_eq!(state_of(&after), State::Assembling);
        let flying = Repo {
            in_flight: Some(vec![ASSEMBLE.into()]),
            ..pooled(&["b1"])
        };
        let (waiting, acts) = decide(&carry, &snap(flying));
        assert!(acts.is_empty());
        assert_eq!(state_of(&waiting), State::Assembling);
    }

    #[test_id(t6g48rt)]
    #[test]
    fn a_round_waiting_past_the_outcome_bound_in_a_state_only_an_outcome_moves_is_forgotten() {
        let (carry, _) = cut(&["b1"]);
        let first = snap(pooled(&[]));
        let (carry, _) = decide(&carry, &first);
        assert_eq!(
            rc(&carry).waiting,
            Some(Waiting {
                state: State::Assembling,
                since_ms: NOW
            })
        );
        let mut late = snap(pooled(&[]));
        late.now_ms = NOW + OUTCOME_WAIT_MS;
        let (kept, _) = decide(&carry, &late);
        assert_eq!(state_of(&kept), State::Assembling);
        late.now_ms = NOW + OUTCOME_WAIT_MS + 1;
        let (gone, _) = decide(&carry, &late);
        assert_eq!(state_of(&gone), State::Idle);
    }

    #[test_id(t2l51uq)]
    #[test]
    fn a_round_the_lifecycle_settled_landed_is_superseded_and_forgotten_once_nothing_drives_it() {
        let (carry, _) = certifying(&["b1"]);
        let repo = Repo {
            live_legs: Some(vec![]),
            settled: vec!["B1".into()],
            landed: vec!["B1".into()],
            ..pooled(&[])
        };
        let (after, acts) = decide(&carry, &snap(repo));
        assert_eq!(
            effects(&acts),
            [SUPERSEDE_REDS, task_kernel::shape::PUBLISH_WANTED]
        );
        assert_eq!(rc(&after).reconciled.as_deref(), Some("B1"));
        assert!(rc(&after).batch.is_none());
    }

    #[test_id(tans1b4)]
    #[test]
    fn a_round_the_lifecycle_settled_abandoned_is_forgotten_without_a_landing() {
        let (carry, _) = certifying(&["b1"]);
        let repo = Repo {
            live_legs: Some(vec![]),
            settled: vec!["B1".into()],
            ..pooled(&[])
        };
        let (after, acts) = decide(&carry, &snap(repo));
        assert!(acts.is_empty());
        assert!(rc(&after).batch.is_none());
    }

    #[test_id(tbnnxpb)]
    #[test]
    fn a_stacked_round_the_queue_voided_is_forgotten_after_the_grace_and_its_members_cut_again() {
        let (mut carry, _) = certifying(&["b1"]);
        carry.repos.get_mut(R).unwrap().stacked = true;
        let mut s = snap(pooled(&["b1"]));
        s.now_ms = rc(&carry).leg_at_ms + VOID_GRACE_MS;
        let (kept, _) = decide(&carry, &s);
        assert_eq!(state_of(&kept), State::Certifying);
        s.now_ms += 1;
        let (gone, acts) = decide(&carry, &s);
        assert!(rc(&gone).batch.is_none());
        assert!(acts.iter().all(|a| a.effect != ABANDON));
    }

    // ---- rounds the queue holds that this task does not drive

    fn undriven_round(age: u64) -> Round {
        Round {
            id: "B7".into(),
            members: vec!["b1".into()],
            tips: vec!["tip-b1".into()],
            head: "h7".into(),
            base: "base0".into(),
            worktree: "wt7".into(),
            phase: "opened".into(),
            age_secs: age,
            ..Round::default()
        }
    }

    #[test_id(tn9vrpg)]
    #[test]
    fn an_open_round_no_pass_drives_is_adopted_and_certified_once_past_the_grace() {
        let repo = Repo {
            open_round: Some(undriven_round(UNDRIVEN_GRACE_S)),
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        assert_eq!(effects(&acts), [CERTIFY]);
        assert_eq!(state_of(&carry), State::Certifying);
        assert_eq!(rc(&carry).batch.as_deref(), Some("B7"));
        assert_eq!(rc(&carry).members, members(&["b1"]));
        assert_eq!(rc(&carry).adopted, ["B7"]);
    }

    #[test_id(tw81x9d)]
    #[test]
    fn an_open_round_inside_the_undriven_grace_is_left_to_its_driver() {
        let repo = Repo {
            open_round: Some(undriven_round(UNDRIVEN_GRACE_S - 1)),
            ..pooled(&["b1"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        assert!(!effects(&acts).contains(&CERTIFY));
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(txxvabq)]
    #[test]
    fn a_driven_open_round_of_another_actor_is_left_alone_and_nothing_is_cut() {
        let repo = Repo {
            open_round: Some(Round {
                driven: true,
                ..undriven_round(500)
            }),
            ..pooled(&["b2"])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        assert!(acts.is_empty());
        assert_eq!(state_of(&carry), State::Idle);
    }

    #[test_id(tbtv093)]
    #[test]
    fn a_green_round_no_pass_drives_is_landed_on_its_pass() {
        let repo = Repo {
            open_round: Some(Round {
                phase: "green".into(),
                ..undriven_round(500)
            }),
            ..pooled(&[])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        assert_eq!(effects(&acts), [LC_CERTIFY, LAND]);
        assert_eq!(state_of(&carry), State::Landing);
    }

    #[test_id(t178gkf)]
    #[test]
    fn a_red_round_no_pass_drives_is_attributed_from_its_kept_results() {
        let repo = Repo {
            open_round: Some(Round {
                phase: "attributing".into(),
                red: true,
                ..undriven_round(500)
            }),
            ..pooled(&[])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(repo));
        let leg = leg_of(&acts, CORPUS);
        assert_eq!(leg.why, ATTRIBUTE);
        assert!(!leg.after_pass.is_empty());
        assert_eq!(state_of(&carry), State::Attributing);
    }

    #[test_id(t6dzg77)]
    #[test]
    fn a_round_with_no_driver_that_cannot_be_adopted_is_waited_on_then_redriven() {
        let open = Round {
            phase: "certifying".into(),
            ..undriven_round(500)
        };
        let repo = Repo {
            open_round: Some(open),
            ..pooled(&[])
        };
        let (carry, acts) = decide(&Carry::default(), &snap(repo.clone()));
        assert!(acts.is_empty());
        assert!(!rc(&carry).pace.orphan.is_empty());
        let mut later = snap(repo);
        later.now_ms = NOW + Policy::default().orphan_wait_s * 1000;
        let (_, acts) = decide(&carry, &later);
        assert_eq!(effects(&acts), [REDRIVE,]);
    }

    // ---- when it next looks

    fn carrying(rc_: RepoCarry) -> Carry {
        Carry {
            repos: [(R.to_string(), rc_)].into(),
        }
    }

    fn leg_round(state: State) -> RepoCarry {
        RepoCarry {
            state,
            leg: Some("u".into()),
            leg_at_ms: 1_000,
            members: members(&["b1"]),
            ..RepoCarry::default()
        }
    }

    #[test_id(tdg8j7j)]
    #[test]
    fn a_carry_with_no_clock_asks_for_no_wake() {
        assert_eq!(next_due(&Policy::default(), &Carry::default(), 5), None);
        assert_eq!(
            next_due(&Policy::default(), &carrying(RepoCarry::default()), 5),
            None
        );
    }

    #[test_id(ts6ojrh)]
    #[test]
    fn a_running_leg_is_looked_at_for_its_start_grace_then_its_deadline() {
        let p = Policy::default();
        let c = carrying(leg_round(State::Certifying));
        assert_eq!(next_due(&p, &c, 1_000), Some(1_000 + LEG_START_GRACE_MS));
        assert_eq!(
            next_due(&p, &c, 1_000 + LEG_START_GRACE_MS),
            Some(1_000 + leg_deadline_ms(&p, false, 1) + 1)
        );
        assert_eq!(
            next_due(&p, &c, 1_000 + leg_deadline_ms(&p, false, 1) + 1),
            None
        );
    }

    #[test_id(ttpcgg4)]
    #[test]
    fn an_attribution_leg_gets_a_wall_for_each_corpus_run_it_may_make() {
        let p = Policy {
            wall_ms: 1_000,
            ..Policy::default()
        };
        let mut round = leg_round(State::Attributing);
        round.members = members(&["b1", "b2"]);
        let c = carrying(round);
        assert_eq!(
            next_due(&p, &c, 1_000 + LEG_START_GRACE_MS),
            Some(1_000 + 4 * 1_000 + LEG_GRACE_MS + 1)
        );
    }

    #[test_id(tsya107)]
    #[test]
    fn a_leg_missed_once_is_looked_at_again_a_cadence_later() {
        let p = Policy::default();
        let c = carrying(RepoCarry {
            leg_missing: 1,
            ..leg_round(State::Corpus)
        });
        assert_eq!(
            next_due(&p, &c, 1_000 + LEG_START_GRACE_MS),
            Some(1_000 + LEG_START_GRACE_MS + CADENCE_MS)
        );
    }

    #[test_id(txyo7op)]
    #[test]
    fn a_state_with_no_leg_in_it_wakes_for_no_leg_clock() {
        let c = carrying(RepoCarry {
            state: State::Landing,
            leg: Some("u".into()),
            leg_at_ms: 1_000,
            ..RepoCarry::default()
        });
        assert_eq!(next_due(&Policy::default(), &c, 0), None);
    }

    #[test_id(tho5x9e)]
    #[test]
    fn a_waiting_round_is_looked_at_for_its_void_grace_then_its_outcome_bound() {
        let c = carrying(RepoCarry {
            state: State::Assembling,
            waiting: Some(Waiting {
                state: State::Assembling,
                since_ms: 10_000,
            }),
            ..RepoCarry::default()
        });
        let p = Policy::default();
        assert_eq!(next_due(&p, &c, 0), Some(10_000 + VOID_GRACE_MS + 1));
        assert_eq!(
            next_due(&p, &c, 10_000 + VOID_GRACE_MS + 1),
            Some(10_000 + OUTCOME_WAIT_MS + 1)
        );
        let other = carrying(RepoCarry {
            state: State::Landing,
            waiting: Some(Waiting {
                state: State::Assembling,
                since_ms: 10_000,
            }),
            ..RepoCarry::default()
        });
        assert_eq!(next_due(&p, &other, 0), None);
    }

    #[test_id(t9oi6uq)]
    #[test]
    fn a_stacked_round_is_looked_at_when_its_void_grace_runs_out() {
        let c = carrying(RepoCarry {
            stacked: true,
            leg_at_ms: 7_000,
            state: State::Certified,
            ..RepoCarry::default()
        });
        assert_eq!(
            next_due(&Policy::default(), &c, 0),
            Some(7_000 + VOID_GRACE_MS + 1)
        );
    }

    #[test_id(t67i56i)]
    #[test]
    fn an_orphan_is_looked_at_when_its_wait_is_over() {
        let mut rc_ = RepoCarry::default();
        rc_.pace.orphan = vec!["B7".into()];
        rc_.pace.orphan_since_ms = 4_000;
        let p = Policy {
            orphan_wait_s: 30,
            ..Policy::default()
        };
        assert_eq!(next_due(&p, &carrying(rc_), 0), Some(4_000 + 30_000));
    }

    #[test_id(t1x2ao3)]
    #[test]
    fn the_earliest_clock_across_repos_wins() {
        let c = Carry {
            repos: [
                (
                    "a".to_string(),
                    RepoCarry {
                        look_at_ms: 9_000,
                        ..RepoCarry::default()
                    },
                ),
                (
                    "b".to_string(),
                    RepoCarry {
                        look_at_ms: 6_000,
                        ..RepoCarry::default()
                    },
                ),
            ]
            .into(),
        };
        assert_eq!(next_due(&Policy::default(), &c, 100), Some(6_000));
        assert_eq!(next_due(&Policy::default(), &c, 6_000), Some(9_000));
    }

    #[test_id(tscx2oy)]
    #[test]
    fn the_snapshots_own_clocks_are_the_undriven_grace_the_pause_lift_and_the_cut_hold() {
        let p = Policy {
            pause_lift_s: 100,
            ..Policy::default()
        };
        let rc_ = RepoCarry::default();
        let now = 50_000;
        let undriven = Repo {
            open_round: Some(undriven_round(5)),
            ..Repo::default()
        };
        assert_eq!(
            snapshot_look(&p, &rc_, &undriven, now),
            Some(now + (UNDRIVEN_GRACE_S - 5) * 1000)
        );
        let aged = Repo {
            open_round: Some(undriven_round(UNDRIVEN_GRACE_S)),
            ..Repo::default()
        };
        assert_eq!(snapshot_look(&p, &rc_, &aged, now), None);
        let paused = Repo {
            paused: Some("red".into()),
            paused_since: Some(200),
            ..Repo::default()
        };
        assert_eq!(snapshot_look(&p, &rc_, &paused, now), Some(300_000));
        let held = Repo {
            paused: Some("hold: x".into()),
            paused_since: Some(200),
            ..Repo::default()
        };
        assert_eq!(snapshot_look(&p, &rc_, &held, now), None);
        let spent = RepoCarry {
            pace: Pace {
                pause_lifts: pace::PAUSE_LIFTS_MAX,
                ..Pace::default()
            },
            ..RepoCarry::default()
        };
        assert_eq!(snapshot_look(&p, &spent, &paused, now), None);
        let cut_held = Repo {
            cut_hold_until: Some(90),
            ..Repo::default()
        };
        assert_eq!(snapshot_look(&p, &rc_, &cut_held, now), Some(90_000));
        let both = Repo {
            cut_hold_until: Some(90),
            ..undriven
        };
        assert_eq!(
            snapshot_look(&p, &rc_, &both, now),
            Some(90_000.min(now + (UNDRIVEN_GRACE_S - 5) * 1000))
        );
        assert_eq!(
            snapshot_look(
                &p,
                &rc_,
                &Repo {
                    cut_hold_until: Some(40),
                    ..Repo::default()
                },
                now
            ),
            None
        );
    }

    // ---- the table, the policy and the selection

    #[test_id(tn1hxiv)]
    #[test]
    fn the_step_table_allows_each_of_its_rows_and_refuses_the_others() {
        for (from, on, to) in TABLE {
            assert_eq!(step(*from, *on), Ok(*to));
        }
        assert_eq!(step(State::Idle, Trigger::Cut), Ok(State::Assembling));
        assert!(step(State::Landing, Trigger::Cut).is_err());
        assert!(step(State::Held, Trigger::Cut).is_err());
        let refused = step(State::Done, Trigger::Landed).unwrap_err();
        assert!(refused.contains("Done"), "{refused}");
    }

    #[test_id(t6ls575)]
    #[test]
    fn only_the_states_that_run_a_round_drive_one() {
        assert!(State::Certifying.drives_a_round());
        assert!(!State::Idle.drives_a_round());
        assert!(!State::Held.drives_a_round());
    }

    #[test_id(tnnq7h8)]
    #[test]
    fn the_policy_reads_its_pinned_keys_and_keeps_the_default_for_the_rest() {
        let pinned = |kv: &[(&str, &str)]| {
            kv.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<BTreeMap<_, _>>()
        };
        let p = Policy::pinned(&pinned(&[
            ("SPIRA_BATCHER_ORPHAN_REDRIVE_SECS", " 11 "),
            ("SPIRA_BATCHER_WALL_SECS", "7"),
            ("SPIRA_ROUND_MAX_OPEN", "0"),
            ("SPIRA_BATCHER_PAUSE_LIFT_SECS", "13"),
        ]));
        assert_eq!(
            (p.orphan_wait_s, p.wall_ms, p.max_open, p.pause_lift_s),
            (11, 7_000, 1, 13)
        );
        assert_eq!(p.max_members, Policy::default().max_members);
        assert_eq!(
            Policy::pinned(&pinned(&[("SPIRA_ROUND_MAX_OPEN", "3")])).max_open,
            3
        );
        assert_eq!(
            Policy::pinned(&pinned(&[("SPIRA_BATCHER_WALL_SECS", "soon")])),
            Policy::default()
        );
    }

    #[test_id(tlffjx2)]
    #[test]
    fn a_leg_deadline_is_its_wall_and_grace_with_a_wall_per_attribution_run() {
        let p = Policy {
            wall_ms: 1_000,
            ..Policy::default()
        };
        assert_eq!(leg_deadline_ms(&p, false, 5), 1_000 + LEG_GRACE_MS);
        assert_eq!(leg_deadline_ms(&p, true, 3), 5 * 1_000 + LEG_GRACE_MS);
    }

    #[test_id(thd9k2o)]
    #[test]
    fn an_express_member_ranks_first_in_the_cut_and_nothing_is_left_out() {
        let mut repo = pooled(&["b1", "b2"]);
        repo.pool[1].express = true;
        let (selected, left) = select_split(&repo, 10);
        let (pool, _) = selected.unwrap();
        assert_eq!(
            pool.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["b2", "b1"]
        );
        assert!(left.is_empty());
    }

    #[test_id(t2dholn)]
    #[test]
    fn a_provisional_member_ranks_after_the_certified_ones() {
        let mut repo = pooled(&["b1", "b2"]);
        repo.pool[0].state = "SUBMITTED".into();
        let (selected, _) = select_split(&repo, 10);
        let (pool, _) = selected.unwrap();
        assert_eq!(pool.last().map(|m| m.id.as_str()), Some("b1"));
    }

    #[test_id(tv3ravm)]
    #[test]
    fn a_pool_with_nothing_to_cut_says_why_each_member_waits() {
        let mut repo = pooled(&["b1"]);
        repo.pool[0].deps = vec!["dep".into()];
        repo.blockers = vec!["dep".into()];
        let (selected, left) = select_split(&repo, 10);
        let why = selected.unwrap_err();
        assert!(why[0].contains("dep"));
        assert_eq!(left.len(), 1);
        assert!(select(&repo, 10).is_none());
    }

    #[test_id(tkvtqy0)]
    #[test]
    fn the_left_out_note_is_sent_once_for_a_set_and_once_more_when_it_empties() {
        let out = |id: &str| batcher_cut::io::LeftOut {
            id: id.into(),
            tip: "t".into(),
            cause: batcher_cut::io::Cause::NoSift,
        };
        let mut noted = vec![];
        let first = left_out_note(R, &mut noted, vec![out("a"), out("a"), out("b")], &[]).unwrap();
        assert_eq!(noted.len(), 2);
        assert!(first.key.starts_with("repo-a:left-out:"));
        assert!(left_out_note(R, &mut noted, vec![out("a"), out("b")], &[]).is_none());
        let cleared = left_out_note(R, &mut noted, vec![], &[]).unwrap();
        assert_eq!(cleared.why, "[]");
        assert!(noted.is_empty());
        assert!(left_out_note(R, &mut noted, vec![], &[]).is_none());
        let over = left_out_note(R, &mut noted, vec![], &["dep".to_string()]).unwrap();
        assert_eq!(
            noted,
            [(
                "dep".to_string(),
                "condition-over".to_string(),
                String::new()
            )]
        );
        assert!(over.key.contains("left-out"));
    }

    #[test_id(tw3v3h6)]
    #[test]
    fn a_registry_bead_the_lifecycle_reports_landed_is_cleared() {
        let mut s = snap(pooled(&[]));
        s.registry_landed = vec!["x1".into(), "x2".into()];
        let (_, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [CLEAR_LANDED]);
        assert_eq!(acts[0].key, "clear-landed:x1,x2");
        assert_eq!(leg_of(&acts, CLEAR_LANDED).members.len(), 2);
    }

    #[test_id(ts44bp1)]
    #[test]
    fn a_failed_note_forgets_what_was_noted_so_it_is_sent_again() {
        let mut carry = carrying(RepoCarry {
            left_noted: vec![("a".into(), "c".into(), "t".into())],
            ..RepoCarry::default()
        });
        let (kept, acts) = on_outcome(&carry, NOTE_LEFT_OUT, true, "{}", &Leg::on(R), NOW);
        assert!(acts.is_empty());
        assert_eq!(kept, carry);
        carry = on_outcome(&carry, NOTE_LEFT_OUT, false, "x", &Leg::on(R), NOW).0;
        assert!(rc(&carry).left_noted.is_empty());
    }

    #[test_id(ttsk0bf)]
    #[test]
    fn a_pause_alarm_that_failed_is_marked_undelivered_and_a_cleared_one_is_dropped() {
        let alarm = PauseAlarm {
            key: "k1".into(),
            ..PauseAlarm::default()
        };
        let carry = carrying(RepoCarry {
            pause_alarm: Some(alarm),
            ..RepoCarry::default()
        });
        let leg = Leg {
            key: "k1".into(),
            ..Leg::on(R)
        };
        let (failed, acts) = on_outcome(&carry, PAUSE_ALARM, false, "no", &leg, NOW);
        assert!(acts.is_empty());
        assert!(rc(&failed).pause_alarm.as_ref().unwrap().undelivered);
        let clear = Leg {
            why: "k1".into(),
            ..Leg::on(R)
        };
        let (cleared, _) = on_outcome(&carry, PAUSE_CLEAR, true, "", &clear, NOW);
        assert!(cleared.repos.is_empty());
        let (kept, _) = on_outcome(
            &carry,
            PAUSE_CLEAR,
            true,
            "",
            &Leg {
                why: "other".into(),
                ..Leg::on(R)
            },
            NOW,
        );
        assert!(rc(&kept).pause_alarm.is_some());
    }

    #[test_id(tijl1vl)]
    #[test]
    fn an_outcome_for_a_repo_with_no_round_changes_nothing() {
        let (after, acts) = on_outcome(&Carry::default(), LAND, true, "{}", &Leg::on(R), NOW);
        assert!(acts.is_empty());
        assert_eq!(after, Carry::default());
    }

    // ---- through the handler

    fn rig(observed: Snapshot) -> runtime::taskrig::TaskRig {
        let body = serde_json::to_string(&observed).unwrap();
        runtime::taskrig::TaskRig::new(
            1,
            BatcherLocal::new(BTreeMap::new())
                .registration()
                .with_wake(runtime::event::Wake::default()),
        )
        .unwrap()
        .with_sweep()
        .double(OBSERVE, move |_| Ok(body.clone()))
        .double(FETCH, |_| Ok("{}".into()))
        .double(ASSEMBLE, |_| Err("git broke".into()))
    }

    #[test_id(tkv4e02)]
    #[test]
    fn a_tick_observes_then_cuts_and_a_failed_leg_is_looked_at_again_a_cadence_later() {
        let mut rig = rig(snap(pooled(&["b1"])));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE, FETCH, ASSEMBLE]);
        let observes = |rig: &runtime::taskrig::TaskRig| {
            rig.requested().iter().filter(|r| r.name == OBSERVE).count()
        };
        rig.advance(CADENCE_MS - 1).unwrap();
        assert_eq!(observes(&rig), 1);
        rig.advance(1).unwrap();
        assert_eq!(observes(&rig), 2);
    }

    #[test_id(t9iafdm)]
    #[test]
    fn a_work_submitted_wake_observes_at_once_without_waiting_for_a_tick() {
        let mut rig = rig(snap(pooled(&["b1"])));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let before = rig.requested().len();
        rig.deliver(STREAM, EventKind::new(kit::WORK_SUBMITTED, ""))
            .unwrap();
        assert_eq!(rig.requested()[before].name, OBSERVE);
    }

    #[test_id(tg96zmd)]
    #[test]
    fn a_unit_ran_for_the_carried_leg_moves_the_round_and_asks_to_land() {
        let adopt = Repo {
            open_round: Some(undriven_round(UNDRIVEN_GRACE_S)),
            ..pooled(&["b1"])
        };
        let mut rig = rig(snap(adopt))
            .double(CERTIFY, |_| Ok("{}".into()))
            .double(LC_CERTIFY, |_| Ok("{}".into()))
            .double(LAND, |_| Ok("{}".into()));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let started = rig
            .requested()
            .iter()
            .find(|r| r.name == CERTIFY)
            .expect("certify leg started");
        let unit = serde_json::from_str::<Leg>(&started.input).unwrap().unit;
        let ran = UnitRan {
            handle: UnitHandle::of(NAME, &unit).unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        };
        rig.deliver(STREAM, ran.event_kind()).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
        let at = |name: &str| asked.iter().rposition(|n| *n == name).expect(name);
        assert!(at(LC_CERTIFY) < at(LAND));
        assert_eq!(asked[at(LAND) + 1], SUPERSEDE_REDS);
    }

    #[test_id(t060x91)]
    #[test]
    fn an_effect_that_times_out_is_looked_at_again_a_cadence_later() {
        let mut rig = rig(snap(pooled(&["b1"]))).timing_out();
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let observes = |rig: &runtime::taskrig::TaskRig| {
            rig.requested().iter().filter(|r| r.name == OBSERVE).count()
        };
        let first = observes(&rig);
        rig.advance(CADENCE_MS * 2).unwrap();
        assert!(observes(&rig) > first);
    }

    #[test_id(tumd4v6)]
    #[test]
    fn a_tick_on_a_repo_with_nothing_to_cut_asks_only_to_observe() {
        let mut rig = rig(snap(pooled(&[])));
        rig.tick(STREAM, EventKind::new(TICK, "")).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|r| r.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE]);
    }
}
