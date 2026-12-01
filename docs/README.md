# Documentation

This is the index of the harness's documentation. It has three layers. Six guides describe the system as a
whole. Fifteen group documents under `components/` each describe one area and the crates in it. Every crate
has a `README.md` in its own directory, linked from its group document, with the same five sections:
interface, state it owns, how it works, how it fails and how it is tested.

The [README](../README.md) at the root of the repository says what the harness is in a few screens; start
there if you have not read it.

## Reading order

**If you are evaluating it.** Read [concepts](concepts.md) for the ideas and the three properties the design
holds to, then [architecture](architecture.md) for the processes, the two stores, the path of one bead and
the failure model. The first section of [install](install.md) says what a machine needs. Keep the
[glossary](glossary.md) open beside them.

**If you are operating it.** Read [concepts](concepts.md), then [install](install.md) from start to finish,
then [operating](operating.md), which is organised by task. When something stops, the failure model in
[architecture](architecture.md) says what survives, and
[detection and repair](components/detection-and-repair.md) says which detector owns which condition. [Cockpit](components/cockpit.md) and
[messaging and law](components/messaging-and-law.md) explain the surfaces you look at and answer through.

**If you are changing it.** Read [concepts](concepts.md) and [architecture](architecture.md), then
[development](development.md) for building, the test tiers, the static fences and the recipes. Then read the
group document for the area you will touch and the `README.md` of each crate involved.
[Lifecycle](components/lifecycle.md) and [runtime](components/runtime.md) state rules that a change anywhere
must keep, and [simulator](components/simulator.md) explains how the loop itself is tested.

## Guides

| Guide | What it covers |
|---|---|
| [Concepts](concepts.md) | The ideas the harness is built from, in the order a newcomer needs them: what each is, why it exists and where to read more. |
| [Architecture](architecture.md) | The harness on one machine: long-lived and transient processes, the two stores, the path of one bead, data flows, the on-disk layout and the failure model. |
| [Install](install.md) | What the machine needs, the configuration file, registering a repository, obtaining a release, the installer, activation, and upgrading, rollback and hotfix. |
| [Operating](operating.md) | Day-to-day tasks: seeing state, filing work, answering asks, stopping and draining, holds, rounds, releases, alarms and incidents, subscriptions, statutes, backups. |
| [Development](development.md) | The workspace layout, building, tests, static fences, how a change travels, and recipes for adding a configuration key, a task, a topic or a unit template. |
| [Glossary](glossary.md) | One alphabetical list of every term, each with a pointer to the document that explains it. |

## Components

Each group document gives the group's purpose, its main flow across crates, a table of members and its
contracts with the other groups. The crate lists below are the member tables of those documents.

