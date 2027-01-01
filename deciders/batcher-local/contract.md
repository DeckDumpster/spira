# batcher.local — contract

Unit `spira-rounds-prod` (`batcher rounds-local`, every 30 s, `TimeoutStartSec=7200`), pattern P2, from [[scheduler-consolidation-2026-11-03]] §1 A. Paths are relative to `spira-releases/current`. The `batcher` binary is the `batcher-cut` crate (`batcher-cut/Cargo.toml` `[[bin]] name = "batcher"`); the pure core is the `batcher` crate. The forge half is [[batcher-forge]].

**Code vs catalogue.** The catalogue lists `batcher-cut` as a child; it is not — `rounds` calls `cut` in-process (`batcher-cut/src/main.rs:1320-1331`). The real long children are `round-vm run` under `systemd-run --scope` (`batcher-cut/src/vm.rs:381-394`) and the `queue round` verbs (`io.rs:1531`, `:1843`).

## Tick

- Cadence 30 s, single-flight **per queue.local repo**. A repo cuts a further round only while fewer than `SPIRA_ROUND_MAX_OPEN` are in flight (default 1): it is assembled on the newest open round's head in a tree of its own, certified beside it, and lands only after the rounds below it (`State::Certified` holds a green round until then).
- Admission (today `main.rs:1299-1320`, `:1183-1206`): only `land == queue.local` repos; the home repo only while `SPIRA_BATCHER_ENABLE != 0`.
- Wakes, besides the tick (proposed names, none exist today): `bead.certified` (a pool grew), `world.unpaused` for the repo's `rounds` lane, and `unit.ran` for any leg it started, an image build included.

## Observe

Probe `batcher.local.observe` (deadline 10 s) returns one snapshot per admitted repo, from:

- **LcClient (S7a):** `list --state SUBMITTED,CERTIFIED` — pool and `sifted_tip` (`io.rs:212`, `:928-937`); `list --ids` for blockers, `stack` and the gate-red mark, and the round reads (`list --batches`, one `--batch <id>` for each carried round), all declared as facts and handed in (`batcher_cut::handed`), never read by the probe; `plan items --full --ids` for title, priority and dependencies (`io.rs:372-377`); `plan items --external-prefix basefail:<repo>:` (`io.rs:495`).
- **Round projection (S7b):** the open round id, members, head, worktree and phase, read from the `list --batches` fact (`io::open_rounds`), no `queue round status` — and whether a `round certify` holds the round (`certify-<batch>.lock`, `io.rs:2316-2327`). The snapshot carries the "driven" bit from the projection.
- **Config (S10), pinned:** the repo registry (`io.rs:135`; `spira_config::repos`), and the keys below.
- Git is read at the edge (allowed child): branch tips `for-each-ref refs/heads/spira/*` (`io.rs:394-412`).
- **Container stores:** for each testenv image a refused member waits on, whether the host store or the round executor holds it. The checks run together and are cut at half the deadline; a store that gives no answer makes the image **unknown**, which is neither present nor absent, and never fails the reading.
- Raw files read today become **carried state**, not observe: `run/rounds-pace/<repo>/{state,pause,refusals}` (`pace.rs:166-194`, `:227`), `queue/<repo>/{base-moved,local-verdict}` (`io.rs:641`, `:1356-1373`, `:1434`, `:1815`), conflict streaks (`io.rs:793-817`). The scoped stop (`spira_config::scoped_stop::stop_for`, `main.rs:227`) is read through the world store verb (unverified that one exists).

## Decide

Pure, no IO. Reuses: `screen::cut_pool` (`batcher-cut/src/screen.rs:50`), `base_fix_lane`, `select_round`, `refuse_blocked`, `cap_round(MAX_CUT_MEMBERS)`, `should_cut`, `topo_order`, `stack_sequencing`, `combine`, `round_key`, `stale_retry_due`, `terminal_ready` (`batcher/src/core.rs:44-717`); attribution `drive::attribute_round` (`batcher/src/drive.rs:296`) driven by legs instead of a blocking runner; pacing `pace::hold / classify / advance / orphan_step` (`batcher-cut/src/pace.rs:59-131`), which move into the task. Carry: per repo the pace `State` (infra count, paged/orphan ids), refusal window, base-moved (sha, at), conflict streaks, held round keys, the machine state below. Fixtures: `batcher/src/core/tests.rs`, `batcher/src/attrib/tests.rs`, `pace.rs` tests, `e2e.rs`.

