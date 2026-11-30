# round-vm — design

Replaces `spira/round-vm.sh` and `spira/round-vm-provider-pve.sh` (sp-o3o6z;
`law-new-subsystems-are-rust`). The approved design is the brain wiki's
`projects/spira/designs/round-vm-2026-09-28.md`. This file is the crate's own contract:
what the program is for, what it promises, and the shape of every piece of data it handles.
The code is written against this document rather than ported from the bash, which is
where the six live bugs came from.

## 1. Intent

A round's full test corpus runs on a **dedicated VM cloned from the CI template**, not on
the host the live dwarves share. The verdict, the per-suite results, the `--with-bins`
binaries and the suite telemetry come back to the host, to the places landing already
reads them. Landing, production and publish do not move.

A **pool of one** keeps a warm VM booted in advance, so a round does not pay for the
clone. A used VM is destroyed and never reused, so no cleanup step exists.

There is **no local mode**. If the hypervisor cannot produce a VM, the round waits and
retries, and the operator is alarmed once per outage. Every recorded round time therefore
means the same thing.

## 2. Contract

### 2.1 Commands (the interface callers depend on)

| command | stdout | exit |
|---|---|---|
| `round-vm teardown` | — | 0; stops the mirror daemon for the state dir (nothing running is success) |
| `round-vm acquire` | `<handle> <addr> <warm\|cold>` | 0 success; 1 gave up (only when `SPIRA_ROUND_VM_MAX_RETRIES` > 0) |
| `round-vm release <handle>` | nothing | 0 destroyed and verified gone; 1 failed; 2 usage |
| `round-vm run <tree-dir> [--suites CSV; absent = whole corpus, longest recorded median first, unrecorded first with an alarm] [--maxpar N] [--toolchain V] [--results-dir D] [--base REF] [--ci-entry CMD --ci-image IMAGE [--ci-workdir DIR]]` | the remote batch's own output | see 2.2 |
| `round-vm status` | exactly three lines: `ready: <handle> <addr>\|none`, `provisioning: pid <pid>\|none`, `outage: <reason>\|none` | 0 |
| `round-vm status --json` | the pool as recorded: `ready`, `provisioning`, `refreshing`, `outage`, `template`, `leases`, `doomed`, `vms` (state, since, age, reason) and the last 50 `events` | 0 |
| `round-vm warm` | `spare: provisioning\|not needed` — first runs `drain`; then starts the background provision when nothing is ready, in flight or refreshing, and never under `ec2-always`/`ec2-only` | 0 |
| `round-vm drain` | `warm: N released` — destroys the unleased ready VM under `ec2-always`/`ec2-only`, or once it has been ready `SPIRA_ROUND_VM_WARM_IDLE_SECS`; never a leased VM | 0 |
| `round-vm _provision-bg` | internal: the one background provision | 0 |
| `round-vm template <tree-dir>` | `<new-template-vmid> <image-ref>` | 0 built, verified a template; 1 failed (the half-built VM destroyed, or named if it could not be); 2 usage/preflight |

Every option also accepts the `--opt=value` spelling. An unknown verb or no verb exits 1.

`warm` means a ready VM was handed out without waiting. `cold` means `acquire` had to
wait for a VM, whether it provisioned one itself or waited on the provision in flight.