| Group | What it describes | Crates |
|---|---|---|
| [Foundations](components/foundations.md) | Operating-system ports with simulated twins, path constants, test scaffolding, telemetry and the feeders of the observation stores. | `ports`, `system-paths`, `testkit`, `spira-test-id`, `spira-otel`, `tsd`, `tsd-lifecycle-export`, `unit-run`, `proc-starts`, `supervise` |
| [Configuration and releases](components/configuration-and-releases.md) | The key registry and `spira.toml`, releases and activation, the installer, the health report, skew and the repository contract. | `spira-config`, `install`, `release`, `skew`, `doctor`, `repo-contract` |
| [Stores](components/stores.md) | The control store's contract, engine, client and projection, planning-store durability and the web view. | `state-store`, `state-store-sqlite`, `spira-store`, `store-view`, `store-persist`, `loom` |
| [Lifecycle](components/lifecycle.md) | The state machines for beads, deliveries, batches, asks and mendings, the one service that applies them, and the analyser that refuses other paths. | `lifecycle`, `spira-lc`, `lifecycle-guard` |
| [Runtime](components/runtime.md) | The event engine, the scheduler service, the watchdog, suspensions, and the `world`, `dwarves` and `slay` controls. | `runtime`, `spira-runtime`, `watchdog`, `spira-ctrl`, `spira-world` |
| [Runtime tasks](components/runtime-tasks.md) | The catalogue of every task the scheduler hosts: its trigger, what it reads and writes, the library behind it and how it fails. | none of its own; the tasks live in `spira-runtime` and call the other groups' libraries |
| [Dwarves and work](components/dwarves-and-work.md) | The dwarf runner, the client a session uses, claim ranking, the call planner, bead filing and the tending personas. | `dwarf`, `work`, `spira-claim`, `sentinel`, `bead`, `habits`, `groomer`, `mender`, `archivist`, `pilgrimage`, `pilgrim-login` |
| [Gates and tests](components/gates-and-tests.md) | The gate, the test runner and sandbox, suite selection, the test registry, the use-case catalogue and the static fences. | `gate`, `gate-run`, `gate-worker`, `gate-diag`, `gate-check`, `testenv`, `suite-select`, `test-registry`, `test-plan`, `spira-lint` |
| [Rounds and landing](components/rounds-and-landing.md) | The merge queue, round membership and attribution, the landing pass, the screen, round machines, cleanup and the forge seam. | `queue`, `batcher`, `batcher-cut`, `landing-pass`, `sift`, `rebase-stale`, `round-vm`, `sccache-dav`, `hel`, `forge`, `broker` |
| [Detection and repair](components/detection-and-repair.md) | The reconcilers, liveness and stall detectors, incidents and alarms, and disk reclaim. | `reconciler-engine`, `reconciler`, `reconciler-flow`, `reconciler-alert`, `desired-state`, `heimdall`, `czar-pass`, `strand`, `watchtower`, `perf-watch`, `refusal-watch`, `watchd`, `incident`, `census`, `mimir-trigger`, `reclaim` |
| [Messaging and law](components/messaging-and-law.md) | Publishing and subscribing to topics, mail and asks, statutes and runbooks. | `spira-pub`, `spira-sub`, `mail`, `spira-submission`, `rule`, `statute-check`, `sop` |
| [Cockpit](components/cockpit.md) | The terminal layout, the collector and ops pane, the status line, ask tools and the review flows. | `cockpit-ops` (in `cockpit/ops`), `panel` (in `cockpit/panel`), `cockpit-collect`, `ctx-meter`, `cr`, `margin-client`, `design-review` |
| [Intake](components/intake.md) | Work entering from forge issues, shared-crate releases, product hosts and runtimes leaving support. | `gh-intake`, `kit-bump`, `filings-collect`, `runtime-watch` |
| [Simulator](components/simulator.md) | The seeded virtual-time loop, effect doubles, scratch worlds and scenarios. | `sim`, `spira-sim` (in `spira/sim`) |
| [Scripts, units and workflows](components/scripts-units-and-workflows.md) | The shell layer, the unit templates, the CI workflows and the top-level files. | no crates; the directories `spira`, `systemd`, `.github/workflows`, `tools`, `.spira`, `.config` |

Every directory in the tree that holds a cargo package appears in exactly one row above. A crate's document
is at `<crate directory>/README.md`; [spira/README.md](../spira/README.md) and
[systemd/README.md](../systemd/README.md) document the two directories that are not crates.

## Other material under `docs/`

The directories and files below sit beside the guides. They are not part of this set of documents, are not
linked from it, and may describe the system as it stood when each was written. The descriptions are taken
from their file names.

| Path | What it holds |
|---|---|
| `design/` | Three design notes: the inputs to the claim rule, mail, and the classification of simulator suites. |
| `measurements/` | Two dated measurement write-ups: the gate in CI on a 16-core runner, and the contents of the store. |
| `runbooks/` | Two operator procedures: rounds, and changing the store's layout. |
| `screenshots/` | Four SVG captures of the ops pane: flow with and without unread mail, a round, and the state machine view. |
| `spikes/` | Investigation write-ups, each a question in its file name (why a store call or the landing gate was slow, whether a fast-forward push works under branch protection, proof that a channel wakes a session, test identity), most with a directory of evidence beside them. |
| `test-plan/` | The use-case catalogue by area, as paired `.md` and `.toml` files (dispatch, dwarf execution, gate verdict, landing and merge queue, operator channel, safety fences and others) with its own `README.md`. The [test-plan crate](../test-plan/README.md) defines and validates this catalogue. |
| `landing-parity.md`, `reinstall-runbook.md`, `time-only-waits.md` | Three single documents: a note on landing parity, a procedure for reinstalling, and a note on waits that depend only on time. |
