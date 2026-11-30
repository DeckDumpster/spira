# round-vm

`round-vm` runs one pass of a round and brings back its results. A round is a batch of branches merged into
one tree; a pass builds that tree and runs the test corpus on it. The pass needs a clean machine with a
known image, and the harness must never lose a machine or a result when something dies part-way. This
program provides both: it places the pass either on this host, inside the test container, or in a virtual
machine cloned from a template on the local hypervisor; it pushes the tree, runs the round script, streams
the results home and destroys the machine. [`queue`](../queue/README.md) (`round certify`) and
[`batcher-cut`](../batcher-cut/README.md) start it; tasks in [`spira-runtime`](../spira-runtime/README.md)
use it as a library to drain the pool and publish its status. It calls the hypervisor's HTTP API, `ssh`,
`rsync`, `git`, `podman` and `spira-lc`. See [rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `round-vm`.

| Verb | What it does |
|---|---|
| `run <tree-dir> [flags]` | run one pass on the tree and pull its results |
| `acquire`, `release <handle>` | lease a machine from the pool for an external caller, and give it back |
| `status [--json]` | three lines on the pool, or the pool as its event log records it |
| `warm` | drain, then start a background provision so the next pass finds a machine ready |
| `drain` | release the warm machine once it has sat idle |
| `reap` | destroy machines that outlived their deadline or their holder |
| `teardown` | stop the git mirror daemon |
| `template <tree-dir> [--ref REV] [--toolchain V]`, `template --adopt <vmid>` | build a new template whose test image is built on it, or adopt an existing one |
| `refresh <tree-dir>` | the unattended form of `template`: build only if the template lacks the tree's image, then repoint and recycle |
| `template-check` | whether the configured template exists and was built from the current recipe |
| `recipe-sha [--tree DIR]` | the hash of everything a round image is built from |
| `image-check --tree DIR --rev SHA` | `present` or `absent <tag>`: whether this host's store holds the image the revision needs |
| `preflight-plan (--force \| --tree DIR --base REF --head REF)` | which image checks a diff requires |
| `section` | publish the pool's status section to the control store |

Flags of `run`:

| Flag | Meaning |
|---|---|
| `--results-dir DIR` | where results land; `<run>/batch-results` by default |
| `--suites csv`, `--maxpar N`, `--toolchain V` | which suites, how many at once, which toolchain |
| `--base REF` | the landing ref the round is judged against; enables lint and the tree's fences |
| `--round-batch ID`, `--round-repo R` | the round this pass belongs to; boundaries are recorded on it live |
| `--deny-list FILE` | tests excused from this pass; parsed before any machine is taken |
| `--attr-spool DIR [--no-corpus]` | stream results while the corpus runs and serve attribution reruns |
| `--on-red CMD` | run CMD with a suite's name the moment that suite goes red |
| `--ci-entry CMD --ci-image IMG [--ci-workdir DIR]` | judge a repository that is not the harness by its own CI entry point |
| `--only STEP` | after set-up run that one step whole and nothing else |
| `--place host` | run on this host only; wait for the host slot within the run's wall |

Exit codes of `run`:

| Code | Meaning |
|---|---|
| 0 | green |
| 1 | red |
| 2 | usage, a refusal before the pass, or a fault of the runner with no verdict |
| 4 | the workspace build failed |
| 124 | the pass went over its wall cap |
| 75 | the machine died under the pass; nothing to pull; run again |
| 77 | the machine answered and showed no sign of the round script |
| 128 + signal | stopped by a signal, after salvaging what results it could |

Config keys, from `spira-config`: `SPIRA_RUN`, `SPIRA_ROUND_VM_STATE_DIR`, `SPIRA_ROUND_VM_HOST`
(`on` or `off`), `SPIRA_ROUND_VM_HOST_IO_FULL_5M_TM90`, `SPIRA_ROUND_VM_HOST_CPU_SOME_5M_TM90`,
`SPIRA_ROUND_VM_HOST_ADDR`, `SPIRA_ROUND_VM_HOST_KEY`, `SPIRA_ROUND_VM_HOST_PUBKEY`,
`SPIRA_ROUND_VM_SSH_USER`, `SPIRA_ROUND_VM_SSH_PORT`, `SPIRA_ROUND_VM_SSH_TRIES`,
`SPIRA_ROUND_VM_MIRROR_PORT`, `SPIRA_ROUND_VM_CACHE_HOME`, `SPIRA_ROUND_VM_MAXPAR`, `SPIRA_ROUND_VM_VCPUS`,
`SPIRA_ROUND_VM_MEM_MIB`, `SPIRA_ROUND_VM_ACQUIRE_DEADLINE`, `SPIRA_ROUND_VM_BOOT_TRIES`,
`SPIRA_ROUND_VM_BOOT_POLL`, `SPIRA_ROUND_VM_MAX_RETRIES`, `SPIRA_ROUND_VM_RETRY_INTERVAL`,
`SPIRA_ROUND_VM_WARM_IDLE_SECS`, `SPIRA_ROUND_VM_NO_OUTPUT_SECS`, `SPIRA_ROUND_VM_PHASE_BUILD_SECS`,
`SPIRA_ROUND_VM_PHASE_VM_SECS`, `SPIRA_ROUND_VM_POST_GUARD_SECS`, `SPIRA_ROUND_VM_SETUP_ALARM_SECS`,
`SPIRA_ROUND_VM_STREAM_SECS`, `SPIRA_ROUND_VM_ATTR_LINGER`, `SPIRA_ROUND_VM_MAIL_MAILBOX`,
`SPIRA_ROUND_CERTIFY_WALL_SECS`, `SPIRA_TESTENV_REGISTRY` and the test container's caps
(`SPIRA_TESTENV_SUITE_CAP`, `SPIRA_TESTENV_GATE_CAP`, `SPIRA_TESTENV_PIDS_LIMIT`). The hypervisor's
connection is read from the file `SPIRA_PVE_ENV` names: `PVE_API_HOST`, `PVE_API_PORT`, `PVE_NODE`,
`PVE_TOKEN_ID`, `PVE_TOKEN_SECRET`, `PVE_CACERT`, `PVE_TEMPLATE_VMID`, `PVE_RUNNER_POOL`.

Library entry points other crates use: `pool::Pool` (`status_json`, `drain_view`, `release_idle`),
`pool::drain_choice`, `section::{read, publish}`, `config::Config`, `recipe::sha` and
`host::image_exists_args`.

## State it owns

Under the state directory (`SPIRA_ROUND_VM_STATE_DIR`):

| Path | What it is |
|---|---|
| `pool.json` | the pool: machines, leases, the provision in flight, and the event log |
| `lock` | the file lock every read-modify-write of `pool.json` takes |
| `host-round.lock` | the host slot: one host round at a time, a kernel lock that dies with its holder |
| `template.json` | the template in use: its id, the image tag it holds, the recipe it was built from |
| `mirror.git`, `git-daemon.pid`, `git-daemon.addr` | the git mirror machines clone the tree from |
| `provisioning.out` | output of the background provision |
| `manifests/` | one manifest per pass of what was installed |

Under `<run>`:

| Path | What it is |
|---|---|
| `host-round/`, `host-round-foreign/` | the home a host round runs under, kept so the build target stays warm |
| `round-progress.json` | the running pass's live progress, rewritten at each finished suite and phase change |
| `tsd/` | time-series rows merged from the machine |
| the results directory | `<suite>.result` files, `runner.meta`, `runner.place`, phase records, timings, fault evidence |

The program also writes pass boundaries onto the round's record through `spira-lc`.

## How it works

### Placement

A pass runs in one of two places. `place_on_host` offers it to the host first. The host takes it when
`SPIRA_ROUND_VM_HOST` is `on`, the host's container store already holds the image the tree needs, the host
slot is free, and the host's five-minute io and cpu pressure are under their thresholds. A round never
builds an image on the host. Otherwise the pass takes a machine from the pool on the local hypervisor.
`--place host` removes the alternative: the pass waits for the host slot within its wall and then refuses,
naming the holder. Where the pass ran, and why, is written to `runner.place` beside the results.

### The pool

The hypervisor holds one round machine at a time. `machine.rs` models each as a state machine, and every
move is an event with a reason; the event log is what `status --json` reads back.

| State | Meaning |
|---|---|
| `Provisioning` | being cloned from the template and booted |
| `Ready` | warm, waiting for a pass |
| `Leased` | held by a pass |
| `Released`, `Doomed` | given back; marked for destruction |
| `Destroyed` | verified gone |

`acquire` hands out the ready machine or provisions one, retrying for as long as the deadline allows. A
lease names the process that holds it; a lease whose holder is gone is stale and the next pool operation
destroys its machine. `release` records the machine as doomed first, then destroys it and verifies it is
gone, so a crash mid-destroy is finished by the next caller. `provider.rs` holds these guarantees once, for
any provider: no machine is leaked, a destroy is verified, and a machine is addressed only by a name the
pool gave it. `pve.rs` speaks the hypervisor's API over TLS verified against `PVE_CACERT`, with no insecure
fallback.

### One pass

`run` proceeds in order: check the tree is a git checkout and the host key is readable; order the corpus
longest first from recorded suite times; list the tree's fences; prepare the git mirror; record the start
of the pass on the round's record; place the pass; send the round script and start it detached; follow it;
pull results; install the round's binaries; release the machine.

The round script (`REMOTE_SCRIPT`) is the same on the host and in a machine. Its phases, in order, are
`clone`, `checkout`, `toolchain`, `image`, `preflight`, `build`, `lint`, `fences`, `unit-build`,
`unit-tests`, `integration-tests`, `release`, `suites` and `post`. It builds the tree, stages that build as
a release, and runs the suites against that release, so the binaries tested are the ones that can later be
deployed. Each phase appends a line to `round-phases` with its start time and resource counters. The
script's exit code is written to a file on the machine whichever way it ends, so a dropped `ssh` session
loses nothing: `run` reconnects and waits for the recorded code.

Results stream to the host while the corpus runs. When the suites phase begins, `run` records the suites
boundary on the round's record; a refusal of that record faults the pass, because the record could no
longer follow it. With `--attr-spool`, the caller writes rerun requests as `req/<job>.req`; `run` answers
each on the same machine with `res/<job>/` and `res/<job>.done`, writes `corpus.done` when the corpus's own
results are in place, and releases the machine once a `close` file appears.

Binaries are installed into the round worktree's `target/release` only when the tree the machine reports
having built is exactly the tree the host sent; any other tree is refused and nothing is installed.

A repository that is not the harness runs `FOREIGN_SCRIPT` instead: it clones the tree and runs the
repository's own CI entry point in its declared image. Its exit status is the one verdict, written as
`ci.result`.

### Templates

`template` clones a machine, runs the guest set-up, builds the tree's test image on it so the template keeps
the container layer cache, converts it to a template, records it in `template.json` and repoints the
hypervisor environment file at it. `refresh` does this only when the recorded template does not hold the
tree's image, claims the pool so no round starts on a machine about to be recycled, and recycles the warm
machine afterwards.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| exit 2, "not a git checkout", "host key not readable", "host address unresolved" | the pass was refused before it began | fix the named setting |
| exit 2, pinned run refused naming the slot holder | `--place host` and the slot stayed taken for the wall | wait for the holder |
| exit 2, pinned run refused naming an image tag | the host's store lacks the tree's image | build the image, or drop the pin |
| exit 2, "outside testenv's contract" | the round script ended on a code that is no verdict | read the output; `round-fault.out` names the phase |
| exit 75 | the hypervisor says the machine is gone | run the pass again |
| exit 77 | no round script output within `SPIRA_ROUND_VM_NO_OUTPUT_SECS` | the boot log tail is kept as `vm-boot.tail`; run again |
| exit 124 | the wall cap fired | `round-fault-kind` reads `over-cap`; the caller decides |
| "refusing binaries: tree sha ... does not match" | the machine built another tree | nothing is installed; the pass has no verdict |
| a machine held after a dropped session | results could not be pulled | `round-vm release <handle>` once they are |
| an outage mail | the pool could not provision within its retries | repair the hypervisor or template; one mail per outage |
| `template` refused, cache home not set | `SPIRA_ROUND_VM_CACHE_HOME` is unset | set it once |

A pass with no verdict is named from what the script left behind: its phase marker, its log and the
launcher's output. The named fault is written to `round-fault.out`, where `queue round certify` reads it.

## How it is tested

Unit tests beside each module use `testutil`: a temporary directory, a fake provider with a table of
machines, and a fake alarm. They cover the pool's state machine, lease staleness, placement, the exit code
mapping and the spool protocol. The integration tests under `tests/` (feature `integration`) run real
pieces: the round script's deny-list handling, the script for a foreign repository, the image preflight and
its readings, and the unit deadline and pruning. The hypervisor API is exercised only against the fake
provider; no test clones a real machine.