`--ci-entry CMD` is the round of a registered repository that is not the harness: the VM clones the tree and runs `CMD` (the repository's own CI entry point, declared as `ci_entry` in its `.spira/testenv.toml`) instead of the corpus, so the round covers what CI covers. Its exit status is the one verdict, recorded as `ci.result` (`ok`/`red`) beside `ci.out` (its output and exit status, the file the mender bead quotes); the entry runs in a `podman run --rm` of the declared image (`--ci-image`, required with `--ci-entry`) with the tree mounted at the declared workdir (`--ci-workdir`, default `/work`); the container runs under the operator's `SPIRA_TESTENV_PIDS_LIMIT` (`--pids-limit`, as host testenv runs that repository's tiers; a script sent none refuses), and `ci.out` opens with `round-vm: container pids.max <value>` as read inside it, reported rather than compared; a failed `podman pull` is a fault (exit 3, no `ci.result`), never a red; the entry's own shell, inside the image, writes `ci.started` before running `CMD`, and both the streaming and the final pull carry it into the results, so `queue round certify` books a pass with no `ci.result` as infrastructure only when the entry never started (an entry that loses ssh within one stream interval of starting is still unmarked); no suite ordering, image build, lint or binaries apply. A handed `--deny-list` is written to `~/round-deny-list` on the VM, mounted in the entry's container at `system_paths::guest::FOREIGN_DENY_LIST`, and named there by `SPIRA_TEST_DENY_LIST`; a declared tier under testenv gets it at the same path. With no list the container gets neither. The script stamps `clone`, `pull` and `entry` into `round-phases` and `round-phase`. The cap covers the entry alone: one still running at the cap is cut (exit 124; an entry that exits 124 or 137 before the cap is an ordinary red), records `over-cap guard=ci-entry-cap phase=entry elapsed=<N>s cap=<C>s` in `round-fault-kind` and writes no `ci.result`; clone and pull stay under the caller's hang guard. `queue round certify` treats either cut as an over-cap pass (certified once more, a capacity fault on the second, no member implicated) and, when no kind was recorded, names it `guard=hang-guard` with the last phase stamped (`lease` when none). Every not-green exit of its `ci_entry` pass that has no red step prints `fault=FAULT <why>` on stdout.

### 2.2 `run`

1. Preflight, each exiting **2** with a message naming what is wrong: `<tree-dir>` is not
   a git checkout (the path is named); `SPIRA_ROUND_VM_HOST_ADDR` is unset (the variable is
   named); `SPIRA_ROUND_VM_HOST_KEY` is unreadable (the path is named);
   `SPIRA_ROUND_VM_CACHE_HOME` is unset (sp-xjnzl's own follow-up, sp-xjnzl-2: this binary
   resolves its OWN config for the VM-side `CARGO_HOME`, never the caller's ambient
   `CARGO_HOME` — a systemd unit, unlike an interactive shell, never sets one, and a
   production sweep run that way faulted the moment it defaulted to the VM's own ambient
   `/root/.cargo`, which does not match where the template actually installed `sccache`;
   `law-a-binary-resolves-the-config-it-reads`).
2. Update the read-only bare mirror `<state>/mirror.git` so `refs/rounds/<run>` is
   `<tree-dir>`'s HEAD; the mirror's own `HEAD` is never moved or read, and the ref is deleted
   when the run ends. Make sure an anonymous read-only `git daemon`
   serves `<state>` on `SPIRA_ROUND_VM_MIRROR_PORT`.
3. `acquire`. The VM is **leased to this process** from this point on.
4. Wait until ssh reaches the VM. On the VM: clone `git://<host-addr>:<port>/mirror.git`,
   fetch the run's ref and check out exactly the round's commit (a different commit fails
   naming both shas), then act as a **launcher** (runtime-is-a-release, sp-dvfea; the GitHub CI twin is
   sp-6cbna): `cargo build --profile release --workspace` (a failure exits 4, testenv's
   build-failure code), stage that build as a release with the round's own `release build
   <sha> --bin-dir target/release --releases ~/round-releases`, and set `SPIRA_RELEASE`,
   `SPIRA_REPO=~/round-work` (a release is not a checkout; without it testenv, run from the
   release, cannot resolve the base ref) and `PATH` **outright** (`$SPIRA_RELEASE/bin:$SPIRA_RELEASE/spira:~/.cargo/bin:` the system
   directories), refusing (exit 2) unless `spira-config` then resolves into that release.
   Both are written to `~/round-launcher.env` for the attribution jobs (§2.2a), which source
   it. Without this every conf.sh load on the VM printed `spira-config: command not found`
   (conf.sh fails closed without it, sp-c7b85). Then `testenv --mode parallel --profile
   release [--suites CSV] round` by name from the release, with `SPIRA_BATCH_MAXPAR` and, if
   given, `RUSTUP_TOOLCHAIN`, and if configured `SPIRA_TESTENV_REGISTRY` (so a changed test-image tag costs the VM one pull rather than a full rebuild); then stage `target/release`'s executables into `~/round-bins/`.
5. rsync back `batch-results/` (flattened out of any one-level `BATCH_KEY` nesting into the
   results dir, default `$SPIRA_RUN/batch-results`), `tsd/*.jsonl` (merged into
   `$SPIRA_RUN/tsd`, tagged `ran_on`, `vcpus`, `maxpar`) and `round-bins/`.
6. Write `<state>/manifests/<tree-sha>.json` (schema 3.4).
7. Install the pulled executables into `<tree-dir>/target/release` — where `queue
   land-local --worktree <tree-dir>` reads them — **only if** the VM's `batch.meta`
   reports (`tree=`) this tree's own sha. A mismatch, or no report, installs nothing and
   names both shas.
8. Release the VM (destroy, verify gone).

Exit code: the remote `testenv-batch.sh`'s own code when it ran and was non-zero (1 red,
2/3 its harness faults, 4 `--with-bins` build failure), so a caller reads `round-vm run`
exactly as it would read `testenv-batch.sh`. Otherwise **2** if round-vm itself failed
(preflight, mirror, acquire, the VM never became reachable over ssh, ssh transport error
255, results missing after a green run, refused binaries), else 0.

**The exit set is closed: {0, 1, 2, 3, 4}** (sp-dp872). A remote exit outside testenv's own
contract — cargo's 101, git's 128, a signal — never reached a verdict and is round-vm's own
fault: **2**, with the remote code named on stderr. A panic anywhere in round-vm is also
**2**, never Rust's 101 (`cli::no_panic`); a panic during `run` first releases the run's VM
(G2). Scar: the first two rounds cut from the release ended "unexpected exit 101" — cargo's
code, because testenv had grown a second binary (`bd-meter`) and the remote `cargo run -p
testenv` could no longer choose one. Every remote `cargo run` names `--bin testenv`, and
testenv declares `default-run`.

**The lint step.** With `--base <ref>` the host mirrors that ref as `base`, and the VM runs the
tree's own `spira-lint --base origin/base` before the suites. A hit makes the round red: a
`spira-lint.result` (status `red`) and `spira-lint.out` land in the results beside the suites,
the findings land as `spira-lint.findings.jsonl`, one typed record per line (`spira_lint::record`),
which the host attributes from the members' changed paths and the round's own commits, and the
step's wall time is reported as `LINT: <n>s of the 900s cap`. Without `--base` no lint runs.
`queue round certify` and `batcher-cut` both pass it.

**The fences.** With `--base`, the host runs `gate fences --tree <tree-dir> --bin-dir
target/release` before it takes a VM and ships the list (`name<TAB>command` per fence) to the
VM; a tree whose fences cannot be listed is refused (exit 2). The build fence is not listed: the
round's workspace build and unit tier are its compile check. After the lint the VM runs each
in the tree root with `SPIRA_GATE_BASE=origin/base` and records its seconds in `fence-times`; a
red one is also a `fence-<name>.result` (status `red`) and ends the pass before any unit test or
suite. The seconds reach the pass record as `fence_s` and the
`spira_cert_pass_fence_seconds` series. Nothing runs the fences on the host.

**The test tiers' words** come from `spira_config::unit_tier`, the one definition the gate's test
phase shares: the unit tier (`cargo nextest run`, one process per test, `--lib --bins`), the
integration tier (`cargo test --test '*'`) and the nextest config. The round gives
them `--workspace` and its `unittest` profile, the gate `-p <crate>…` and `dev`; the attribution
reruns (`spool.rs`) use the same words.

#### A VM that never starts the round

While the batch's ssh runs, `run` looks every `stream_every` for the round script's log on the VM
(`round-script.log`, not empty). None within `SPIRA_ROUND_VM_NO_OUTPUT_SECS` (180) of the batch
starting is a VM fault of its own: `run` stops the ssh, keeps the tail of the VM's cloud-init
output and kernel log as `vm-boot.tail` (never the user-data, which carries secrets), writes
`round-fault.out` (`FAULT vm-no-output: VM produced no output`), records the pass incomplete,
destroys the VM and exits 77. `queue round certify` passes 77 through, counts it on the round per
head and holds it against no member; `round-recert` certifies once more, on a fresh VM, and a second
77 parks the round and pages. A repository CI entry (`--ci-entry`) is not watched.

#### The round script's logs

No VM script runs an external log copier. A line of the script's own is appended to each file it
belongs in (`log_line`); a stream copied while it runs goes through the shell function
`round_copy`, which reads to EOF and exits 0 whatever its outputs do, so a pipeline's status is
the producer's. A script-wide copier gone before the script ends adds
`copier=dead:<stdout|stderr>` to `round-phase`, and a panic that the launcher's stderr holds and
`round-script.log` lacks is quoted in the `ROUND-FAULT:` line.

#### The pass record

A `run` with `--round-batch` appends exactly one row to `$SPIRA_RUN/tsd/cert-pass.jsonl` however
it ends: repo, batch, pass (the batch's current pass), members, instance type, vcpus,
where (`ec2`|`proxmox`), capacity wait (the lease), boot, build and suites seconds, verdict and a
cause from the closed set `green, red-attributed, over-cap, vm-lost, infra, contention-flake`
(exit 0, 1, 124, ssh lost or unreachable, else). Exit 124 also covers a testenv batch verdict
`FAULT over-cap` (its own suite cap, VM-side exit 2): `run` prints one `OVER-CAP:` line naming the
unreached suites and exits 124, whatever the remote exit was. A record that cannot be written ends a judged
pass as exit 2 and records the batch's pass incomplete. A lane that is not `round-vm` writes the
same row with `tsd-write pass --repo R --batch B --pass N --where W --cause C [...]`. A queue.forge batch's
judged CI run (`queue verdict`: green, red or harness fault) writes the same row itself, once per run,
where `local`, cause `infra` for a fault or an unverifiable green.

`cert-report [--day D] [--line] [--record]` reads those rows alone and reports, per repo and instance type,
beads landed per hour, first-pass-to-landed p50/p95, passes per landed bead, capacity-wait share, lost
passes by cause and EC2 cost per landed bead (priced by `--prices`), each with its sample size.

### 2.2a `run --attr-spool <dir>` — streaming and attribution reruns (sp-hvtgs)

The batcher attributes a red round **while its corpus runs** (batcher-cut DESIGN.md §4). Two
additions to `run`; streaming (1) runs on every `run`, so a run killed by a wall cap keeps every
verdict already produced — the spool (2) is active only when `--attr-spool <dir>` is given.

1. **Streaming.** While the remote batch runs, every `SPIRA_ROUND_VM_STREAM_SECS` (default 10)
   `run` pulls `round-work/.runtime/spira/batch-results/` and copies each suite's `.out` and then
   its `.result` (flattened out of the batch-key directory) into the results dir, so a
   `.result` there still means complete. The final pull is unchanged.
2. **The spool.** The VM stays leased after the corpus until the batcher is done with it:

| file | writer | content |
|---|---|---|
| `<dir>/req/<job>.req` | batcher (tmp + rename) | `branch=<ref in the tree-dir repo>`, `suites=<csv>`, `build=artifacts\|dev\|round` |
| `<dir>/res/<job>/` | round-vm | the job's `<suite>.result`/`.out`, flattened; for `build=round` also `bins/` (the staged executables) and `batch.meta` |
| `<dir>/res/<job>.done` | round-vm (tmp + rename) | `rc=<the job's testenv exit code, 255 ssh, 2 round-vm's own failure>` |
| `<dir>/corpus.done` | round-vm (tmp + rename) | `rc=<what run would have exited with>` — written after results, tsd, manifest and binaries are in place |
| `<dir>/close` | batcher | present: finish in-flight jobs, release the VM, exit |

A request is served as soon as it appears, concurrently with the corpus and with other jobs:
the job's branch is fetched into the mirror as `refs/heads/attr-<job>`, then on the VM:
- `artifacts`: clone that ref into `~/attr/<job>` (objects shared with `~/round-work`) and run
  the round's own `~/round-work/target/release/testenv --artifacts ~/round-work/target/release
  --suites <csv>` there — no build;
- `dev`: the same clone, `--profile dev` (a debug build of that tree);
- `round`: waits for the corpus; checks the ref out in `~/round-work` itself and runs
  `cargo build -p testenv --bin testenv`, then that `testenv --profile release --suites <csv>` (incremental on
  the corpus's own target), then stages `target/release` into `~/round-bins/` as the corpus does.

Every job runs with `SPIRA_VERDICT_TTL=0` (a rerun is never a cache hit nor a refused repeat)
and `SPIRA_BATCH_RESULTS=~/attr-results/<job>`. After `corpus.done`, `run` keeps serving until
`close` exists and no job is in flight, or `SPIRA_ROUND_VM_ATTR_LINGER` seconds (default 3600)
pass, then releases the VM (G2 unchanged: a signal still releases it). The exit code is the
corpus's, as without the spool.

`--no-corpus` (valid only with `--attr-spool`) leases, places and pushes the tree as usual, skips
the remote corpus batch, writes `corpus.done` with `rc=0` and serves the spool until `close` or the
linger: a separate attribution process gets a VM to answer its probes without paying for a corpus.

### 2.2b `template` — a round template whose test image is built, not loaded (sp-dvfea)

**Why.** A round's VM must hold `localhost/spira-testenv:<tag>` (the tag is the hash of the
Containerfile, the bd pin and deps.toml), or testenv builds the image on the VM before any
suite runs. Measured 2026-09-30 (sp-dp872's proof round): `up:1139` of a 1615 s round — a
cold `podman build` (a Go toolchain, bd compiled from source, a Rust toolchain). Template 108
did carry an image, but a **loaded** one (`podman load`) of an older tag: a loaded image has
no build cache, so when the tag moved — though only 4 of its 23 layers differ, all of them
from `COPY conf.sh`/`deps.toml` onward — the VM rebuilt all 23 from nothing. Shipping the
host's image instead (`podman save | ssh podman load`) was measured and rejected: the host's
disk is the contended resource (100% util, 2 s read waits during a round), and the 2 GB
stream ran past 17 minutes.

**What.** `round-vm template <tree-dir>` makes a new template from the current one
(`PVE_TEMPLATE_VMID`) whose image is **built on the template itself**, so the template keeps
podman's layer cache. A later closure change then rebuilds only the steps it touches — for a
`conf.sh`/`deps.toml`/doctor change, the last few layers, in seconds — and a round whose tag
equals the template's builds nothing. The cargo registry is warmed with the tree's
`Cargo.lock` too.

`round-vm template` **never repoints anything**: it prints the new VMID; switching `PVE_TEMPLATE_VMID` in
`pve.env` is the operator's infrastructure change, and so is destroying the old template.

**`round-vm refresh <tree-dir> --ref <rev>`** is the unattended form, run by
`spira-round-template.timer`. It computes the image tag `<rev>` needs; if `<state>/template.json`
records a template that holds it and `pve.env` names that template, it exits 0 having done
nothing. Otherwise it builds a template as above, then — in this order — writes
`template.json`, repoints `PVE_TEMPLATE_VMID` at the new id, and recycles the warm pool (the
ready VM and any provision in flight were cloned from the old template; leased VMs finish).
`round-vm run` reads `template.json` before acquiring a VM and exits 3 `TEMPLATE-STALE` when
the recorded image is not the tree's; a record for a template `pve.env` no longer names is
ignored. A tree whose image the template does not hold is never built for: `run` offers the host only
when the operator's own store holds the tag (a pin refuses, naming it), otherwise the pass goes
to the pool as an image-missing placement (a round AMI). The VM's `IMAGE-ABSENT` check refuses
any image its store lacks. `round-vm image-check --tree DIR --rev SHA` prints `present` or
`absent <tag>` for the host's store. Every run reports
`setup Ns, suites Ns` and `SETUP-SLOW` past `SPIRA_ROUND_VM_SETUP_ALARM_SECS` (default 180: a
healthy warm round measured 108 s of setup, a cold image build 1314 s).

1. Preflight (exit 2): `<tree-dir>` is a git checkout; `SPIRA_ROUND_VM_HOST_PUBKEY` and
   `SPIRA_ROUND_VM_HOST_KEY` are readable; `SPIRA_ROUND_VM_CACHE_HOME` is set (sp-xjnzl-2:
   the template it builds must agree with every round cloned from it on where `CARGO_HOME`
   lives, or §2.2's own preflight refuses every round the moment it is run the way
   production actually runs it — with no ambient `CARGO_HOME` to fall back to at all).
2. VMID: always the hypervisor's `/cluster/nextid`; the caller never chooses one (per Ryan 2026-10-04, sp-bb0l2).
3. **Linked** clone of `PVE_TEMPLATE_VMID` to it, named `round-template-<commit12>` — the
   same clone a round VM gets, so the old template's base disk stays referenced and cannot
   be destroyed while the new one exists. A full clone was tried first and abandoned: it
   copies the whole 250 GB disk (24% after 9 minutes) on the storage the Spira host's own
   disk shares, and the host's load went to 57 with its API calls timing out; the aborted
   clone also left a `lock: clone` placeholder that only root@pam can remove. It is never named
   `round-<vmid>`, so no `acquire`, `release` or reap can destroy it (G4).
4. Start, wait for the address, deliver the key (the same code as provision, §2.4), wait for
   ssh.
5. Stream `git archive <commit>` of the tree to `/root/template-work` on the VM, then run
   `TEMPLATE_SCRIPT` there: `cargo run -q --locked --release -p testenv -- container image`
   (the tree's own driver — the VM has the tree and cargo but no release, sp-s0e1k; builds
   with podman's default `--layers`, keeping the cache), `podman rmi` every other `localhost/spira-testenv:*` tag, `podman image
   prune` the untagged images and the build cache (the tagged image keeps its own layers; an untagged build stage is
   rebuilt when the closure next changes), `cargo
   fetch --locked`, then delete the work tree and `/root/.ssh/authorized_keys`. The script
   prints `image=<ref>`; a missing line is a failure.
6. Graceful shutdown (the guest flushes its image store), verify stopped, convert to a
   template, verify `template: 1` in its config.
7. Any failure from step 3 on destroys the VM — fenced on the exact name this run gave it —
   and reports the reason; a VM that will not die is named on stderr for the operator.

**Operator procedure** (infrastructure — an agent builds and proves, the operator switches):
1. `round-vm template <a checkout of local/main>` (the hypervisor assigns the VMID);
   stdout is `<vmid> <image-ref>`. About 17 minutes, a cold build with its heartbeat.
2. Prove it without touching production: `SPIRA_PVE_ENV=<a copy of pve.env naming the new
   VMID> SPIRA_ROUND_VM_STATE_DIR=<scratch> SPIRA_ROUND_VM_MIRROR_PORT=<a free port> round-vm
   run <tree> --suites test-batcher.sh`; the round's `phases:` line must show `up:` in seconds
   and the stderr `template image: ... present`. Release the scratch pool's ready VM after.
3. Switch: set `PVE_TEMPLATE_VMID=<vmid>` in `pve.env` (G7: the next acquire reads it; the
   ready VM already cloned from the old template is used once more).
4. The old template stays while the new one's linked base references it; destroying it is
   the operator's call and `qm destroy` refuses while a linked clone depends on it.

**How the operator knows to run it.** `REMOTE_SCRIPT` checks, before testenv starts, whether
the VM already holds the round's tag (`testenv container tag`, from the staged release), and says so on the round's stderr either way:
`round-vm: template image: <ref> present` or `... absent — this round builds it; refresh
the template with round-vm template`.

### 2.6 Spill to EC2

A pass runs on EC2 instead of the local pool when `SPIRA_ROUND_VM_SPILL=ec2` and either the
pass has waited `SPIRA_ROUND_VM_SPILL_WAIT_SECS` (30) without a local lease, or this box's
the host's io `full` pressure, as the kernel's `avg300` (five-minute average), is above `SPIRA_ROUND_VM_SPILL_IO_FULL_5M_TM90` (50). An unreadable
pressure never spills; under `ec2` a spill that fails falls back to local for that acquire. The lease event
records the provider and the reason (`spilled to ec2: ...`, `provider: proxmox`), and the manifest
carries `provider`. A spilled pass is not the pool of one (G1): it is recorded in `spilled` before
its instance exists and leased on success, so G2 holds. It starts no local background provision.

`SPIRA_ROUND_VM_SPILL=ec2-always` skips the rule: every pass leases on EC2 first, whatever the pool
or the pressure reading; a failed EC2 acquire is the pass's error naming the AWS reason, never a local lease. SSM key delivery retries `InvalidInstanceId` (instance not yet registered) for a bounded number of tries.

`SPIRA_ROUND_VM_SPILL=ec2-only` is `ec2-always` that also refuses to start without a working provider: a failed EC2 acquire (or a provider
that cannot start) is the pass's error, never a local lease. `round-vm ec2-probe` acquires one
instance through the production launch path, waits for SSM to run `true` on it, terminates it and
confirms it gone; `--dry-run` issues the same RunInstances under `--dry-run` and passes only on
`DryRunOperation`. Either exits non-zero naming the failing step and the AWS error.

Keys (round-vm's own, read from the environment): `SPIRA_ROUND_VM_EC2_PROFILE`, `_REGION`, `_AMI`,
`_INSTANCE_TYPE` (c7i.8xlarge, spot first, on-demand fallback; `_MARKET=on-demand` skips spot), `_SUBNET`, `_SECURITY_GROUP`, `_INSTANCE_PROFILE` (SSM),
`_TAILSCALE_KEY_FILE`, `_HOST_ADDR` (this host's tailnet address, handed to the instance as the
mirror and cache address), `_RUN_DEADLINE` (7200 s), `_BOOT_TRIES`. The provider refuses to
start naming what is missing; the pool then stays local and says so.

`_AMI=auto` launches the newest image tagged `spill:owner=round` whose `recipe-sha` tag equals
`round-vm recipe-sha` (the hash of the template script, the AMI guest setup, the toolchain pin and
the test Containerfile), and refuses when none does, naming the newest image's tag.
`round-vm recipe-sha --tree <dir>` hashes a source tree's recipe and `round-vm ami-for <sha>` names
the newest image built from one: a round whose head changes the recipe dispatches the build on a
`spira-round-candidate/*` branch and launches that image by id. The tree carries no workflow that
builds the image, so the forge refuses that dispatch and the round is left unjudged.

### 2.6a Rounds on the host

A harness round is offered to this host first (`SPIRA_ROUND_VM_HOST`, default `on`; `off` restores the VM-first behaviour). It runs here, as the same round script a VM runs, under a home of its own (`$SPIRA_RUN/host-round`) so the build target stays warm, in the same testenv container; the mirror, results pull and attribution spool are the VM's, over a local `Remote` instead of ssh. The pass's script runs as its own process group, recorded in the home; a pass that ends, is cancelled, or is signalled kills the group, the group of every descendant (the launcher detaches its runner into its own session) and a foreign entry's container (a signalled one then copies the pass's results, phase stamps and launcher log into the results folder, as for a VM), and the next pass kills any group an earlier round-vm left, so two passes never share the home's checkout, target and results.

The host takes every round offered to it: no pressure reading, readable or not, moves one. A busy host slot (a kernel lock in the state dir, freed when its holder dies) is waited for, as by `--place host`: the pass's progress detail reads `waiting for the host round slot held by <holder> (<n>s of <cap>s)`, rewritten each second, so the wait beats and is not read as a stalled phase. A slot still held at the run's cap, or one that cannot be read, refuses the pass (exit 2, no VM leased), naming the holder and the seconds waited. Host io `full` and cpu `some` pressure (the kernel's `avg300`) are recorded in `runner.place`, whose `why` says the slot was free, or free after `<n>s` of waiting. Attribution legs ride the round's own place. The pass row records `where=host`, with boot/build/suites seconds, so the rounds dashboard compares host and VM rounds.

A foreign repo's CI round is offered on the same terms (the harness image check is not applied: it runs its declared `ci_image`, which its script pulls from the operator's container store). It runs under its own home (`$SPIRA_RUN/host-round-foreign`), because its script removes `~/round-work`, which in the harness's home holds the warm build target. Its entry builds in `$SPIRA_RUN/foreign-cache/<repo>`, the cache testenv's gate uses (`spira_config::foreign_cache`: same layout, container paths and lock). The round writes that target directly, so it holds the cache's lock exclusive for the whole entry; it waits for running gates within its wall and does not run the entry if they never let go. While it waits it holds the cache's intent lock, so it goes ahead of every gate that arrives after it starts waiting. Such a gate, like one that starts during the entry, waits outside its cap: the wait is uncharged, bounded by a time as long as the cap, and ends `FAULT reason=cache-wait`, naming the holder, if it reaches that bound. So the target a gate reads also holds what a red or stopped round compiled. The round applies no size cutoff of its own: testenv's next publish does. The foreign home holds only the last checkout, which the next foreign pass removes. Without `--round-repo` there is no cache to name, so the round spills (a pinned one is refused). A foreign round on a VM is sent no cache home and builds as before. `runner.place` names the spill's reason, or that the host is off.

The home is bounded: after a host round it holds the last round's unit-test build, the release, debug and prebuilt outputs, and the staged release, under 10 GB. Two things enforce it, both run with the slot held. After the unit-test build succeeds the round script re-lists the build (`unit_cargo --message-format=json`) and deletes from `target/unittest/deps` every file whose hash is neither named by a `compiler-artifact` nor that of a file hard-linked to a named one (`prune_superseded_unit`; cargo never removes a superseded artifact itself). Cargo names a plain binary only by its uplifted path, which has no hash, so the hard link is what keeps its `deps/<name>-<hash>.d`. `testkit::bin_exe` judges a binary's age by that file, and cargo rewrites it only on a relink, so before the build the script removes any executable in `deps` that has none (`drop_unit_binaries_without_dep_info`). A failed or empty listing deletes nothing and never changes the verdict. And `host::reclaim` removes `round-scratch`, `attr`, `attr-results` and `attr-target` before the round starts, which covers a killed round, and again when it ends, results pulled and attribution over; a VM round never touches them. Compilation stays cached by sccache, so a cold scratch costs link time, not compile time. The warm `round-work/target`, `round-resume` and `round-releases` are kept.

### 2.3 Guarantees

- **G1 Pool of one.** At most one ready VM and at most one provision in flight, ever.
  This is a property of the state type (`Option`, not a list), not a check.
- **G2 No leak.** Every VM round-vm clones is, at every moment, recorded in exactly one
  place in the pool state: the provision in flight, `ready`, a lease, or `doomed`. Every
  failure path after the clone destroys it. A VM whose owning process died (a killed `run`,
  a killed background provision) is destroyed by the next `acquire`. A `run` interrupted by
  SIGTERM, SIGINT or SIGHUP destroys its leased VM before exiting, after pulling the VM's
  results, phase stamps and launcher log (`vm-batch.out`/`.err`); the log and stamps are kept as
  each arrives, without waiting for the results.
- **G3 Destroy is verified.** Destroy = stop, delete (purge), then poll until the VMID is
  absent from the node's VM list. A VM that is still listed is an error and stays in
  `doomed`, retried on every `acquire`.
- **G4 Destroy is fenced.** round-vm only ever destroys a VM named `round-<vmid>`. A
  handle naming anything else (the template, another client's VM that won a `nextid`
  race) is refused and never touched. The one other name it destroys is the
  `round-template-<commit12>` a `template` run gave its own half-built clone (§2.2b), and
  only from inside that run.
- **G5 No local mode.** No path runs the batch anywhere but the VM.
- **G6 One alarm per outage.** The first failure of an outage mails the operator
  (`$SPIRA_HOME/mail send <mailbox> --kind alert`, mailbox `SPIRA_ROUND_VM_MAIL_MAILBOX`,
  default `operator`). Later failures are silent until an acquire succeeds, which ends the
  outage.
- **G7 Nothing cached.** Config and `pve.env` are re-read on every attempt. A fixed
  `pve.env` is picked up by the next retry, never shadowed by the failure it caused.
- **G8 Binaries by tree sha.** Nothing is installed whose tree sha differs from the round
  head's own.

### 2.4 Key delivery (the live bugs)

The host's public key goes into the ssh user's `authorized_keys` through the qemu guest
agent, at an **absolute path**: `/root/.ssh/authorized_keys` for `root`, otherwise
`/home/<user>/.ssh/authorized_keys`. The steps are `guest-exec mkdir -p -m 700 <home>/.ssh`,
then `agent/file-write`, then `guest-exec chmod 600` (and `chown -R` for a non-root user).
The agent's working directory is not the user's home, so a relative path lands somewhere
sshd never reads (live bug 1).

`agent/file-write` takes `file` and `content`. Its `encode` flag defaults to true, which
means the API base64-encodes the content itself, so the content is sent **raw** and
neither `encode` nor `encoding` is sent (`encoding=base64` is an unknown parameter:
HTTP 400, live bug 2). `agent/exec` takes repeated `command` values and nothing else:
`capture-output` is an unknown property on this Proxmox.

### 2.5 Files

| path | owner | purpose |
|---|---|---|
| `<state>/pool.json` | round-vm | pool state (3.2), rewritten atomically (tmp + rename) under the lock |
| `<state>/lock` | round-vm | `flock` guarding every read-modify-write of `pool.json` |
| `<state>/provisioning.out` | round-vm | stdout/stderr of the background provision |
| `<state>/mirror.git` | round-vm | bare mirror the VM clones from |
| `<state>/git-daemon.pid` | git daemon | the mirror daemon's pid |
| `<state>/manifests/<tree-sha>.json` | round-vm | round result (3.4) |
| `<state>/.pulled-*.<pid>` | round-vm | scratch, removed after use |
| `$SPIRA_RUN/tsd/<family>.jsonl` | shared | VM rows appended, deduped by line under `<file>.lock` |
| `~/.config/spira/pve.env` (or `SPIRA_PVE_ENV`) | operator | Proxmox credentials (3.1), read only |
| `spira.toml` (`spira_config::discover`) | operator | `[spira] round_vm_*` keys, read only |

`<state>` is `SPIRA_ROUND_VM_STATE_DIR`, default `$SPIRA_RUN/round-vm`.

## 3. Schema

### 3.1 Configuration

Every key is looked up in the environment first, then in `spira.toml`'s `[spira]` table
through the `spira-config` crate (never parsed by hand), then defaulted.

```rust
pub struct Config {
    pub state_dir: PathBuf,          // SPIRA_ROUND_VM_STATE_DIR   / round_vm_state_dir  / $SPIRA_RUN/round-vm
    pub run_dir: PathBuf,            // SPIRA_RUN                  / run                 / required
    pub spira_home: Option<PathBuf>, // SPIRA_HOME (where mail lives)
    pub pve_env_path: PathBuf,       // SPIRA_PVE_ENV              / pve_env             / $XDG_CONFIG_HOME/spira/pve.env
    pub ssh_user: String,            // SPIRA_ROUND_VM_SSH_USER    / round_vm_ssh_user   / root
    pub ssh_port: u16,               // SPIRA_ROUND_VM_SSH_PORT    / round_vm_ssh_port   / 22
    pub host_key: PathBuf,           // SPIRA_ROUND_VM_HOST_KEY    / round_vm_host_key   / <state>/host_key
    pub host_pubkey: PathBuf,        // SPIRA_ROUND_VM_HOST_PUBKEY / round_vm_host_pubkey/ <host_key>.pub
    pub host_addr: Option<String>,   // SPIRA_ROUND_VM_HOST_ADDR   / round_vm_host_addr
    pub vcpus: u32,                  // SPIRA_ROUND_VM_VCPUS       / round_vm_vcpus      / 16
    pub maxpar: u32,                 // SPIRA_ROUND_VM_MAXPAR      / round_vm_maxpar     / empty = vcpus
    pub retry_interval: Duration,    // SPIRA_ROUND_VM_RETRY_INTERVAL / round_vm_retry_interval / 60 s
    pub max_retries: u32,            // SPIRA_ROUND_VM_MAX_RETRIES / round_vm_max_retries/ 0 = forever
    pub acquire_deadline: Duration,  // SPIRA_ROUND_VM_ACQUIRE_DEADLINE secs / 3600; 0 = forever (env only)
    pub mirror_port: u16,            // SPIRA_ROUND_VM_MIRROR_PORT / round_vm_mirror_port/ 9430
    pub mailbox: String,             // SPIRA_ROUND_VM_MAIL_MAILBOX / operator
    pub net_iface: String,           // SPIRA_ROUND_VM_NET_IFACE   / ens18
    pub boot_tries: u32,             // SPIRA_ROUND_VM_BOOT_TRIES  / 60
    pub boot_poll: Duration,         // SPIRA_ROUND_VM_BOOT_POLL   / 2 s
    pub ssh_tries: u32,              // SPIRA_ROUND_VM_SSH_TRIES   / 30 (x boot_poll)
    pub wait_poll: Duration,         // how often acquire re-checks a provision in flight: 1 s
}

/// ~/.config/spira/pve.env — shell KEY=value lines; the file wins over the environment.
pub struct PveEnv {
    pub api_host: String,       // PVE_API_HOST, default localhost
    pub api_port: u16,          // PVE_API_PORT, default 8006
    pub node: String,           // PVE_NODE, required
    pub token_id: String,       // PVE_TOKEN_ID, required
    pub token_secret: String,   // PVE_TOKEN_SECRET, required
    pub cacert: PathBuf,        // PVE_CACERT, default /etc/pve/pve-root-ca.pem, must exist
    pub template_vmid: String,  // PVE_TEMPLATE_VMID, required
    pub pool: Option<String>,   // PVE_RUNNER_POOL
}
```

### 3.2 Pool state (`<state>/pool.json`)

```rust
#[derive(Serialize, Deserialize, Default)]
pub struct PoolState {
    pub ready: Option<Vm>,                 // G1: at most one
    pub provisioning: Option<Provisioning>,// G1: at most one
    pub leases: Vec<Lease>,                // VMs handed out and not yet released
    pub doomed: Vec<String>,               // handles whose verified destroy has not yet succeeded
    pub outage: Option<Outage>,            // G6: set by the first failure, cleared by success
}
pub struct Vm { pub handle: String, pub addr: String }
pub struct Provisioning { pub owner: ProcId, pub vmid: Option<String>, pub since: u64 }
pub struct Lease { pub vm: Vm, pub owner: Option<ProcId>, pub since: u64 } // None: handed to an external caller by `acquire`
pub struct Outage { pub reason: String, pub since: u64 }
/// A process identity that survives pid reuse: pid plus its start time from /proc/<pid>/stat.
pub struct ProcId { pub pid: u32, pub start: u64 }
```

#### Pool events

Each VM moves provisioning → ready → leased → released / doomed → destroyed (`machine.rs`);
a provision that fails after its clone goes provisioning → doomed or destroyed. Every move is
a `PoolEvent{vm, to, reason, at}` in `PoolState.events`, bounded by dropping destroyed VMs'
history first. A move the table does not allow is refused, naming the VM's state, and writes
nothing. A pool file from before events existed is given an `adopted` history on first read.
`status --json` reads the events back; no operator-facing tool reads the files (lint rule
`pool-state-readers`). Moving the events into the lifecycle store waits on the write-path
measurement (item 9 of the state-machines design); the table and the reader are what move.

### 3.3 Provider seam

```rust
pub trait Provider {
    fn next_id(&self) -> Result<String, String>;
    fn clone_to(&self, vmid: &str, name: &str) -> Result<(), String>;
    fn start(&self, vmid: &str) -> Result<(), String>;
    fn guest_addr(&self, vmid: &str, iface: &str) -> Result<Option<String>, String>;
    fn guest_exec(&self, vmid: &str, argv: &[&str]) -> Result<i32, String>;
    fn guest_file_write(&self, vmid: &str, path: &str, content: &str) -> Result<(), String>;
    fn alive(&self, vmid: &str) -> Result<bool, String>;
    fn stop(&self, vmid: &str) -> Result<(), String>;
    fn destroy(&self, vmid: &str) -> Result<(), String>;
    fn name_of(&self, vmid: &str) -> Result<Option<String>, String>; // None: the VMID is gone
    // `template` (§2.2b) only:
    fn shutdown(&self, vmid: &str) -> Result<(), String>;                // graceful, task-waited
    fn make_template(&self, vmid: &str) -> Result<(), String>;           // POST .../template
    fn is_template(&self, vmid: &str) -> Result<bool, String>;           // GET .../config: template == 1
}
```

Provision, key delivery and verified destroy are written once on top of this seam, so the
guarantees hold for every provider. The Proxmox provider speaks the HTTP API through a
`Transport` (`method, path, form -> data`), with TLS verified against `PVE_CACERT` and no
insecure fallback. Responses it reads, each wrapped in `{"data": ...}`:

| call | `data` |
|---|---|
| `GET /cluster/nextid` | `"123"` |
| `POST .../qemu/<t>/clone`, `.../status/start`, `.../status/stop`, `DELETE .../qemu/<id>` | a task UPID string |
| `GET /nodes/<n>/tasks/<upid>/status` | `{"status": "running"\|"stopped", "exitstatus": "OK"\|...}` |
| `GET .../qemu/<id>/status/current` | `{"status": "running"\|"stopped"}` |
| `GET /nodes/<n>/qemu` | `[{"vmid": 123, "name": "round-123", ...}]` |
| `GET .../agent/network-get-interfaces` | `{"result": [{"name": "ens18", "ip-addresses": [{"ip-address-type": "ipv4", "ip-address": "..."}]}]}` |
| `POST .../agent/exec` | `{"pid": 42}` |
| `GET .../agent/exec-status?pid=42` | `{"exited": 1\|true, "exitcode": 0}` |
| `POST .../agent/file-write` | `null` |
| `POST .../status/shutdown`, `POST .../template` | a task UPID string (or `null`) |
| `GET .../qemu/<id>/config` | `{"template": 1, ...}` (absent when not a template) |

### 3.5 EC2 provider

`ec2.rs` implements the seam over an `Ec2Api` (the `aws` CLI under a named profile in
production, an in-memory account in tests). A handle is `ec2-...`; `route.rs` sends every call
for such a handle to it and everything else to the local provider, so provision, key delivery
and verified destroy are the same code for both. Every instance carries tag `spira-round-vm=<handle>`
and `Name=round-<handle>`; instances are found only through the tag, so an untagged instance
cannot be addressed (G4), and `destroy` refuses a tagged instance whose name is not ours. The
instance joins the tailnet from user-data (ephemeral, `tag:round-vm`); its address is the online
tailnet peer of that name. Keys and commands go through SSM, which also diagnoses an instance that
never reached the tailnet before it is destroyed. The leak reaper (`Provider::stale`, run at the start of
every acquire) destroys any tagged instance older than the run deadline.

### 3.4 Round result (`<state>/manifests/<tree-sha>.json`)

```rust
pub struct Manifest {
    pub tree_sha: String,
    pub tree_sha_found: Option<String>, // batch.meta `tree=` the VM's testenv reported
    pub commit_sha: String,
    pub vm: String,
    pub acquire: AcquireMode,           // "warm" | "cold"
    pub vcpus: u32,
    pub maxpar: u32,
    pub batch_wall_secs: u64,
    pub build_wall_secs: Option<u64>,   // runner.meta build_wall_s, present only when --with-bins built
    pub suite_wall_secs_sum: u64,       // sum of the third field of every <suite>.result
}
```

`<suite>.result` is testenv-batch.sh's line `<status> <epoch> <secs> <fp> <mode> <producer> <rc>`;
`runner.meta` is `key=value` lines. A tsd row is any JSON object; round-vm adds `ran_on`
(the VM handle), `vcpus` and `maxpar`.

## 4. Test strategy

Rust unit tests only, each well under a second, against a fake provider, a fake Proxmox
transport, a fake remote and a fake alarm. They are derived from section 2: every
guarantee G1-G8 and every live bug in 2.4 has a test named for it. Nothing in the test
suite reaches a real hypervisor, ssh or rsync.

## One record per test (`test.result`)

The VM script leaves `unit-timings` and `integration-timings` (each tier's seconds, its `load1`
as the tier ended, and nextest's per-test lines), `workspace-metadata.json` and
`workspace-trees`. At the pass's record the host sends one `test.result` per line to
`SPIRA_OTEL_COLLECTOR_ENDPOINT` (empty sends nothing), `source=round`, with the batch, its
members, `runner=<place>:<instance type>` and the crate's `input_hash`. `tree` is
`batch.meta`'s; a pass red before any suite wrote none, and names the tree the host sent.
The host also sends one `tier=suite` record per case of the `results.jsonl` in the pulled
results leaf, which testenv writes on a green run and gate-diag on a red one. Its `tree` and
`input_hash` are both the round's tree, and its `load1` the unit tier's. The round script sends
no suite record: it marks each of its `testenv` runs with `SPIRA_ROUND_BATCH_ID`, which
silences gate-diag's.
A file this pass did not write sends nothing for its tier and says so on stderr. The push is
bounded and changes neither the pass's record nor its exit code.
