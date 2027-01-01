# round-vm

`round-vm` runs one pass of a round and brings back its results. A round is a batch of branches merged into
one tree; a pass builds that tree and runs the test corpus on it. The pass needs a clean machine with a
known image, and the harness must never lose a machine or a result when something dies part-way. This
program provides both: it places the pass either on this host, inside the test container, or in a virtual
machine cloned from a template on the local hypervisor; it pushes the tree, runs the round script, streams
the results home and destroys the machine. [`queue`](../queue/README.md) (`round certify`) and
[`batcher-cut`](../batcher-cut/README.md) start it; tasks in [`spira-runtime`](../spira-runtime/README.md)
use it as a library to publish its status. It calls the hypervisor's HTTP API, `ssh`,
`rsync`, `git`, a container client (`podman` or `docker`, see below) and `spira-lc`. See [rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `round-vm`.

| Verb | What it does |
|---|---|
| `run <tree-dir> [flags]` | run one pass on the tree and pull its results |
| `release <handle>` | give back a leased machine, such as one held for its results |
| `status [--json]` | two lines on the pool, or the pool as its event log records it |
| `template <tree-dir> [--ref REV] [--toolchain V]`, `template --adopt <vmid>` | build a new template whose test image is built on it, or adopt an existing one |
| `refresh <tree-dir>` | the unattended form of `template`: build only if the template lacks the tree's image, then repoint and recycle |
| `recipe-sha [--tree DIR]` | the hash of everything a round image is built from |
| `image-check --repo NAME --tree DIR --rev SHA [--build]` | `present` or `absent <tag>`: whether the place `NAME`'s rounds run holds the image the revision needs; `absent <tag> executor=<adapter>` when the repository names a round executor. A revision that names images differently from this release is asked of its own `testenv`, compiled only with `--build` and kept under `$SPIRA_RUN/tag-testenv` |
| `preflight-plan (--force \| --tree DIR --base REF --head REF)` | which image checks a diff requires |
| `worker batch\|attr\|image` | on an executor host, run the job an adapter was sent, or answer its image question (see [the worker](#the-worker)) |
| `reap-checks` | remove the containers recorded under `$HOME`: a policy pass's check containers, a foreign pass's entry container and an ordinary pass's testenv fixtures, each on the daemon that started it; non-zero while any record of these kinds remains, stderr naming each container left |

`release` exits 0 only once the machine is destroyed and verified gone, and 1 otherwise. `status` prints exactly
`provisioning: pid <pid>|none` and `outage: <reason>|none`. An unknown verb
exits 2; no verb exits 1. Every option of `run` also accepts the `--opt=value` spelling.

Flags of `run`:

| Flag | Meaning |
|---|---|
| `--results-dir DIR` | where results land; `<run>/batch-results` by default |
| `--suites csv`, `--maxpar N`, `--toolchain V` | which suites (without it the round runs no suite batch), how many at once, which toolchain |
| `--base REF` | the landing ref the round is judged against; enables lint and the tree's fences |
| `--round-batch ID`, `--round-repo R` | the round this pass belongs to; boundaries are recorded on it live |
| `--lint-batch ID` | a batch whose members the lint is also told and whose pass this run does not record: the caller's own, or the unlanded one a staged tree is stacked on |
| `--deny-list FILE` | tests excused from this pass; parsed before any machine is taken |
| `--attr-spool DIR [--no-corpus]` | stream results while the corpus runs and serve attribution reruns |
| `--on-red CMD` | run CMD with a suite's name the moment that suite goes red |
| `--ci-entry CMD (--ci-image IMG [--ci-workdir DIR] \| --ci-on-host)` | judge a repository that is not the harness by its own CI entry point, in its image or, with `--ci-on-host`, on the VM itself with what the VM carries |
| `--only STEP` | after set-up run that one step whole and nothing else |
| `--place host` | run on this host or not at all; `host` is the only value, and any other is a usage error; refused for a repository that names a round executor |

The integration tiers leave out the tests marked `#[ignore = "needs nested containers"]`; the mark is enough,
and their names are read from the tiers' skip lines. The round then runs them all with
`testenv --runner container --nested-containers <names> --tests <names>`, as part of its integration step: a failure makes
that step red, and a run that judged none of them, found none marked, or found one name marked twice ends the pass with exit 3.

Exit codes of `run`:

| Code | Meaning |
|---|---|
| 0 | green |
| 1 | red |
| 2 | usage, a refusal before the pass, or a fault of the runner with no verdict |
| 3 | the round script refused or faulted before any verdict: the machine lacks the test image, or a foreign repository's image could not be pulled |
| 4 | the workspace build failed |
| 124 | the pass went over its wall cap |
| 75 | the machine died under the pass; nothing to pull; run again |
| 77 | the machine answered and showed no sign of the round script |
| 128 + signal | stopped by a signal, after salvaging what results it could |

Config keys, from `spira-config`: `SPIRA_RUN`, `SPIRA_ROUND_VM_STATE_DIR`, `SPIRA_ROUND_VM_HOST`
(`on` or `off`; any other word is refused), `SPIRA_ROUND_VM_HOST_ADDR`, `SPIRA_ROUND_VM_HOST_KEY`,
`SPIRA_ROUND_VM_HOST_PUBKEY`,
`SPIRA_ROUND_VM_SSH_USER`, `SPIRA_ROUND_VM_SSH_PORT`, `SPIRA_ROUND_VM_SSH_TRIES`,
`SPIRA_ROUND_VM_MIRROR_PORT`, `SPIRA_ROUND_VM_CACHE_HOME`, `SPIRA_ROUND_VM_MAXPAR`, `SPIRA_ROUND_VM_VCPUS`,
`SPIRA_ROUND_VM_MEM_MIB`, `SPIRA_ROUND_VM_ACQUIRE_DEADLINE`, `SPIRA_ROUND_VM_BOOT_TRIES`,
`SPIRA_ROUND_VM_BOOT_POLL`, `SPIRA_ROUND_VM_MAX_RETRIES`, `SPIRA_ROUND_VM_RETRY_INTERVAL`,
`SPIRA_ROUND_VM_NO_OUTPUT_SECS`, `SPIRA_ROUND_VM_PHASE_BUILD_SECS`,
`SPIRA_ROUND_VM_PHASE_VM_SECS`, `SPIRA_ROUND_VM_POST_GUARD_SECS`, `SPIRA_ROUND_VM_SETUP_ALARM_SECS`,
`SPIRA_ROUND_VM_STREAM_SECS`, `SPIRA_ROUND_VM_ATTR_LINGER`, `SPIRA_ROUND_VM_MAIL_MAILBOX`,
`SPIRA_ROUND_CERTIFY_WALL_SECS`, `SPIRA_TESTENV_REGISTRY` and the test container's caps
(`SPIRA_TESTENV_SUITE_CAP`, `SPIRA_TESTENV_GATE_CAP`, `SPIRA_TESTENV_PIDS_LIMIT`). The hypervisor's
connection is read from the file `SPIRA_PVE_ENV` names: `PVE_API_HOST`, `PVE_API_PORT`, `PVE_NODE`,
`PVE_TOKEN_ID`, `PVE_TOKEN_SECRET`, `PVE_CACERT`, `PVE_TEMPLATE_VMID`, `PVE_RUNNER_POOL`.

Library entry points other crates use: `pool::Pool` (`status_json`), `section::{read, publish}`, `config::Config`, `recipe::sha` and
`host::image_exists_args`.

## Container backend

A pass placed on this host starts every container (the image checks, the bubblewrap probe, a foreign
image's pull and `ci_entry` run, and the removal of a container a cap or a stopped pass left) on the
backend `SPIRA_CONTAINER_BACKEND` names, a Docker one at the `SPIRA_DOCKER_HOST` endpoint and never at the
environment's `DOCKER_HOST`. The image the check found is run by its ID, and the pass records the
backend, endpoint, daemon ID and image ID in `round-container-backend` beside its results. A pass in a
round VM always uses the VM's Podman, whatever the controller selected; the controller's Docker keys are
not sent to it.

A test that needs a real rootless Docker daemon lives in the `rootless_docker` module of
`tests/it` and is gated `#[cfg(feature = "docker-rootless")]`. A round runs those tests in a pass of
their own, the only one handed a daemon, which is nobody's own, as `SPIRA_CONTAINER_BACKEND=docker`
and `SPIRA_DOCKER_HOST`:

- a round VM's image runs a rootless `dockerd` under its own user, `spira-docker` (`ami-setup.sh`);
- a pass on this host uses `spira-test-docker.service`, podman's Docker-compatible API over a store of its
  own, at `SPIRA_TEST_DOCKER_SOCKET` (empty: `<run>/test-docker/spira-test-docker.sock`), with the
  `docker` client the harness finds. It runs as the operator, so a test can mount what the operator can read.

The test sandbox hands in only a socket named `spira-test-docker.sock`, never the caller's own
`SPIRA_DOCKER_HOST`. A pass whose daemon does not answer, or is not rootless, ends with exit 3, not judged,
naming the need and the endpoint; the test itself faults the same way when run without one.

One client at a time uses that daemon: a round's daemon tests (through the closing prune), its probe,
a `testenv` tier entry and a test run by hand each hold an exclusive `flock` on the socket's directory.
A second client prints who holds it and waits, up to 20 minutes, then fails; a pass that fails that
way is not judged.

A backend that does not answer (client missing, endpoint silent, daemon not rootless) is a fault with no
verdict, naming the backend and endpoint: the image check answers `Err`, `run` exits 2 and nobody is
blamed. It is never read as an absent image and a round never falls to the other backend.

## State it owns

Under the state directory (`SPIRA_ROUND_VM_STATE_DIR`; when it is empty, `round-vm` under `SPIRA_RUN`):

| Path | What it is |
|---|---|
| `pool.json` | the pool: machines, leases, the provision in flight, and the event log |
| `lock` | the file lock every read-modify-write of `pool.json` takes |
| `host-round.lock` | the host slot: one host round at a time, a kernel lock that dies with its holder |
| `template.json` | the template in use: its id, the image tag it holds, the recipe it was built from |
| `mirror.git`, `git-daemon.pid`, `git-daemon.addr` | the git mirror machines clone the tree from |
| `manifests/<tree-sha>.json` | one manifest per pass: the tree sent and the tree the machine reported, the machine, warm or cold, slots, and wall times |

`pool.json` is rewritten whole, by a temporary file and a rename, with `lock` held.

Under `<run>`:

| Path | What it is |
|---|---|
| `host-round/`, `host-round-foreign/` | the home a host round runs under, kept so the build target stays warm |
| `host-round*/round-containers/` | one record per policy check container, and under `fixtures/` one per ordinary pass's testenv fixture, that the daemon has not yet been seen to drop: the client and daemon that started it, and its ID. The same directory is kept under a pass's home on a VM or an executor |
| `host-round*/round-pass.group` | the process group of the pass running in that home and who started it |
| `host-round*/round-entry-<suffix>`, `round-entry-<suffix>.cid` | one pair per foreign entry: the daemon that started it, and its container's id, kept until that daemon no longer holds the id. The same files are kept under a pass's home on a VM or an executor |
| `tsd/` | time-series rows merged from the machine, each tagged with the machine, its vcpus and its slots |
| `tsd/cert-pass.jsonl` | one row per pass that names a round, however the pass ends: where it ran, its waits and phase seconds, its verdict |
| the results directory | `<suite>.result` files, `runner.meta`, `runner.place`, phase records, timings, fault evidence |

The program also writes pass boundaries onto the round's record through `spira-lc`.

## How it works

### Placement

A pass runs in one of two places, and `place_on_host` decides which from three facts. The pass belongs to
the host when `SPIRA_ROUND_VM_HOST` is `on` (the default), the host's container store already holds the
image the tree needs, and a pass for a foreign repository names its `--round-repo`. A round never builds an
image on the host. When any of the three is missing, the pass takes a machine from the pool on the local
hypervisor instead. Nothing else moves a pass: not a busy host slot, and not the host's load.

A pass placed on the host asks for no setting only a VM uses. A pass bound for a machine is refused, before
one is leased, when `SPIRA_ROUND_VM_HOST_KEY` is not readable, `SPIRA_ROUND_VM_CACHE_HOME` is unset, or
`SPIRA_ROUND_VM_SSH_PORT`, `_MAX_RETRIES` or `_RETRY_INTERVAL` is blank. A harness pass on the
host runs under the cargo home `SPIRA_CARGO_HOME` names, else the cache home, else `.cargo` in the home of
the user Spira runs as. Wherever it runs, its `sccache` is the one in the `spira-env` it builds from its
own tree's `flake.lock`.

The host runs one pass at a time, and the host slot (`host-round.lock`) is what holds that. A pass that
belongs to the host and finds the slot taken waits for it. It tries the lock again at the pool's poll
interval, writes `waiting for the host round slot held by pid <n>, position <p> in the queue (<waited>s)`
to the progress file at every try, and prints the same line on stderr every 30 seconds. Passes are served
in the order they asked: each takes a ticket under `host-round-queue` in the state directory, held under a
lock that dies with the pass, and only the oldest live ticket may take the slot. The wait has no end and
is not part of the run's wall, `SPIRA_ROUND_CERTIFY_WALL_SECS`, which counts from the moment the slot is
taken (the caller's hang guard stands still while `host-slot-wait` exists in the results). After each wall
of waiting the pass writes `no slot after <s>s, position <p>, holder pid <n>` and keeps its place. The
pass at the head of the line pushes `spira_round_slot_held_since`, when it first saw the present holder
(0 once it has the slot), and `spira_round_slot_held_bound_seconds`, three walls; the Grafana rule
`spira-round-slot-held` pages when the first is older than the second. A slot whose lock file cannot be opened
refuses the pass at once, exit 2. A refused pass leases no machine: it does not fall back to the pool.

Host pressure is recorded and never judged. Once a pass holds the slot, `round-vm` reads the kernel's
five-minute averages of io `full` and cpu `some` pressure and writes them to `runner.place`; no threshold
is compared with them, and a reading that is absent is written as an empty value.

`--place host` removes the pool as an alternative. A pinned pass waits for the slot in the same way, and is
refused at once, with exit 2, when the host is `off`, when the host's store lacks the image, or when a
foreign pass names no `--round-repo`. `host` is the only value `--place` takes.

Where the pass ran, and why, is written to `runner.place` beside the results as four lines: `place`, `why`,
`io_full_avg300` and `cpu_some_avg300`.

### A round executor

A `[repo.<name>]` table may set `round_executor` to the absolute path of an adapter program: the
deployment's own, reaching another host. Set with `spira-config set repo.<name>.round_executor <path> <file>`
and read through `spira-config`; a path that is relative, missing or not executable is refused, naming the
key and the path, when a round operation needs it. `run` and `image-check` find it from `--round-repo` and
`--repo`, the same setting, so they cannot disagree. Absent, the placement above is unchanged.

For such a repository every operation below goes to the adapter. The pass never takes the host slot, never
leases a machine and never reads this host's container store; there is no fallback to either. The
image tag is still computed here from the tree. `round-vm` keeps the judging, the results handling and the
round's record; the adapter owns placement and transport. `runner.place` reads `place=executor`, its `why`
names the adapter, and the pass row's place is `executor`. `--place host` is refused, naming itself and
`round_executor`. An absent image ends the pass with exit 3 (`IMAGE-ABSENT`), naming the executor and the
tag; an unreachable executor ends it with exit 2 and no verdict, naming the executor. `batcher.local` builds
nothing on this host for an executor's absent image; it readmits the members once `image-check` says
`present`.

An adapter's `run`, `start`, `attr` and `image` verbs delegate to [`round-vm worker`](#the-worker), the
supported receiver on the executor host: it decodes the job itself, so a key added to the job needs no
adapter change.

The adapter is run as `<adapter> <verb> --round <name> [flags]`. `<name>` identifies the run (`round-<pid>`)
and is the same in every call of one run. The adapter answers by exit status:

| Status | Meaning |
|---|---|
| 0 | done |
| 69 | the executor is unreachable. Every verb uses this and nothing else for "cannot reach the host", so that it is told apart from every other failure |
| 66 | `fetch` only: nothing at that path |
| anything else | the verb failed; its stderr is shown. For `run` and `attr` the status is the pass's own exit code, except 69 and 255 (which `round-vm` reads as a fault of the adapter, never as a verdict) |

| Verb | Flags and input | Output |
|---|---|---|
| `driver` | none | stdout `release=<text>` and `contract=<hex>`: what `round-vm driver` prints on the executor; an adapter forwards it unchanged. Asked before anything else; a contract other than this release's, a missing one, or a failing verb ends the pass with exit 2, no verdict and nothing prepared, naming the executor, the driver's release and both contracts. The contract is a digest of the scripts a pass performs, so a changed step changes it. `round-vm` writes the answer beside the results as `runner.driver` |
| `image` | `--tag TAG` | stdout `present` or `absent`: whether the executor holds `localhost/spira-testenv:TAG` |
| `prepare` | `--name NAME --tree DIR --commit SHA` | none. Makes the exact commit `SHA` of the git checkout at `DIR` (on the controller) available to the executor as checkout `NAME`, with that checkout's tags: a check of a release reads them. Called with `round` for the pass's commit, `base` for the landing ref the pass is judged against (when there is one) and `attr-<job>` for each attribution rerun |
| `clear` | none | none. Drops results an earlier pass left where this one's are fetched from |
| `run` | the job as JSON on stdin | the pass's log on stdout and stderr, which `round-vm` shows on its own stderr; the exit status is the pass's. Runs the round on checkout `round` in the adapter's own working directory |
| `attr` | `--name attr-<job>`, the job as JSON on stdin | exit status of the rerun on checkout `attr-<job>`; its results are fetched from `attr-results/<job>/` |
| `fetch` | `--path REL --into DIR` | copies what the executor holds at `REL` into the existing local directory `DIR`: a `REL` ending in `/` is a directory whose contents go in, any other is one file. Called while `run` is still going and again after it, for results, logs, the time series and the binaries. Status 66 when `REL` does not exist. `round-bins/` must arrive whole, its `round-bins.json` included: a green harness pass whose fetch fails or is short is INCOMPLETE |
| `fixtures` | `--dir DIR` | none. Called only for a policy run whose round checks name fixtures, after `prepare` and before `start` or `run`. `DIR` (on the controller) holds one file or directory per fixture, named by the fixture's name, each already checked against its registered digest. The adapter puts each at `round-fixtures/<name>` under the home the pass runs in, replacing what was there. It checks nothing and sends nothing else: an adapter that does not implement the verb fails it, and the run ends with exit 2 and no verdict before `start`, naming the executor and the verb, and saying the adapter must implement `fixtures` |
| `start` | the job as JSON on stdin | none. Starts the pass named by `--round` and returns at once; the pass runs on the executor, apart from this call. Asked again for an identifier it already knows, it starts nothing. The pass's own output is kept as `round-pass.log` |
| `status` | none | stdout `unknown`, `running` or `finished <exit>`: what the executor holds under `--round`. `finished` carries the pass's own exit code, which is never 69 or 255 |
| `ack` | none | none. Drops the results and checkouts kept for the pass; asked again it does nothing. Until it is asked the executor keeps a finished pass's results |
| `stop` | none | none. Ends the pass in flight; called when `round-vm` gives up on a pass or ends one on purpose, from the process that started it or another. A pass started with `start` is not stopped by a signal to `round-vm`. The adapter first ends every process of the pass, so no further check starts, then runs `round-vm reap-checks` with `HOME` the home the pass ran in, which no other running pass shares; a killed client leaves its container running, a policy check's or a foreign entry's, as a killed testenv leaves an ordinary pass's fixture, and only this removes them. A non-zero `reap-checks` fails the verb, its stderr naming each container left |
| `release` | none | none. Drops every checkout this run prepared; called once when the run ends |

`REL` is relative to the home the pass runs in on the executor: `round-work/.runtime/spira/batch-results/` for
the results, `round-bins/` for the binaries, `round-work/.runtime/spira/tsd/` for the time series, and the
files `round-runner.out`, `round-batch.out`, `round-batch.err` and `round-setup.log`, the same layout a
pass on a machine leaves. The `run` job carries `commit`, `suites`, `maxpar`, `toolchain`, `components`,
`cache_home`, `testenv_registry`, `setup_alarm_secs`, `cap_secs`, `testenv_limits`, `pids_limit`, `testenv_network`,
`testenv_fixture_security` (a list of engine argument words), `tailscale`,
`post_guard_secs`, `lint`,
`image_tag`, `ci_entry`, `ci_image`, `ci_workdir`, `fences`, `deny_list`, `only`, `round_batch`, `members`,
`resume_pass` and `contract`; the `attr` job carries `job`, `name`, `suites`, `build`, `toolchain` and `contract`, with the
`build` word of the spool protocol. `contract` is the sending release's driver contract, the one `driver`
states. `components` is the array of toolchain components the tree's `rust-toolchain.toml` declares, in
file order and empty when it declares none; the adapter installs each with `toolchain`, and `start` is sent the
same job as `run`.

The script stages the release executables into `round-bins/` beside `round-bins.json`, which names the tree
the pass tested and every executable built from it with its SHA-256, unknown fields refused:
`{"schema":1,"tree":"<tree sha>","executables":[{"name":"<file>","sha256":"<hex>"}]}`. A green harness pass
(no `--ci-entry`, `--policy-run`, `--only` or `--no-corpus`) is accepted only when the fetch succeeds, the
tree the executor reports and the manifest's are both exactly the tree that was sent, every listed executable
is there with its digest and no other executable is. Anything else is INCOMPLETE (exit 2): nothing is
installed, the pass is recorded incomplete and is not acknowledged, so `run --pass-id` collects it again. A
`build=round` attribution rerun that passed or went red is held to the same rule and is otherwise `rc=2`.

#### The worker

On the executor host, with the job's JSON on stdin:

```
round-vm worker batch --checkout DIR [--base DIR] --home DIR --cargo-home DIR    # `run` and `start`
round-vm worker attr  --checkout DIR --home DIR                                  # `attr`
round-vm worker image --tag TAG                                                  # `image`
```

The site owns placement, transport and supervision, and names every input:

| Argument | What it is |
|---|---|
| `--checkout` | the checkout `prepare` made for this call: `round`, or `attr-<job>`. A batch whose checkout's HEAD is not the job's `commit` is refused, naming both |
| `--base` | the `base` checkout; required unless the job has a `ci_entry` and no `lint` |
| `--home` | the home the pass runs in, one per pass and shared by its attribution reruns, which find it set up by the pass's own `run` (a `--no-corpus` run sends a `run` for that); `fetch` paths are relative to it |
| `--cargo-home` | the pass's Cargo home, used in place of the job's `cache_home`, which is a path of the controller's. A foreign entry's container mounts its `target/` and `cargo/` as the warm cache |

The container backend and endpoint, `SPIRA_ROUND_VM_HOST_ADDR`, `SPIRA_ROUND_VM_MIRROR_PORT` and
`SPIRA_ROUND_VM_CTR_FIT_SECS` come from the executor host's own `spira-config`. The round scripts clone from a
bare mirror the worker keeps in the home, through a rewrite in the home's `.gitconfig`; no git daemon runs.
The refs it writes there stay until the home is dropped: attribution reruns read the mirror side by side, and
each clones its own ref and `base` only.

`resume_pass` is the pass's name for an ordinary round and `null` for a job with a `ci_entry`, which
includes every policy run. It carries no store and no credential: the worker takes `round_vm_resume_url`
(`s3://<bucket>/<prefix>` or `dir:<absolute path>`) and `round_vm_resume_credentials` from the executor
host's own `spira-config`, and the controller's values of them are never sent. The pass records each
passed suite under its name and skips a suite recorded for the same tree, executables and fixture profile
by a pass of any name, saying which pass it passed in; a record that names no pass is not used. A `dir:`
store belongs outside the per-pass homes, or a lost pass takes its records with it. With the key unset the
pass prints `RESUME-OFF` and runs every suite; a store it cannot write prints `RESUME-FAILED` with the cause.

The batch and attribution verbs run the engine a pass on the host uses, so the stages, image check and result
layout are those of [a pass on the host](#a-pass-on-the-host). Their exit status is the pass's own, and 2
where the pass ended on 69 or 255, which are no verdict. A refusal is exit 2 before any stage: a missing
input, named, or a job whose `contract` is absent or is not this worker's, naming both and the worker's
release; install a driver of the controller's contract. A signal to `worker batch` kills the pass it started.
`worker image` prints `present` or `absent`. The worker removes nothing from a home that is kept between
passes: bounding it is the site's.

Each pass runs its own compiler-cache server on a local port it claims for itself (a lock on `/tmp/spira-sccache-port-<port>`, held
for the pass's life), never sccache's default, and starts it under a short temporary directory of its own, so
it starts whatever the length of `--home`. The site names no endpoint. A pass stops only its own server, so a
site can run several ordinary passes on one host; its attribution reruns use the port it recorded in
`round-launcher.env`.

#### Fixtures

A policy run (`--policy-run`) whose round checks name fixtures sends them with `fixtures`, and does not push. The
pass's own entry, which `ci_entry` carries, checks each fixture at `round-fixtures/<name>` with
`round-vm fixture-check` before the first check starts: a digest other than the registered `sha256`, or a fixture
that is absent, ends the pass with no check run and `fixtures.refused` in the results naming the fixture and both
digests; the run then ends with exit 2 and no verdict. A fixture is accepted on its digest alone. `round-vm`, the
installed driver the `driver` verb forwards, must be on the `PATH` of the pass (`/usr/local/bin` among its
directories); a pass that finds none refuses the fixtures the same way. The checks mount `round-fixtures/<name>`
read-only, and the entry removes `round-fixtures` when it ends. The verification steps are part of the driver's
`contract`, so a driver that predates them is refused before anything is sent. A pass the executor already holds
(`--pass-id`) is sent no fixtures.

#### A profiled pass

A policy run under `isolation = "offline"` adds no verb: the job's `ci_entry` carries the profile. The
executor needs, for the user the pass runs as, a rootless container runtime (the backend and endpoint the
pass exports) already holding each round check's image under its digest (at least one holding `sh`, `stat`,
`find` and `cat`), `git`, and the round's tree as a git
checkout. The profile's launch steps are part of the driver's `contract`, so a driver that predates them is
refused before anything is prepared.

#### A pass that outlives its controller

`round-vm run --pass-id ID` (`queue round certify` passes it, from the round's record) names the pass.
`<name>` in every call of that pass is `ID` rather than `round-<pid>`. Before anything is prepared or started,
`round-vm` asks `status`: a pass the executor holds is attached to (`running`) or collected (`finished`), and
nothing is prepared, cleared or started again, however long the controller was away. Only an `unknown` pass
is prepared and sent with `start`, so a controller that died before learning whether its `start` arrived finds
the pass there or not and sends it at most once. The pass's log is shown from `round-pass.log` when it has
finished, and its results and artifacts are fetched as for any pass. A running pass keeps the run's caps from
the time this process began watching it.

`run --pass-id` does not release anything. The queue calls `round-vm end-pass --repo NAME --pass ID --ack`
once the pass's verdict is on the round's record, and without `--ack` to stop a pass on purpose (the round is
abandoned, a member ejected beside the pass, or the pass superseded by one on other inputs). A release that
finds the executor unreachable is listed in `executor-owed` in the state directory, and made the next time
`round-vm` reaches that executor.

An executor that cannot be reached leaves the file `runner.unavailable` in the results once the run ends.
A pass it could not be asked for ends with exit 2 and no verdict; under `--pass-id` it is still open under that
identifier, and the next `run --pass-id ID` asks for it. An `--attr-spool` job it could not be asked for is
answered `rc=2`, and the run keeps the corpus's own exit code.

### A pass on the host

A host pass runs the same round script under a home of its own, `<run>/host-round`, in the same test
container, with a local stand-in for `ssh` and `rsync`. The script starts with a cleared environment: the
home, a login `PATH`, the user's identity, session bus and runtime directory, and the operator's container
store. Nothing the scheduler exports for itself reaches the round.

The script runs as its own process group, recorded in `round-pass.group`. A pass that ends, is cancelled or
is signalled kills that group, the group of every descendant, and a foreign entry's container, and removes
the check containers a policy entry left recorded. The next
pass first kills any group an earlier `round-vm` left behind, so two passes never share the home's
checkout, build target and results. A round that ends stops only the pass it started.

Each pass, on the host or in a VM, starts its own cache server at a port of its own (see
[the worker](#the-worker)) and stops it when it ends, so passes on one host never use or stop one another's.

A harness pass on the host builds `target/debug` and `target/spawn-tally` under the gate target root, so that a
green one's build can be kept for the landing (see [`gate`](../gate/README.md), `gate prebuild`). Such a pass also runs
`gate spawn-tally --all`, so the clippy build handed on covers every crate. A green pass
on a VM or an executor keeps only the reason there is none.

The home is kept bounded while the slot is held. Before and after the pass, `host::reclaim` removes
`round-scratch`, `attr`, `attr-results` and `attr-target`; the warm `round-work/target`, `round-resume` and
`round-releases` stay. After the unit-test build the script deletes from `target/debug` every
artifact the build no longer names (files in `deps/`; since cargo 1.100, whole units under `build/`,
build scripts' excepted), because cargo never removes a superseded artifact itself; a listing
that fails or is empty deletes nothing and never changes the verdict.

Before its test build a host round takes the gates' pooled build nearest its checkout, so it links only the
programs that differ (`take-programs`, run from the command the host writes to `<run>/host-round/round-take`;
the trust rule is in `gate/README.md`, Builds). A VM or executor round has no pool and links every program.

A foreign repository's pass uses `<run>/host-round-foreign`, because its script removes `~/round-work`.
Its entry builds in the repository's warm cache, the one `testenv` uses for that repository's gates, and
holds that cache's exclusive lock for the whole entry. It waits for running gates within the run's wall,
holding the cache's intent lock while it waits so that it goes ahead of gates that arrive later; if the
gates never let go the entry is not run and the pass is recorded incomplete.

A foreign repository's entry, and each check of a check policy, is told the shared compile cache's URL as
`SHARED_SCCACHE_ENDPOINT` when `SPIRA_SCCACHE_DAV_ADDR` is set, on a VM, an executor or this host:
`http://host.containers.internal:<port>` in a container on this host, and the Spira host's LAN address
everywhere else (`auto` is resolved on the Spira host), with no fallback between the two. With the setting
empty the variable is absent. A check's own `env` wins, and an `isolation = "offline"` check still has no
network. Docker does not define `host.containers.internal` by itself, so a host round on Docker may hand its
container a name that does not resolve.

### The pool

The hypervisor holds one round machine at a time. `machine.rs` models each as a state machine, and every
move is an event with a reason; the event log is what `status --json` reads back.

| State | Meaning |
|---|---|
| `Provisioning` | being cloned from the template and booted |
| `Leased` | held by a pass |
| `Released`, `Doomed` | given back; marked for destruction |
| `Destroyed` | verified gone |

A lease is handed out only to `run`. An acquire provisions the round's machine or waits on the provision
in flight (or on a refresh or a lease to end), retrying for as long as the deadline allows. A lease names
the process that owns it; a lease whose owner is gone is stale and the next pool operation destroys its
machine. `release` records the machine as doomed first, then destroys it and verifies it is
gone, so a crash mid-destroy is finished by the next caller. `provider.rs` holds these guarantees once, for
any provider: no machine is leaked, a destroy is verified, and a machine is addressed only by a name the
pool gave it. `pve.rs` speaks the hypervisor's API over TLS verified against `PVE_CACERT`, with no insecure
fallback.

The invariants, each held by the code named:

| Invariant | How it is held |
|---|---|
| at most one provision in flight | the pool state holds it as a single optional value, not a list |
| every cloned machine is recorded | it is always in exactly one of: the provision in flight, a lease, or doomed; every failure after the clone destroys it |
| a destroy is verified | `destroy_verified` stops the machine, deletes it, then polls until its id is absent from the hypervisor's list; one still listed stays doomed and is retried on every acquire |
| a destroy is fenced | `destroy_fenced` refuses any machine that lacks the pool's owner tag or is not named `round-<vmid>`, so the template and other clients' machines cannot be touched |
| nothing is cached | config and the hypervisor environment file are read again on every attempt, so a repaired file is picked up by the next retry |
| one alarm per outage | the first failed attempt records the outage and mails `SPIRA_ROUND_VM_MAIL_MAILBOX`; later failures are silent until an acquire succeeds, which clears it |
| a move the state table does not allow is refused | the refusal names the machine's state and writes nothing |

The host's public key reaches a new machine through the hypervisor's guest agent, written to the absolute
path of the ssh user's `authorized_keys` (the agent's working directory is not the user's home), with the
directory made mode 700 and the file mode 600 first. A panic anywhere in `round-vm` exits 2, never the
runtime's own panic code, and a panic during `run` first releases the run's machine.

### One pass

`run` proceeds in order: check the tree is a git checkout and the host key is readable; list the tree's fences; prepare the git mirror; record the start
of the pass on the round's record; place the pass; send the round script and start it detached; follow it;
pull results; install the round's binaries; release the machine. The install of a green harness pass needs the
whole verified set (see "A round executor" for the manifest): it is assembled beside `target/release` and
swapped for it in one step, so the executables directly in `target/release` are then exactly the manifest's, and
a refused or failed install leaves the directory as it was. Without the whole set the pass ends INCOMPLETE, and a
machine pass keeps its machine.

The round script is the same on the host (`REMOTE_SCRIPT`) and in a machine (`VM_SCRIPT`), except that only
the machine's lifts `kernel.apparmor_restrict_unprivileged_userns`: a round on an existing host writes no
host-wide setting, and the `bwrap` probe in the image phase alone decides whether its sandbox is fit. Its phases, in order, are
`clone`, `checkout`, `toolchain`, `image`, `preflight`, `build`, `lint`, `fences`, `unit-build`,
`unit-tests`, `integration-tests`, `release`, `suites` and `post`. It builds the tree, stages that build as
a release, and runs the suites against that release, so the binaries tested are the ones that can later be
deployed. Each phase appends a line to `round-phases` with its start time and resource counters. The
script's exit code is written to a file on the machine whichever way it ends, so a dropped `ssh` session
loses nothing: `run` reconnects and waits for the recorded code.

The machine gets the tree from a bare git mirror in the state directory. `run` points a ref of its own,
`refs/rounds/<pid>-<commit>`, at the tree's head and deletes it when the run ends; the mirror's own `HEAD`
is never moved. An anonymous read-only `git daemon` serves the mirror on `SPIRA_ROUND_VM_MIRROR_PORT`. The
script checks out exactly the round's commit and fails, naming both, if it finds another.

With `--base`, the landing ref is mirrored as `base` and two checks run before any test. The lint is the
tree's own `spira-lint --base origin/base`, handed the round's deny list and one `--gate-bead` per member of
each batch named by `--round-batch` and `--lint-batch`; if none is named, or any named one has no readable
members, the lint is red and spira-lint is not run. A hit leaves `spira-lint.result`, `spira-lint.out` and
`spira-lint.findings.jsonl` (one typed finding per line, which the caller attributes to members). The
fences are the list `gate fences` printed on the host before a machine was taken; a tree whose fences
cannot be listed is refused with exit 2. Each fence runs in the tree root against `origin/base`, appends
`<name> <secs> <rc>` to `fence-times`, and when red leaves `fence-<name>.result` and `fence-<name>.out`. A
red lint or fence ends the pass there with exit 1: no unit test or suite runs on a tree they refuse.
Without `--base` neither runs.

The script refuses with `IMAGE-ABSENT`, exit 3, when the machine's container store lacks the image the
tree needs: a round never builds its image. It prints `SETUP-SLOW` when the time from its start to the
suites exceeds `SPIRA_ROUND_VM_SETUP_ALARM_SECS`, which means something was built or fetched that the
template should hold.

The `image` phase then proves the sandbox. It starts a real fixture of the round's image with
`testenv container up` under the round's frozen config, so it has the controller's
`SPIRA_TESTENV_FIXTURE_SECURITY` and `SPIRA_TESTENV_NETWORK` exactly as every suite's fixture does, waits for
its init and `spirauser`'s user session (asking for up to 30 seconds), runs `bwrap --unshare-user --unshare-pid --ro-bind / / --proc /proc
true` in it as `spirauser`, and removes it. Each failure exits 3 before any suite, carrying the engine's or
`bwrap`'s own words: `BWRAP-PROBE-START-FAILED` (the fixture did not start, a rejected profile included),
`BWRAP-PROBE-SESSION-FAILED` (the user session did not come up) and `BWRAP-PROBE-FAILED` (`bwrap` was
refused). A site qualifies its own security value by this probe passing.

When the suites run past the cap it writes `over-cap guard=suites-cap ...` to
`round-fault-kind` and exits 124; `testenv`'s own suite cap is reported the same way, with the suites it
never reached.

Results stream to the host while the corpus runs: every `SPIRA_ROUND_VM_STREAM_SECS` the results are pulled
and each suite's output is copied before its `.result`, so a `.result` in the results directory always
means a complete suite, and a run killed part-way keeps every verdict already produced. When the suites
phase begins, `run` records the suites boundary on the round's record; a refusal of that record faults the
pass, because the record could no longer follow it.

With `--attr-spool`, the machine stays leased after the corpus so the caller can ask for reruns on it:

| File in the spool | Writer | Content |
|---|---|---|
| `req/<job>.req` | caller | `branch=<ref>`, `suites=<csv>`, `build=<word>` |
| `res/<job>/` | `round-vm` | the job's result and output files |
| `res/<job>.done` | `round-vm` | `rc=<the job's exit code>`; 2 for a failure of `round-vm`'s own |
| `corpus.done` | `round-vm` | `rc=<what run would exit with>`, written once results, time series, manifest and binaries are in place |
| `close` | caller | finish the jobs in flight, release the machine, exit |

The `build` word says what the job needs: `artifacts` (reuse the round's release binaries), `dev` (a debug
build of the job's tree), `round` (an incremental release build in the round's own work tree after the
corpus, whose binaries land), `workspace` (does it build), `unit` and `integration` (does that tier pass),
or `lint`. A request is served as soon as it appears, alongside the corpus and other jobs. After
`corpus.done`, `run` keeps serving until `close` exists and no job is in flight, or
`SPIRA_ROUND_VM_ATTR_LINGER` seconds pass. `--no-corpus` places the pass and sends the tree, skips the
corpus, writes `corpus.done` with `rc=0` and only serves the spool. A `round` request is served by a
`--no-corpus` run as it is by any other, so a caller that has stopped its `round-vm` starts another one
for it.

On a round executor a `--no-corpus` run first sets the pass's home up, so a rerun finds what a corpus pass
leaves for it however long ago the original pass was acknowledged: it sends the adapter's `run` verb the
job of a corpus pass whose `only` is `attribution-setup`. The pass checks the tree out, builds the round, stages
its release and launcher, checks the image and the sandbox and writes the unit tier's config, and runs no
lint, fence, unit test, integration test or suite. The launcher is written last: a set-up that fails leaves
no launcher, so each rerun answers `rc=2`, charging no member, and the cause is on `round-vm`'s stderr. A
round whose own tree does not build still sets up, and a rerun that needs its binaries (`artifacts`, `dev`,
`unit`, `integration`) answers `rc=2` naming the failed build; `workspace`, `lint` and `round` reruns of
other trees are judged. A home its own pass already set up (it holds a launcher) is used as it stands.

A `run` stopped by `SIGTERM`, `SIGINT` or `SIGHUP` pulls the results, the phase records and the launcher's
output before it destroys its machine or stops its host pass.

At the end of a pass that names a round, `run` appends the pass row to `tsd/cert-pass.jsonl`; a row that
cannot be written ends a judged pass as exit 2 and records it incomplete. It also sends one `test.result`
record per test to `SPIRA_OTEL_COLLECTOR_ENDPOINT`, from the per-tier timing files the script leaves, and
one per suite case. That send is bounded and changes neither the pass's record nor its exit code; an empty
endpoint sends nothing.

Binaries are installed into the round worktree's `target/release` only when the tree the machine reports
having built is exactly the tree the host sent; any other tree is refused and nothing is installed.

A repository that is not the harness runs `FOREIGN_SCRIPT` instead: it clones the tree and runs the
repository's own CI entry point in its declared image. Its exit status is the one verdict, written as
`ci.result` (`ok` or `red`) beside `ci.out`, the entry's output. The entry runs in a `run --rm` of the selected backend's client, on the image's ID, of
`--ci-image` with the tree mounted at `--ci-workdir`, under `SPIRA_TESTENV_PIDS_LIMIT`. Its own shell writes
`ci.started` before the command, which is how a caller tells a pass whose entry never started from one that
lost its connection later. A failed image pull, or a container that could not start, is a fault with exit 3
and no `ci.result`, never a red. Before the run the script records the backend and endpoint in a
`round-entry-<suffix>` of its own, and the client writes the container's id beside it, to
`round-entry-<suffix>.cid`; a podman daemon deletes that file with the container. A pass starting in a home
that holds an earlier record first removes that container on its recorded daemon, and keeps the record if the
daemon does not confirm it gone. The cap covers the entry alone: an entry still running at the cap is cut,
exits 124, records `over-cap guard=ci-entry-cap` in `round-fault-kind` and writes no `ci.result`. A deny
list, when given, is mounted into the container and named by `SPIRA_TEST_DENY_LIST`. No suite ordering,
lint, fences or binaries apply to such a pass.

### The round checks of a check policy

`round-vm run <tree> --policy-run <file>` runs the registered round checks of a repository with a check
policy (`spira-config::check_policy::RoundRun` as JSON) in place of a CI entry point. The host copies each
named fixture, verifies the copy against its registered digest, and pushes it to `~/round-fixtures` on the
VM; each check then runs once in its own image with its fixtures mounted read-only at the guest fixture
path (named by `SPIRA_FIXTURE_<NAME>`), or directly on the VM when it declares `needs`. Each leaves
`check.<name>.result` (`ok`, `red` or `fault`, seconds, exit) and `check.<name>.out` in the results; the
fixtures are removed when the entry ends.

A check's container is known only by the ID its own launch wrote (`--cidfile`), recorded under
`round-containers/` in the pass's home; nothing is found by listing or by name, image or label. The record is
dropped once the daemon says it holds no container of that ID. After each check, when the entry is ended by a
signal it can see, when the pass is stopped, and before the first check of the next pass in the home, whatever
is still recorded is removed. A container that cannot be removed stays recorded, leaves `check.<name>.unremoved`
(the ID, then the client's error) in the results, and `run` prints one line naming the check, the ID and the
error.

An ordinary pass's testenv records each fixture container the same way, under `round-containers/fixtures/`,
before it starts it, and drops the record once its own teardown has the daemon's word that the container is
gone; the round script's sandbox probe fixture is recorded the same way. A record no client wrote an ID into
is never removed by name: it is dropped once the daemon holds no container of that name. `reap-checks` and a host pass's stop remove whatever is still recorded, by ID on the recorded daemon.
An attribution rerun records under `round-reruns/` in the same home. `reap-checks` removes all of those; a
host pass's stop, which does not end reruns, leaves the record of one whose testenv is still running.

Under the policy's `isolation = "offline"` the pass first proves the runtime its client reaches is rootless
and that it holds every check's image under its digest; otherwise it runs no check, leaves `isolation.refused`
in the results naming the cause, and `run` exits 2 with no verdict. It never pulls. Each check runs with no
network, every capability dropped and no new privileges, as the guest identity that owns that clone inside a
container (the rootless runtime's user mapping decides it, so it may not be the image's default user), on its
own fresh clone of the round's commit at
`/work` (made under the pass's home, outside the results directory) with its fixtures read-only, and mounts
nothing else. A rootful runtime, as a round VM's Podman is, is therefore refused. Before the first check the
pass proves that identity reads the tree and fixtures and writes the clone, and otherwise refuses the same way;
that proof runs `stat`, `sh`, `find` and `cat` in the first of the checks' images that can run `stat`, so at
least one of them must hold all four.

### Templates

`template` clones a machine, runs the guest set-up, builds the tree's test image on it so the template keeps
the container layer cache, converts it to a template, records it in `template.json` and repoints the
hypervisor environment file at it. `refresh` does this only when the recorded template does not hold the
tree's image, claims the pool so no round starts on a machine about to be recycled, and destroys any provision
in flight afterwards.

The new template is a linked clone of the current one, so the old template's base disk stays referenced
while the new one exists. The hypervisor assigns its id; the caller never chooses one. It is named
`round-template-<first 12 of the commit>` and never `round-<vmid>`, so no pool operation can destroy it.
The image is built on it with the container layer cache kept, which is why a later change to the image's
inputs rebuilds only the layers it touches. The set-up then removes every other test image tag, the work
tree and the delivered key. The machine is shut down gracefully so the guest flushes its image store,
converted, and checked to be a template. Any failure after the clone destroys the half-built machine,
fenced on the exact name this run gave it; one that cannot be destroyed is named for the operator.

## How it fails

| What you see | Cause | What clears it |
|---|---|---|
| exit 2, "not a git checkout", "host key not readable", "host address unresolved" | the pass was refused before it began | fix the named setting |
| `waiting for the host round slot held by pid <n>, position <p> in the queue (<s>s)` on stderr every 30 seconds | another pass holds the host slot | nothing to do; the pass starts when the holder ends |
| `no slot after <s>s, position <p>, holder pid <n>` on stderr, once per `SPIRA_ROUND_CERTIFY_WALL_SECS` of waiting | the slot stayed taken for another wall | nothing to do; the pass keeps its place |
| `alarm/grafana/spira-round-slot-held` | one holder kept the slot past `SLOT_ALARM_BOUNDS` (3) of those bounds with a pass waiting | stop or free the holder; the alarm clears when it lets go |
| exit 2, "the host round slot is unreadable" | `host-round.lock` in the state directory could not be opened | fix the file or the directory's permissions |
| exit 2, pinned run refused naming an image tag | `--place host` and the host's store lacks the tree's image | build the image, or drop the pin |
| exit 2, pinned run refused, "the host is off" or "no --round-repo names the repository's warm cache" | `--place host` on a pass the host cannot take | set `SPIRA_ROUND_VM_HOST` to `on`, name the repository, or drop the pin |
| exit 2, "--place takes `host`" | `--place` was given another value | pass `host` or leave the flag out |
| exit 2, "SPIRA_ROUND_VM_HOST = ... is not on or off" | the key holds another word | set it to `on` or `off` |
| exit 2, "outside testenv's contract" | the round script ended on a code that is no verdict | read the output; `round-fault.out` names the phase |
| exit 2, "cannot list the tree's fences" | `gate fences` failed on the tree, so the round would judge nothing they guard | fix the tree's `gate.steps` |
| exit 3, `IMAGE-ABSENT` | the machine's container store lacks the tree's test image | refresh the template, or put the image in the host's store |
| exit 3, "<backend> pull ... failed" | a foreign repository's declared image could not be pulled | fix the image reference or the registry; nobody is blamed |
| exit 1, `LINT/FENCE RED before the suites` | the lint or a fence refused the merged tree | read `spira-lint.out` or `fence-<name>.out` in the results |
| `SETUP-SLOW` on stderr | set-up ran past `SPIRA_ROUND_VM_SETUP_ALARM_SECS` | refresh the template so it holds what was built or fetched |
| "refusing to destroy VM ..." | the machine lacks the pool's tag or is not named as the pool named it | nothing is touched; inspect the machine by hand |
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
pieces: the policy entry against a scripted client and, in a round, against a rootless daemon (which needs
`busybox` to make its image), the round script's deny-list handling, the script for a foreign repository, the image preflight and
its readings, and the unit deadline and pruning. The hypervisor API is exercised only against the fake
provider; no test clones a real machine.