**States:** `Idle`, `Held`, `Orphan`, `Assembling`, `Opened`, `Corpus`, `Attributing`, `Mending`, `Certifying`, `Landing`, `Promoting`, `Done`.

| State | Event | → State |
|---|---|---|
| Idle | observe: stopped, cut-held by a hand-landing, or paused with no open round to drive (`pace.rs:77`) | Held (no write) |
| Idle | observe: paused, open round not ours | as the open-round rows below (a pause stops only a new cut) |
| Idle | observe: open round, driven | Idle |
| Idle | observe: open round, undriven, last pass red | Attributing (`adopt_red`: attribute that pass's kept results against the base the round's record names) |
| Idle | observe: open round not ours, undriven, phase opened, past `UNDRIVEN_GRACE_S`, fit, every tip, its record's base and the landing ref known, every open round below it this task's, the repo not stopped or cut-held, no `abandon` in flight and no round of this task waiting on `assemble`, `round_open` or `promote`, not adopted before while open (a reached `SPIRA_ROUND_MAX_OPEN` or a pause does not bar it) | Certifying (adopted as one of this task's rounds, on the base its record names, at its place in the queue's order; stacked when a live round is below it, as any of this task's above it then are; nothing is cut on that tick) |
| Idle | observe: open round not ours, undriven, above the repo's first open round, fit, not adopted above | Idle (left alone until it is the first) |
| Idle | observe: open round, undriven | Orphan (`orphan_step`: Wait / Redrive once / then `abandon` naming why, pace Infra) |
| Idle | observe: `should_cut` = None | Idle (silent) |
| Idle | observe: trigger | Assembling (`fetch`, `assemble`) |
| Assembling | `assemble` ok, merged empty / held key | Idle |
| Assembling | `assemble` ok | Opened (`round_open`) |
| Opened | `round_open` ok | Certifying (one pass; green is the certificate) |
| Corpus, Certifying | the leg is unlisted for two observes with no `unit.ran`, and the queue recorded its pass red | Attributing from that pass's kept results; no pass is started |
| Corpus, Attributing, Certifying | the leg's unit fails to start, or is unlisted for two observes with no `unit.ran` | the same state with the leg started once more; the second time Done (`abandon` naming the leg, pace Infra) |
| Corpus | `unit.ran` red | Attributing (`eject` + re-run leg) |
| Corpus | `unit.ran` green | Mending if menders open, else Certifying |
| Attributing | the attribution line says faulted (a red nobody judged, or a stall) | Done (`abandon` as `round-unjudged`: no member charged, each back at its branch head, no pause; the identity — base and members at their tips — is carried until the repo lands; each member still held owes a solo trial at its tip, named in the abandon text. After a round of members that owed nothing the turn goes to the owing members; after a solo trial the turn stays where its cut left it) |
| Idle, Assembling, Opened | the round it would cut has a carried unjudged identity and no `batcher recut` allows it | that cut is not made. At the cut, the other side's (below) is made instead; when nothing is cut, the no-cut reason names the identity, its rounds and the exit |
| Idle | observe: trigger, a member owes a solo trial, free members' turn (the last cut was solo), or a free base fix waits | Assembling on the free cut (today's selection with every owing member, and what stacks on one, taken out; owing members are left out as `unjudged-solo`); the turn passes to the owing |
| Idle | observe: trigger, a member owes a solo trial, the owing members' turn (the last cut was free, or a round of free members ended `round-unjudged` since) | Assembling on one owing member alone (the earliest marked, one whose solo cut was asked going to the back, with a sift pass and no unlanded prerequisite, skipping a held or refused identity; free members whose own cut could have been made are left out as `solo-round`); the turn passes to the free |
| Idle | observe: the side whose turn it is has no cut that can be made | the other side's cut on the same tick; with neither, Idle and nothing is cut |
| any | a cut is asked for, whether or not a round opens from it | the turn has passed |
| any | a round holding an owing member at its tip ends green (certified, held green or adopted green) | the member owes nothing |
| any | observe: an owing member's branch tip moved, or its branch is gone | the member owes nothing. A landing of other work, a hold, an absence from the pool and a restart leave the mark standing |
| Corpus, Attributing, Certifying | `unit.ran` exit SIGTERM, or the attribution line says abandoned | Done (not judged: no attribution, no abandon, pace Quiet, no pause) |
| Attributing | `unit.ran` (re-run) | Corpus-judged: Mending / Certifying / Done(blocked) |
| Corpus, Attributing, Certifying | observe: no leg carries the round, its record names red suites (`red=`), first time on this head | Attributing (the pass's kept results are attributed; pace untouched) |
| Corpus, Attributing, Certifying | observe: the same, a second time on the same head | Done (`red_naming` the red suites, pace Red) |
| Corpus, Attributing, Certifying | observe: no leg, no recorded red, no verdict | Done (`abandon` as no-driver, pace Infra) |
| Certifying | `unit.ran` certify of a round a member was ejected from beside its stopped pass (`queue round eject --red` by the Concierge or operator) | The certify itself rebuilds the round's tree from the recorded members on the recorded base, once the stopped pass no longer uses it (while it does, certify exits `CERTIFY_BUSY` and the batcher holds the certify until no pass runs), and runs the pass: no abandon, whatever the number of such ejects. Members that do not merge without the ejected one end the round, its cause naming them and the conflict |
| Mending | `mending.settled` or timer 900 s (`main.rs:368`) | Certifying |
| Certifying | `unit.ran` green | Landing (`lc_certify`, `land`) |
| Certifying | `unit.ran` red (VM lost, no output and busy excepted) | Attributing, `after_certify` (the certify pass's own results are the prior); the judge names the cause, this task none |
| Certifying | `unit.ran` failed naming no verdict, no suite and no `red-output=`, after the attribution | Done (output kept, round left open, pace Infra) |
| Corpus, Attributing, Certifying | observe: the round's open round is green on the carried head | Landing (`land`), or Certified when stacked; the carried leg is stopped in the same tick |
| Attributing | observe: the round's record no longer holds a member the leg carries (ejected by another actor; the batcher's own eject is the leg's work: the leg stays carried and adopts the record's moved head) | Certifying for the record's survivors at its head, certify held until no pass runs; the attribution leg is stopped (a batcher eject: stays Attributing) |
| Attributing | `unit.ran` land | Certifying, certify held until no pass of the round is running (a scope its pass has left is stopped, not waited on) |
| Certifying | `unit.ran` exit 75, the VM lost under the pass | Certifying (`certify` again: same head, a new VM), at most [`LOST_VM_RECERTIFIES`] times; then Done (pace Infra, the round left open, never abandoned) |
| Certifying | `unit.ran` exit 77, the VM produced no output | Certifying (`certify` again, a fresh VM), at most [`NO_OUTPUT_RECERTIFIES`] times; then Done (pace Infra, the round parked open, never abandoned) |
| Certifying | `unit.ran` exit 81, a mender of the last pass is still working on the same tips, or the seeded runs are red on this head | Attributing, `after_certify` (the leg waits for the mender; a seed red is tied to a member by replaying it, `batcher-cut/README.md`; no pass is run) |
| Certifying | `unit.ran` exit 80, another certify of the round is running | Certifying (`certify` held until no pass of the round runs, then again; nothing judged, no pause) |
| Landing | observe: no `land` in flight (a restart) | Landing (`lc_certify`, `land` again; each walks the store's own state) |
| Landing | observe: batch settled LANDED in the lifecycle | forgotten, after `supersede_reds` with the round's members (ABANDONED: forgotten, nothing asked) |
| Landing | land exit 0 / 3 | Promoting if staged else Done (verdict green) |
| Landing | land refused (lock busy ×N, or any other refusal) | Done (output kept, round left open, no pause) |
| Landing | land refused for a cause on the host: a REQUIRED setting unfilled, a program past its limit, an executable only the host has | Landing with no `land` asked, then `land` again until it lands: waits of 2 minutes, doubling up to 10. No other round is cut or lands meanwhile. A moved head or a round no longer green is forgotten and taken up again |
| Idle | the pool holds members of a round that passed, at those tips, and no base fix | they are cut alone; a red pass or a refused release proves them no longer |
| Idle | an unused `batcher recut` | its members are cut and no others; if one cannot be, nothing is cut that pass and the reason is said |
| any | an `abandon` that did not end its round, the round still green | `abandon` again on the same waits and bound; the round is not landed meanwhile |
| Promoting | promotion named | Certifying for the staged round (`main.rs:1069`) |
| Done | — | Idle (`pace.advance` writes carry) |

Corpus is entered only by a carry the previous release recorded; its rows stay so that round finishes.

Illegal: any leg event whose `round_key` is not the carried round's is refused naming the state.

## Act

| Effect | Class | Deadline | Idempotency key | Refuses |
|---|---|---|---|---|
| `batcher.local.observe` | store | 10 s | tick | — (Probe) |
| `batcher.local.fetch` | git | 60 s | repo + base sha | — (`io.rs:672`) |
| `batcher.local.assemble` | git | 120 s | repo + round_key | dirty lock (`io.rs:698-753`) |
| `batcher.local.round_open` | store | 900 s (it may build a `testenv`) | repo + round_key | members ≠ named (`io.rs:1574-1597`) |
| `unit.stop` | unit | `UNIT_START_DEADLINE_MS` | `batcher.local:stop:<leg key>` | — (the leg's later `unit.ran` changes nothing) |
| `batcher.local.corpus` | unit (`unit.start`) | `SPIRA_BATCHER_WALL_SECS` | batch + run n | 2nd run while one live (`vm.rs:370`) |
| `batcher.local.stage` / `.stage_test` | unit | wall secs | staged batch | hypervisor full (`io.rs:1881`, `:1906`) |
| `batcher.local.eject` | store | 30 s | batch + bead | not in round (`io.rs:1600`, `:1628`) |
| `batcher.local.eject_red` | store | 30 s | batch + members | not in round |
| `batcher.local.withdraw` | store | 30 s | bead + version | state ≠ CERTIFIED, or a tip other than the conflicting one |
| `batcher.local.settle_unchanged` | store | 30 s | bead + version + `unchanged` | a member not SUBMITTED or CERTIFIED, or at another tip, is left alone; a failure releases the held cut, so the next tick asks again |
| `batcher.local.rebase_stale` | unit | 600 s (unverified) | bead, tip, base sha and run number; a busy run is asked again | not due (`io.rs:178`) |
| `batcher.local.image_build` | unit (class `image-build`) | `SPIRA_BATCHER_WALL_SECS` | `<repo>:image:<tag>` | a second build of the same tag |
| `batcher.local.image_clean` | git | 60 s | `<repo>:image:<tag>:clean` | the tag's build is running (also asked by each tick's sweep of leftover checkouts) |
| `batcher.local.image_rework` | store | 30 s | `<repo>:image:<tag>:rework` | a member that moved off its tip or out of SUBMITTED/CERTIFIED is skipped and logged |
| `batcher.local.certify` | unit | wall secs | batch | head ≠ worktree (`io.rs:1662`) |
| `batcher.local.lc_certify` | store | 10 s | bead + `round:<key>` | state ≠ SUBMITTED (`io.rs:830-849`) |
| `batcher.local.land` | host | 900 s (unverified) | batch | not certified; lock busy retried ×`LAND_LOCK_ATTEMPTS` (`io.rs:2002`) |
| `batcher.local.abandon` / `.promote` | store | 30 s | batch | already closed (`io.rs:1823`, `:1945`); an abandon that leaves the round open fails |
| `batcher.local.redrive` | unit | 60 s | batch | once per orphan (`io.rs:1772`) |
| `batcher.local.file` (incident/judgement/flip) | store | 30 s | incident ref, e.g. `round-orphan:<repo>:<batch>` | duplicate ref (`io.rs:1780`, `:2066`, `:2129`, `:2178`) |
| `batcher.local.supersede_reds` | store | 30 s | repo + landed head + members | none: the close and the registry clearing say their failure and never block the landing |
| `queue.step.publish_wanted` (emitted, not an effect) | publish stream | — | repo + `queue.local` | a landing, fresh or recovered, wakes publish at once |
| `batcher.local.land_refused` (emitted, not an effect) | `watch.throughput` stream | — | repo | a land attempt that was refused wakes the watch at once |
| `batcher.local.clear_landed` | store | 30 s | the registry's LANDED beads | none: a failed clear is tried again on the next tick |
| `batcher.local.pause` | store | 5 s | repo + lane | — (`pace.rs:248`) |
| `batcher.local.pause_ask` | store | 15 s | `<repo>:pause:<since>` | open duplicate ask (`mail`) |

An image is built from the commit the refusal names. A commit that names its image differently from the running release is built by its own `testenv` (`cargo run`). A refusal marked `again` (an image that cannot be named) is not remembered: the next cut asks again. When the image of more than one member's changes fails, nothing is sent back: the members are cut one at a time in rank order, each until it has landed or gone back.

Metrics (`tsd-write --family batch-round`, `io.rs:2104-2118`) become in-process `spira-otel` pushes, not an effect.

## Silence

An idle tick (no trigger, held, or driven round) emits only its probe: no Emit, no Effect. Today the held path prints only (`pace.rs:286`).

## Replaces

`spira-rounds-prod.{service,timer}`; children `systemd-run` (`vm.rs:381`), `timeout round-vm run` (`vm.rs:306`), `queue round open|eject|certify|land|abandon|stage|stage-test|promote|status` (`io.rs:1531-1960`), `queue verdict` for a forge batch left by a mode switch (`main.rs:255`, `:1258`), `timeout spira-lc` (`io.rs:197`), `bash lib.sh bead_reopen` (`io.rs:144-154`), `rebase-stale` (`io.rs:180`), `round-recert` (`io.rs:1773`), `incident.sh` (`io.rs:1307`, `:1339`, `:1793`, `:2077`), `bead.sh` (`io.rs:946`, `:2146`, `:2188`), `bash plan-matrix.sh` (`io.rs:1407`), `tsd-write` (`io.rs:2110`), `date` (`io.rs:2198`). Keys pinned: `SPIRA_RUN`, `SPIRA_DB`, `SPIRA_QUEUE_DIR`, `SPIRA_FORGE`, `SPIRA_HYPERVISOR_MEM_MIB`, `SPIRA_ROUND_VM_MEM_MIB`, `SPIRA_CI_RUNNER_MEM_MIB`, `SPIRA_BATCH_MAXPAR`, `SPIRA_BATCHER_WALL_SECS`, `SPIRA_GIT_NAME/EMAIL`, `SPIRA_LC_TIMEOUT`, `SPIRA_BATCHER_ORPHAN_REDRIVE_SECS` (`main.rs:187-223`), `SPIRA_QUEUE_LOCK_WAIT` (`main.rs:261`), `SPIRA_BATCHER_ENABLE`, `SPIRA_ROUNDS_PACING`; unregistered env reads to register:
`SPIRA_BATCHER_ROUND_SLOTS`, `_POLL_SECS`, `_LAND_LOCK_ATTEMPTS`, `_LAND_LOCK_WAIT`, `_LAND_UNPAUSE`, `SPIRA_VERDICTS`, `ROUND_CPU_QUOTA` (`main.rs:203-222`, `:378`; `vm.rs:382`).

## Reverse

Release rollback restores `spira-rounds-prod`. Per task, `Observe` mode (S4) journals every effect above as `effect.shadowed`. The repo-level stop (`world unpause --repo <r> --lanes rounds`) keeps working in both.
