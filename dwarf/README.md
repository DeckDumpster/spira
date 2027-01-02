# dwarf

`dwarf` is the runner for one worker session. A **dwarf** is a process that claims one **bead** (a work
item), prepares a git worktree for it, renders a brief from a **rune** (the persona: a key file plus a prompt
template), runs one model session against that brief, and then accounts for how the session ended. It exists
so that everything around the model session (which bead, which branch, which environment, which hooks, and
whether the attempt counts against the bead) is decided by a program and never by the session itself. The
scheduler's call task starts it as a transient systemd unit; it calls `spira-claim` for ranking, `spira-lc`
for the lifecycle row and the bead's content, git for the worktree, and the agent program named by
`SPIRA_AGENT` for the session. The crate is also a library that `sentinel`, `census`,
`cockpit-collect` and `spira-runtime` link for the capacity pause and the saga readers.

## Interface

One program, `dwarf`. `--home <dir>` may precede any rune-taking form and names the harness's `spira/`
directory; without it the directory is `SPIRA_HOME`, else `<release>/spira`.

| Invocation | What it does |
|---|---|
| `dwarf <rune>` | Claim mode: decline or claim one ready bead of the rune's lane and work it. |
| `dwarf <rune> --dry-run` | Print up to ten candidate ids from the rune's ready set; claim nothing. |
| `dwarf direct <rune> <bead> --by <who> --reason <why>` | Start a dwarf on one named bead, past the pool caps and the world's state. |
| `dwarf <rune> --directed <bead> --by … --reason … [--replaced <dwarf>]` | The form `direct` launches inside the unit; not typed by hand. |
| `dwarf --escape <rune> [--dry-run]` | Start a dwarf of a rune directly, skipping the pool and lane arithmetic of the call planner. |
| `dwarf stop <bead> [--why <text>]` | Ask the live dwarf on a bead to stop at its next heartbeat. Exit 0 requested, 1 refused, 2 usage. |
| `dwarf transcript --bead <id> [--last <n> \| --all]` | Print the item's session, read from its saga: the last 20 moments of the current attempt, the last `n`, or every attempt. Credentials print as `***`; nothing is changed. Exit 0 printed, 1 unreadable, 2 usage. |
| `dwarf capacity <verb>` | Read or write the account capacity pause: `paused`, `pause-set`, `pause-until`, `pause-why`, `reset-at`, `log-fingerprint`, `withdrawn-fp`, `withdrawn-mark`. |
| `dwarf fast-tier <repo> <work> <branch> <base>` | Run the pre-handoff checks on a checkout; a `spira/<id>` branch names the item. Exit 0 green, 1 red, 2 usage, 3 a tool failure that judges nothing. |
| `dwarf search-fence [--run <dir> --worktree <dir>] [--call]` | A fence (below): recursive searches of the run directory, and the store binaries. |
| `dwarf tools-fence --allow <rules> --deny <rules> [--worktree <dir>] [--call]` | A fence (below): an enforced rune's `RUNE_TOOLS` and `RUNE_DENIED_TOOLS`. A command runs when every part of it is allowed, or writes nothing, and none is denied; a change to a file needs an `Edit(..)` rule. |
| `dwarf script-holders` | Reads scripts on stdin, one a line, and prints `<pids><TAB><script>` for each that a live process is executing. `script-running-guard.sh` asks it. |
| `dwarf bash-stdin` | PreToolUse hook for shell calls: prints the command of a heredoc-bearing call wrapped in `{ …; } </dev/null` (inherited stdin at end of file, no `exec`), or nothing; nothing in a `dontAsk` session, whose allow list would refuse the wrapped command. Always exits 0. |
| `dwarf box-drill [--repo <name>] [--sign-in <tool>:<dir> \| --stand-in] [--test "<args>"]` | Run every `work` command a builder needs in the box (below, "The box drill"). Exit 0 all ran and nothing left, 1 otherwise, 2 it could not be set up. |
| `dwarf dwarf-named <pidfile>` | Print the name of the dwarf that owns an identity file, or `?`. |

Rune keys read from `<home>/runes/<rune>.rune` (see `conf.rs`, `Rune::from_vars`):

| Key | Meaning | Default |
|---|---|---|
| `RUNE_LABELS`, `RUNE_EXCLUDE_LABELS` | The label predicate that selects the rune's lane. | empty (refused) |
| `RUNE_SINGLE_FLIGHT` | At most one live dwarf of this rune. | off |
| `RUNE_ELASTIC` | Scales up to `SPIRA_MAX_DWARVES`. | off |
| `RUNE_LEASE_MINUTES`, `RUNE_HEARTBEAT_SECONDS` | Claim lease length and renewal period. | 10, 30 |
| `RUNE_TIMEOUT_SECONDS` | Wall-clock cap on the session; exit code 124 when reached. | none |
| `RUNE_MEMORY_PREFIXES`, `RUNE_STATUTE_CORE` | Which statutes are rendered into the system prompt. | `law-`, `SPIRA_STATUTE_CORE` |
| `RUNE_TOOLS` | The agent's allowed tools. `{{SCRATCH}}` is the session's scratch directory, in this list and in the rune's prompt; a file write is admitted by an `Edit(..)` rule only. | `Bash,Read,Edit,Write,Glob,Grep` |
| `RUNE_PROJECT_INSTRUCTIONS` | `none` limits the agent's settings sources to the user's. | repository instructions load |
| `RUNE_SYSTEM_PROMPT` | `replace` or `append` the agent's own system prompt. | `append` |
| `RUNE_STATIC_PROMPT` | Use the fixed-substitution brief (three tokens, named facts). | off |
| `RUNE_NOTES_WITHHELD` | The session is not shown its item's notes. The value is the text `bead.sh amend` prints as what reaches that session instead. | notes shown |
| `RUNE_BUILDS` | Lease an owned build directory for the session. With `RUNE_REACTIVE`, the per-repository folder ceiling does not refuse it. | off |
| `RUNE_ENV` | Comma-separated variables the model's environment carries, from the dwarf's resolved config. Only `SPIRA_RUN` is declarable; an unresolved one refuses the start. | none |
| `RUNE_PERMISSIONS` | `enforced` runs the agent with `--permission-mode dontAsk`: a call that writes or acts and `RUNE_TOOLS` does not allow is refused (the agent runs some read-only commands unasked unless `RUNE_DENIED_TOOLS` names them), and files outside the worktree can be read. Otherwise `--dangerously-skip-permissions`, under which `RUNE_TOOLS` refuses nothing. | unenforced |
| `RUNE_DENIED_TOOLS` | Comma-separated rules refused whatever allows them, when enforced. | none |
| `RUNE_BINS` | Comma-separated binaries this rune's model has on PATH beside `model-bin/`, linked into `<run>/<bead>.bin/` from the release `bin/`, else the pinned spira-env. One neither holds refuses the start. | none |
| `RUNE_REQUIRES_BUILD_SPEC` | Refuse a claimed bead whose text has no `## Build` section. | off |
| `RUNE_HABITS` | Register the `habits` hooks. | off |
| `RUNE_WORKING_EXITS` | Must be declared; names the ways a session may leave WORKING. | required |

The session's model is not a rune key at launch: it is `persona.<rune>.model` in the config document
`SPIRA_TOML` names, or `persona.<rune>.escalation_model` when the bead's rejection history calls for it.

A persona with `persona.<rune>.launch_policy` (profile name to weight) runs each bead on one `[launch_profile.<name>]`
(`executor`, `agent`, `model`). The first claim of a bead assigns it a profile, picked from the bead id and the policy's
content, and records it on the lifecycle row with the claim; every later claim runs the recorded agent and model, on the
executor the recorded name resolves to now. A profile's capacity pause is kept per its own agent and sign-in, so a paused
profile passes over only its own beads, which stay READY. A twice-rejected bead's model is the persona's
`escalation_model` on its profile's agent.

Config keys read include `SPIRA_RUN`, `SPIRA_MAIL`, `SPIRA_WIKI`, `SPIRA_REPO_MAP`, `SPIRA_SCOPE_LABEL`,
`SPIRA_MAX_DWARVES`, `SPIRA_CLAIM_RETRIES`, `SPIRA_CLAIM_RETRY_DELAY_S`, `SPIRA_WORLD_STOP_LABEL`,
`SPIRA_THRASH_MINUTES`, `SPIRA_THRASH_STREAK_CAP`, `SPIRA_VERDICT_WINDOW`, `SPIRA_RAPID_RECUR_THRESHOLD`,
`SPIRA_BRIEF_NOTES_MAX_CHARS`, `SPIRA_BRIEF_KEEP_RECURRENCES`, `SPIRA_RUNES_OVERLAY`, `SPIRA_STATUTE_CORE`,
`SPIRA_STATUTE_CORE_LOCAL`, `SPIRA_MEMORIES_CACHE`, `SPIRA_MEMORIES_CACHE_AGE`, `SPIRA_TESTDB_LIB`,
`SPIRA_SESSION_LINGER_SECS`, `SPIRA_CAPACITY_PROBE_WINDOW`, `SPIRA_CAPACITY_PROBE_INTERVAL`,
`SPIRA_CAPACITY_PROBE_TIMEOUT`, `SPIRA_CAPACITY_PROBE_MODEL`, `SPIRA_PILGRIM_MCP_SERVERS`, `SPIRA_PROD`, the
call jitter key and the build-directory keys owned by `spira-config`. Environment-only overrides:
`SPIRA_WORLD_STOP_SKIP`, `SPIRA_ALLOW_PROD_DIRTY`, `SPIRA_CLOSE_REASON_OVERRIDE`, `SPIRA_DWARF_OVERRIDE`,
`SPIRA_CALL` (the launcher program, default `systemd-run`), `DWARF_OWN_UNIT`, `SPIRA_MEMORIES_CMD`,
`SPIRA_BDJSON_FIXTURE`, and the four `SPIRA_CAPACITY_*` file and backoff overrides.

Library entry points other crates use: `capacity::pause_state` and `capacity::check_and_probe`,
`trace` (saga readers), `naming::dwarf_named` and `fast_tier`.

Topics published (retained, through the broker): `session/<bead>/state` and
`session/<bead>/age/<15m|30m|60m>`. It subscribes to nothing.

## State it owns

| Path or record | Format |
|---|---|
| `<run>/dwarf-ledger.log` | Append-only, one line per event: `<UTC time> born <rune> <pid>`, `awake <rune> <what>`, `done <rune> <bead> rc=<n> status=<word> <session fields>`. A session field the saga does not give is `?`, never 0. |
| `<run>/dwarf-<rune>-<bead>.pid`, `.session`, `.name`, and its lease file | Identity of a live dwarf: pid, session (`<name>@<pid>.<starttime>`), dwarf name, lease expiry. |
| `<run>/dwarf/<bead>.lease` | The heartbeat's current lease deadline as an epoch; removed at teardown. |
| `<run>/<bead>.saga` | The session: one entry per line, appended while it runs, each attempt headed by a mark line. Everything that reads a session reads this. A line of another saga version, or one that cannot be read, is refused naming the file and line. |
| `<run>/<bead>.log` | The tool's raw output, each attempt headed by the same mark line; kept as evidence. |
| `<run>/<bead>.system.md`, `<run>/<bead>.task.md` | The rendered brief: system prompt and first message. |
| `<run>/scratch/<bead>/` | An enforced session's scratch, outside every worktree: the files `work` reads a body from. Emptied at session start, removed at its end. |
| `<run>/worktree/<bead>/` | The bead's git worktree on branch `spira/<bead>`. |
| `<run>/dwarf/<bead>.stop` | A stop request: one line of reason. |
| `<run>/capacity-pause`, `capacity-probe-last`, `capacity-withdrawn` | The account capacity pause, the last probe time, and the ledger of refusals already repaid. |
| `<run>/capacity-pause.d/<rune>@<key>`, `capacity-probe-last.d/<rune>@<key>` | The same for a rune that lists its own Claude Code sign-ins (`sign_ins`), one file per (rune, directory); `<key>` is the directory path with `/` as `%`. The pause's second line names that directory, and a pause naming another is ignored and removed. A rune is paused only when every directory it lists is. A rune that names its own `agent` and no directory keeps `<rune>@agent:<program>` instead, so one program's limit pauses only the runes that run it. |
| `<run>/box/<bead>/` | A boxed session's scratch: its root filesystem, sockets and private git directory. Removed when the session ends; kept, with a line in the trace, only if its commits could not be brought over, until the item's next box empties it. |
| Containers labelled `spira.box=<bead>` | A boxed session's container: removed when the session ends, and any left over is removed before the item's next box starts. |
| `<mail>/dwarf-<bead>/{new,cur,tmp}` | The dwarf's mailbox, open while its session runs. |
| `<gitdir>/spira-dirty-before` | Files dirty in the worktree before the session, one per line. |
| Lifecycle facts `session` and `checkpointed` | `session` is `<uuid> <rune> <persona hash> <worktree>`; `checkpointed` is an epoch. |
| The memories cache (`SPIRA_MEMORIES_CACHE`) | The statute list as JSON, reused for `SPIRA_MEMORIES_CACHE_AGE` seconds. |

## How it works

**Start.** `main` locates the home directory and the rune file, and refuses a rune that declares a `RUNE_*`
key no source file consumes or that omits `RUNE_WORKING_EXITS` (`rune_keys.rs`). It sources `lib.sh` and
the rune once through the bash seam (`seam.rs`: a fixed `bash -c` script that takes every datum on stdin and
calls only allow-listed functions), then merges the fully resolved config in-process. The seam's input is
NUL-framed on stdin (the library path, the rune file, the rune name, the function, its arguments), so no
bead text ever travels in an argv; a function off the allow-list exits 97. The run refuses to start if the
rune's label predicate is empty or does not include the scope label.

**Ledger.** The ledger is trimmed to its last 5,000 lines once it passes 20,000, and then `born` is written,
before any check that takes time. `awake` is written once the decline or the claim is decided, and `done`
is the disposition. A `born` with no `awake` after it is therefore a dwarf that died at start. A dry run
writes no ledger line. The session fields of `done` (wall and API seconds, turns, token counts, cost) are
read from the last attempt's segment of the saga.

**Decline.** Before any claim the run checks, in order: the rune's own count of live dwarves against its cap
(one for a single-flight rune, `SPIRA_MAX_DWARVES` for an elastic one); `<run>/world.halted`; a scoped stop
for the dwarves lane; `<run>/world.draining`; and the account capacity pause. Any of these writes an `awake`
ledger line with the reason and exits 0. A directed dwarf checks only the capacity pause.

**Capacity pause.** When a session's saga shows the account's usage window was spent, the teardown writes
`<run>/capacity-pause` with the reset time. `capacity::check_and_probe` is the only code that clears a stale
pause or spends a probe session to test whether capacity is back; every other reader calls
`capacity::pause_state`, which only reads. An unreadable pause file is treated as paused.

**Claim.** The dwarf takes a name (`naming.rs`) and builds its holder id `dwarf-<name>@<pid>.<starttime>`. It
asks the seam for the rune's ready set (`spira-claim rune-ready --json`), hands it to `spira-claim select`
for ranking, and tries each candidate in order: `spira-claim stack <id>` proposes which unlanded
prerequisites the claim would be stacked on, then the lifecycle Claim event is sent with the holder, the
lease expiry and the stack. A refused candidate falls through to the next. After a claim applies, the dwarf
verifies it holds the row, reads the bead's content, and records a hash of the description as bead metadata
so a later edit can be detected.

Checks that follow the claim, each of which releases the bead without charging an attempt:

- a hold placed between the ready read and the claim (a directed claim keeps holds instead);
- a rune that requires a build spec on a bead without one, and the rejection-escalation gate;
- another live process with its working directory inside the bead's worktree;
- the world-stop label: with other dwarves live the claim is released; otherwise `world stop` runs and
  the world is started again on every exit path, including one before the teardown is armed. Counting the
  live peers removes any identity file whose process is gone;
- a `repo:` label the repository map does not resolve to a checkout (the bead is parked);
- a stacked base whose prerequisites do not merge cleanly (built with `merge-tree`, no working tree touched).

The branch is the bead's recorded `branch:` label or a new `spira/<bead>`.

**Workspace.** In the armed region (every exit from here runs the teardown) the dwarf opens the mailbox,
starts the heartbeat thread, and moves the lifecycle phase to `building`. It resolves the repository's
landing ref and refuses to guess one. `worktree::ensure` guarantees one worktree per bead at
`<run>/worktree/<bead>`: a tree there that belongs to another repository is moved aside to
`<path>.<its repository directory>`, never deleted. A branch checked out in another bead's worktree is
never adopted: the bead's recorded `branch:` is reset to `spira/<bead>` and a fresh branch is cut. The
bead's own branch checked out at some other path has that tree moved aside to `<path>.prior` with its HEAD
detached, and the branch is attached at the canonical path. A branch with prior commits is rebased
onto the base; conflicts become a section of the brief rather than a failure. The worktree's git hooks are
armed from `<home>/hooks`. If the repository declares a test-database library, one shared fixture is built
for the whole session and its coordinates exported as `TESTDB_*`.

**Brief.** Two forms exist. The template form (`write_prompt`) reads `<home>/runes/<rune>.md`, applies
operator overlays from `SPIRA_RUNES_OVERLAY` (`<rune>.md` replaces the whole file, `<rune>.<section>.md`
replaces one `##` section, `<rune>.append.md` is appended, `blocks/<NAME>.md` replaces a built-in block),
substitutes `{{TOKEN}}` placeholders literally (a single-line token everywhere it appears, a multi-line
block such as `{{BEAD}}` only at its first occurrence), and splits the result at `<!-- task -->` into a system prompt and a task. The system
prompt is prefixed with the statutes in force for the rune; a declared core statute that cannot be found
refuses the start. The static form (`RUNE_STATIC_PROMPT=1`) substitutes only `{{ID}}`, `{{WORKTREE}}` and
`{{REPO_DIR}}` in the rune and writes a task made of named facts: title, repository, branch, landing ref,
deadline, the cover sheet above the description, the tail of the notes, amendment history, and prior commits. Both forms lead with
send-back sections (the last fast-tier red, round or gate reds, unanswered amendments). Tokens that would
name the bead database or the harness home are withheld.

**Session.** The agent runs in its own process group with stdin from the task file and output appended to
the log, from which the saga is written as it arrives. Its environment is built from an allow-list (`restrict.rs`), not inherited: `HOME`, the lifecycle
socket, the bead binding `SPIRA_WORK_BEAD_ID`, git identity, the build cache and target variables, and
fences that only refuse (`GH_CONFIG_DIR` pointing at an empty directory, a `GIT_SSH_COMMAND` that fails,
no forge tokens). Its `PATH` holds the release's `model-bin/` directory, which holds only `spira_config::release_env::MODEL_BINS`, plus
the toolchain and the rune's `RUNE_BINS`; a release without `model-bin/work` refuses the start. The `--settings` JSON registers the
hooks: PostToolUse mail delivery and, for a habits rune, `habits`; PreToolUse `dwarf-fence.sh`,
`dwarf-amend-block.sh`, `statute-check-hook.sh`, `script-running-guard.sh`, `dwarf search-fence` and, for
shell calls, `dwarf bash-stdin`; PostCompact `statute-check-hook.sh --compacted`. A local session's shell prefix is `dwarf --bound-run` (Command bounds, below). A rune that builds leases one build directory for the bead and points
`CARGO_TARGET_DIR` at it. Dwarves started together sleep a random jitter first. A pilgrim rune walks the real
system: when the repository names an MCP server, `pilgrim-login` signs it in to the site before the session
and the server is released after it (`pilgrim_site.rs`); with no site, nothing runs first.

**Fences.** Each PreToolUse fence is its own hook command and judges a saga `call_started` entry
(`saga::Call`): under Claude Code it makes the entry from the hook payload itself; with `--call`, stdin
is the entry, with `version` and `work_tree`. A fence exits 0 to allow, prints a block decision, or
exits 2 on a call it cannot read. The hook command is a parent that judges in a child and refuses
unless the child gives a verdict, because Claude Code runs a call whose hook dies or times out. A KILL
of the hook command itself is the one end no fence can answer. `bash-stdin` is not a fence.

**Command bounds.** A local session's `--settings` sets `CLAUDE_CODE_SHELL_PREFIX` to
`dwarf --bound-run <ms>`, which leaves the call's command text alone, so allow lists match it as written.
The client runs hooks and MCP servers through the prefix too; only a shell-tool command line is bounded.
The command runs below a child subreaper, so a process that takes its own session or loses its parent
stays below it. It is ended at the first of two bounds:

- **Time limit:** the call's `timeout`, or the 30-minute default, at most 60 minutes. The client signals
  the command then, and reports `Command timed out after <n>` itself; it takes no output written later.
- **Silence bound:** two fifths of `SPIRA_HEIMDALL_STILL_SECS`. The command is ended when a whole such
  window passes with no new process and no output written, so within two windows of its last movement. A `sleep <N>` within its seconds, a compile `work test` marks, a
  `rustc`, `rustdoc` or `clippy-driver` using CPU, and an `sccache` client of one (the shared server does
  its work) do not count as still. Nothing else is exempt. The result exits 124 and names the bound and
  the elapsed time.

At either bound every process the command started is ended: children, pipeline, and any with its own
session or process group or with no parent left. The agent, the session's other commands and services the
command only talked to (`spira-sccache-server`) are left alone. A command that ends within its bounds is
as it would be without the prefix.

**The host's `/tmp`** is not private, and a command can still create files there. A private one for an
unprivileged session needs a user namespace around it, inside which `work test`'s bubblewrap sandbox is
refused. The session's `TMPDIR` is inside its worktree and goes with it; the builder's brief says only
that a base copy for "seen red", and its build target, go under `$TMPDIR` and never a literal `/tmp`
path, and nothing of any other file; `sweep.reclaim` removes idle top-level directories but not plain
files, nor directories holding a socket or fifo; the host's own tmpfiles age rule takes the rest.

**Heartbeat.** Every `RUNE_HEARTBEAT_SECONDS` the heartbeat thread renews the claim lease to now plus the
lease length, renews the identity lease, and publishes the session's state and age marks. It decides from
the saga and the session's descendants: a session that produced output or is in a harness wait renews; a
still session past its lease deadline lapses; a session whose deliverable has not moved for
`SPIRA_THRASH_MINUTES` while turns advanced is a thrash. A lapse, a thrash, a stop request, or a renewal
that shows the bead was sent back signals the session's process group and records the disposition on the
lifecycle row. The dwarf's own TERM or INT is passed to the session; while the world is halted the signal
waits for a turn boundary so the session can be resumed. The signal goes to the session's process group,
never the dwarf's own, so the dwarf always reaches its teardown; a cut session skips the verdict.

The WORKING row carries two things the heartbeat and the run write. The phase (`spira-lc phase`) moves
forward through `building`, `session` and `teardown`. The disposition is `lapsed`, `thrash` or `slain` with
the cutter's words. Both are cleared when the row leaves WORKING.

The retained topics follow the session. `session/<bead>/state` is published as `started` at launch and
`ended` after it, and each age mark once when the session reaches it. `lingering` is published once the
session has run `SPIRA_SESSION_LINGER_SECS` past the first renewal refused because the row is no longer
this holder's. After `ended` the state and every age topic are cleared, so a later subscriber is handed
nothing; a run that dies before `ended` leaves them retained. A failed publish changes nothing else.

**Checkpoint.** At launch the dwarf records a `session` fact. If a world stop slays the session, the teardown
places a `wait` hold and a `checkpointed` fact; the next claim resumes that session id with a message that
the world was down, provided the rune prompt is unchanged, the worktree exists and the transcript is still
on disk. Otherwise it starts cold and notes why.

**Verdict.** After the session, `verdict.rs` reads facts, never the session's word: whether a commit naming
the bead exists on the branch or the landing refs within `SPIRA_VERDICT_WINDOW` commits; whether a
submitted bead's own worktree still has uncommitted tracked changes; whether its close reason contains a
phrase that admits unfinished work. A failed check returns a submitted bead to REWORK and records a requeue cause.

**Teardown.** `teardown.rs` runs once on every path after the claim. It stops the heartbeat, drops the
fixture, removes the session's scratch directory, restores a stopped world, and gathers the inputs for
`decide::disposition`, which picks exactly one outcome in a fixed precedence:

| Outcome (ledger status) | Attempt charged | What happens |
|---|---|---|
| `sent-back` | no | The bead was already back in the queue; nothing is released. |
| `capacity` | no | Capacity pause is set; bead released. |
| `slain` | no | Released, or checkpointed when the world is halted. |
| `harness-red` | no | The harness could not start the session, or ended one that had started; after a streak the bead is held and the Concierge asked. |
| `lease-refused` | no | Every build directory was leased; released. |
| `requeue-thrash` / `requeue-thrash-charged` | no / yes | Charged only once the streak at an unchanged tip reaches `SPIRA_THRASH_STREAK_CAP`. |
| `lapsed` | yes | The saga went silent past the lease. |
| `decision-blocked` | no | An open ask blocks the bead. |
| `timeout` | no | The wall cap ended the session with nothing committed. |
| `requeue-<cause>` | no | A verdict check put the bead back. |
| `operator-wait` | no | The session asked a question; the row carries an ask hold. |
| `submitted` | no | The fast tier runs; green hands the bead to certification, red returns it. |
| `yield-headless` | yes | The session ended its turn waiting on a background task. |
| `pre-session` | yes | The dwarf died during setup. |
| unlanded | yes | The session ran to its own end, moved the branch, and left the bead open. |
| no progress | no | The session ran to its own end and the branch tip did not move; held with a backoff. |
| not judged | no | The saga shows a refused or killed session. |

For a submitted bead with its own commit, the fast tier (`fast_tier.rs`) rebases against the base and runs
the lint and build fence on the branch's diff. A red reopens the bead with a digest of the failure; a
resubmission of an unchanged red tip is refused without re-running; a fast tier that was killed or could
not run hands the bead on to certification unjudged. The teardown always ends with a `done` ledger line and
the release of the build directory, which is held until the fast tier has ended. The identity files are removed after every bead operation of the
teardown, because other readers take them as the witness that the dwarf is still at work.

An outcome that is not charged returns the bead with a requeue cause of the form `unjudged-<status>`
(a stack conflict is `stack-conflict`), which is how `spira-claim` knows to leave the attempt uncounted.

**Exit codes.** A decline, a dry run, a lost or refused claim and every post-claim release exit 0. A usage
error, an unknown rune, an unfenced predicate, a claim error and a death during setup exit 1. A dwarf that
was signalled, or whose heartbeat cut the session, exits 128 plus the signal (143 for TERM). When the
session ran to its own end and left the bead open (unlanded, no progress, not judged), the exit code is the
session's own, for example 124 at the wall cap.

**Executors.** `persona.<rune>.executor` names where the rune's item sessions run: `local` (the default, a
process on this host) or an `[executor.<name>]` registered in the config document, whose `command` is an
adapter program the deployment supplies. Dwarf still claims, renders the brief, keeps the lease, reads the
saga, judges and tears down the same way for both. The adapter is run as `<command…> <verb> <request.json>`,
the request being the JSON file `<run>/<bead>.executor.json` (owner-only): `executor`, `bead`, `persona`,
`repo`, `branch`, `commit` (the branch tip the session starts from), `worktree`, `run_dir`, `store_address`
(the session's own door to the lifecycle service), `log`, `failure_file`, `placement_file`, `compile_marks`, `system_prompt`,
`task`, `prog`, `args`, `adapter`, `box` (`signin`, `addresses`, `dirs` and `env`; only for a tool that needs a box), `env` and `attempt` (the controller's attempt id for the session, null when it has none; the adapter identifies its invocation by it). It holds no forge credential and no agent sign-in secret; signing in on the
worker is the adapter's setup. Every path in it must be valid inside the session's environment, so the brief is
byte-identical on every executor. A Rust adapter starts from [`spira-provider-sdk`](../spira-provider-sdk/README.md), and [`examples/linux-executor`](../examples/linux-executor/README.md) is one that answers every verb on one Linux host: its `env_names` module names the variables in `env`, and it carries the bounded process, start tally, Work toolkit and compile-mark conventions the runtime itself uses.

| Verb | The adapter owes |
|---|---|
| `ready` | Whether a launch can run there: its agent, its sign-in, its account's capacity and room, whatever the worker needs. Asked before a claim, never with a bead: the request is `<run>/<persona>.<profile, or the executor's name without a launch policy>.ready.json` (owner-only) holding `executor`, `persona`, `profile` (null without a policy), `agent` and `model`. Answer with exit 0 and exactly one stdout line, `open` or `unavailable <why>`, `<why>` being the adapter's own words. Anything else is unreadable and the candidate is left unclaimed; so is an adapter that does not know the verb. |
| `prepare` | The environment: the item's worktree at `commit`; `store_address` reachable, and nothing else of the service. |
| `run` | The session: the task on stdin, the session's saga on stdout (dwarf appends it to `<run>/<bead>.saga`), the tool's raw output on stderr (appended to `<run>/<bead>.log`), its exit code as the adapter's own. The release ships the program that does this: start `saga-adapter <adapter…> <prog> <args…>` on the worker with the request's `env`, and the worker holds only it and the tool. When the request has a `box`, the tool must run in one: the work tree at `/work`, the sign-in at `/spira/signin/home` as its `HOME`, `dirs` read-only, `env` set and only `addresses` open. A `run` whose stdout is not a saga of this version is the executor's failure: the item is released and no attempt is charged. TERM ends the whole session tree. Mail and amendment hooks run as on `local`. |
| `sync` | Every commit the session made is on `branch` in `repo`, and the item's worktree follows it. Only that branch is written. Run before a `work submit` of the session is relayed, when the session ends, and again by the reconciler for a pending attempt. It answers one of three things: exit 0, synced (it may print the tip it imported as its one stdout line); a non-zero exit whose first stdout line is `invalid` or `invalid <why>`, known invalid output; anything else is unknown, including an answer that Home could not be reached, the cut at the step deadline (124), an end by a signal, and a non-zero exit that states no invalid output. An unknown answer is never read as synced or as invalid. |
| `tip` | The tip the invocation ended at, fixed by the adapter when the invocation ends and keyed by attempt id. Asked with the attempt-only request, with no bead and after the dwarf may be gone. Answer with exit 0 and exactly one stdout line, the commit id; it names the same tip every time it is asked. Anything else, or an adapter that does not know the verb, means the tip is not yet known. |
| `procs` | One JSON object per line for each process under the agent: `pid`, `start` (epoch seconds), `wchar` or null, `argv`. The heartbeat's stillness reading. |
| `compiling` | Exit 0 while a compile the session started runs, else 1. Compile time is left out of the session cap. |
| `stop` | Ends the session tree if it still runs. It may also be asked, by the controller, with the attempt-only request below. An exit 0 says only that the stop was accepted; it never releases a slot. |
| `status` | Whether one attempt's invocation has ended. Asked by the controller's reconciler, with no bead and after the dwarf may be gone: the request is `<run>/<attempt>.status.json` (owner-only) holding only `executor` and `attempt`. Answer with exit 0 and exactly one stdout line, `ended` when that attempt's own invocation has terminated, `running` when it has not. Only `ended` confirms; a non-zero exit, a signal, the five-second cut, no line or several, any other word, or an adapter that does not know the verb is no confirmation. An answer about another attempt id never settles this one. |

An adapter must answer every verb it is given, and exit non-zero on one it does not know: a verb it ignores reads as success. For a launch on a registered executor dwarf consults nothing on the controller before the claim: not the agent, the sign-in, the capacity pause nor the probe; the answer to `ready` stands in for them, and the session's environment carries no sign-in directory chosen here. A step other than `run` is cut at `STEP_DEADLINE_SECS`; `ready` at `SPIRA_CAPACITY_PROBE_TIMEOUT`; `procs` and `compiling` at five seconds. An adapter
that cannot prepare, start or keep the session writes why to `failure_file`. A non-empty file is the executor's
failure whatever the adapter exits with: dwarf asks the adapter to `stop`, closes the session's door, ends the
run as a harness failure carrying the adapter's message, and the item is released with no attempt charged.
A `sync` that answers known invalid output is the same failure whatever else is recorded: the attempt's result is disowned, its hold is lifted, and each of its asks is closed as refused. A `sync` that answers unknown is not: see the pending outcome below.
A failed `sync` is the same failure.
An adapter that has chosen where the session runs writes, during `prepare`, one JSON object to `placement_file` with three non-empty strings: `allocation` (the site's label for the workspace), `engine` (the agent it launches) and `model` (the model it launches). After `prepare` and before `run`, dwarf records it on the session's attempt (`spira-lc place-attempt`), and Cockpit and Loom show that allocation and `engine/model` for the row. An adapter that writes nothing leaves the attempt unplaced; a file that is not all three strings, or a store that refuses the report, is the executor's failure as a non-empty `failure_file` is. The cap (124) and a stop (128 plus the signal) are reported by dwarf
itself from the adapter's process. When `stop` fails there, the recorded failure says the remote stop was not confirmed and quotes the adapter. Before any adapter verb for its bead, dwarf records the executor's name on its attempt (`DWARF_ATTEMPT`, through `spira-lc executor-attempt`); if the store refuses or does not answer, no verb runs and the item is released as for any executor failure.

**A result owed, and pending.** When `run` ends with an empty `failure_file` and an exit other than 127, dwarf records on the attempt (`spira-lc owed-attempt`) that a completed result is owed, and in the same step holds the item's claim with the `result-owed` hold, before it starts the final `sync`. From then until the attempt settles, dead-holder-reclaim leaves the row alone however its lease or its holder's process reads, and no other attempt claims it. The hold is lifted by the attempt settling (any settle, the cancel and superseded settles included), by a submit applied, by `spira-lc release-attempt`, or by any move of the row off WORKING. An attempt with no such record settles on `ended` exactly as before: a failed `prepare`, a non-empty `failure_file`, exit 127, a unit that never started. An attempt in CANCELLING never becomes owed or pending and settles CANCELLED on `ended`.

If the final `sync` answers unknown, the attempt becomes PENDING (`spira-lc pend-attempt`): the session is not reported as an executor failure, the item is not released, no attempt is charged, and the slot stays held. The reconciler redrives each pending attempt whose dwarf is gone on the pass it already runs, never faster and with every verb under its own deadline: it learns the tip with `tip` and records it (`tip-attempt`; a later answer that names another tip imports nothing and leaves the attempt pending), runs `sync` with the session's request, and on synced settles the attempt and frees the slot once. A `sync` that answers known invalid output settles the attempt as the executor's failure, stops the adapter, releases the item with no attempt charged and imports nothing. An unknown answer, an unanswered `tip` or a `status` that does not say `ended` leaves the attempt pending with its reason recorded as awaiting; no timer gives up on it. When the item's claim has passed to a successor (a later fence than the attempt's own), the attempt settles SUPERSEDED, frees its own slot once, and imports nothing and touches nothing of the successor. Cancelling a pending attempt settles it CANCELLED with its hold lifted, and a later successful sync imports nothing.

A synced result whose submit ask is undecided is pending too. The door records each `work submit` on the attempt as an ask before the before-submit sync (a failed sync leaves it unapplied and the session reads exit 3, recorded and not yet applied). After a final `sync` that answers synced, dwarf sends the unapplied ask (`spira-lc send-ask`) and waits for its request to finish. Applied accounts the session submitted and refused ends it as a refused submit ends; no answer, an undecided one, or a service that is not answering ends it result pending, with the claim, the `result-owed` hold and the slot kept, nothing charged, the ask still unapplied, and a teardown note that says the result was synced and its submit is not yet applied. A synced attempt with an unapplied ask can become PENDING, and a redrive pass never settles it or lifts its hold while that ask is unapplied.

An ask has three states: unapplied, applied and refused. Only a finished request moves it off unapplied; a receipt (`queued wr-<n>`), a sync or a relay never does. Recording an ask also records the result owed and holds the claim with `result-owed`. An unapplied ask is sent by dwarf while it lives and by the reconciler once its dwarf is gone, on the pass it already runs and under the claim fence that asked for it: the ask's recorded request is found by its identity, so a resend records nothing while that request is queued or running. A pass that gets a receipt or an undecided answer leaves the attempt pending and records why as awaiting; a later pass reads the finished request's typed answer, and with no unapplied ask left lifts the hold and settles the attempt once. An attempt with an unapplied ask is pending only while its sync is unreachable or unknown, or has answered synced and the ask is not yet applied. A sync that answers known invalid output, read by dwarf (final or before-submit) or by the reconciler, closes each unapplied ask as refused and fails the attempt as the executor's failure. A cancelled or superseded attempt sends no ask, and a request it left queued is finished refused as stale when the scheduler takes it.

**Slots.** An attempt on a registered executor keeps its slot until `status` answers `ended` for it: the controller unit going away, a `stop` that exits 0, a restart and an executor that no longer resolves are not that answer, and no timer frees the slot. The one way past an adapter that never answers is an operator act, `spira-lc release-attempt <attempt-id> --by <who> --why <text>`, which records who and why. `dwarf/tests/fixtures/executor-adapter.sh` is a fixture adapter, used by
`dwarf/tests/it/executor.rs`; it places the session in its own namespaces when the host allows them.

**Direct and escape.** `direct` reserves the bead's row, stops any dwarf holding it while keeping its work,
and launches a unit named `spira-dwarf-<rune>-directed-<epoch>` whose claim ignores holds, blockers and the
readiness verdict; the claim is still a compare-and-set, so only one directed dwarf per bead wins. `--escape`
launches an ordinary dwarf of a rune without the planner's pool arithmetic, for the case where the planner
itself is what is broken.

## A session in a box

`SessionSpec::boxed` runs a session in a rootless podman container instead of on the host (`boxed.rs`
outside, `boxed_init.rs` inside), on what the tool declares (`boxed::Declares`: its sign-in, the addresses
it may reach, its install directories). Claude Code runs on the host; an ACP tool runs in a box.

- **Filesystem.** A read-only root made of the host's `/usr`, `/nix` and build tools. Writable: the work
  tree (at `/work`), the box's own git directory, the sign-in (the tool's `HOME`) and tmpfs. The run
  directory, the lifecycle socket and the release are not there; only `work` and the config registry.
- **Users.** The tool is the container's root, which is the host user. `dwarf` stands where each shell
  is, so a command run through a shell by root drops to a second user first, with no way back. A
  program the tool executes without a shell is the tool's own and keeps its user.
- **Network.** None. Each declared `host:port` is a loopback listener in the box, forwarded over a unix
  socket to the host.
- **Crates.** The box and its checks mount the host's crate cache (`registry` and `git`) read-only, so
  they hold what the host holds. `work crates --add <name>@<version>` has the host fetch a crate of
  crates.io, with what it needs, into that cache: the door passes it to the host's `work`, which runs
  `cargo fetch` on a manifest of its own, outside every tree, naming only crates and versions. Cargo
  checks each file against the registry's checksum before writing it and runs no build script. Before
  a box starts, the crates its branch's `Cargo.lock` files name and the host lacks are supplied the
  same way: crates of crates.io, and git dependencies pinned to a commit in the `Cargo.lock` of the
  landing ref or where the branch forked from it (fetching only the pinned commit, running no build
  script). Any git dependency a branch adds or changes, any git dependency not pinned to a commit, and
  any pinned commit or crate the host cannot fetch are refused by name and mailed to the session, and
  the box still starts. A check policy's own image has its own crates.
- **`work`.** Forwarded to a session door of the box's own, then the session's door, so the same requests
  are refused as on the host. Before a `work submit` is relayed, the box's commits are copied to the
  host branch and the submit fences that only read git run there.
- **Checks.** The repository's declared checks and the landing contract check run what the box wrote,
  so for a box they run in testenv's confined runner, on the session's commit, never as the host user.
  The door answers `work checks` itself and judges a `work submit` before relaying it (`work/README.md`,
  "A boxed session's checks").
- **Review.** The door answers `work review` too (`box_review.rs`): the session's tool reviews in a
  second box whose work tree is read-only and which has no door, behind the same adapter and fences.
- **Builds.** A building session's box leases a build folder of its own, from the repository's `@box`
  pool, and its commands' `CARGO_TARGET_DIR` is that folder. It is emptied before the box gets it and
  when the box ends, so it is cold in every session and nothing built in a box reaches a build on the
  host.
- **Tests.** `work test` runs in the box, which is its own sandbox. The box's config carries the
  host's compile and test deadline keys, and its system git config holds an identity, so that the
  test sandbox writes none under `/run`. A repository with no test sandbox is tested by `testenv` on
  the host instead, on the session's commit, as the door answers (`work/README.md`, "Tests").
- **Git.** The box commits into its own git directory, with the host's objects read-only. Only the
  session's branch comes back, as copied objects: nothing in the box's git directory is run or read as
  config, and no hook runs in the box. A box holding commits that do not come back (a detached HEAD,
  another ref, a host branch that moved) keeps its git directory.
  The box's copy of the landing ref starts where the host's was. It is brought up to the host's after a
  refused `work submit`, and after a `work checks` or `work test` the host answers: the box asks the door
  where the ref is and moves its own, naming the new commit. The host writes nothing in the box's git
  directory. A landing ref the session moved itself is left where it is, and the session is told so.
- **End.** The container is removed however the session ends; one whose `dwarf` is gone ends itself,
  because its lifeline socket closes. The work tree is given back to the host user.
- **Refusal.** A box that cannot be set up as stated (no rootless podman, an address that is not a
  resolvable host name, a second user that cannot be made or can read the sign-in, a network other than
  loopback) starts no tool and ends as a harness failure: released, no attempt charged.

**The box drill.** `dwarf box-drill` (`drill.rs`) starts the box a builder session gets (the same
mounts, users, environment and door), with a shell in the tool's place, and runs `work prime`, `show`,
`note`, `checks`, `test`, `review`, `ask` and `submit`, one line each: `ran`, or `refused` with the text.
A command the box was ended during is `refused` with how it ended and what it had said, which for a boxed
`submit` names what it was waiting on.
It files a scratch item in `--repo` (the Home repository unless named), claims it, puts a manual hold on it
so no landing pool takes it, and cuts its branch, whose commit adds `box-drill.txt` and a comment in the
`src/main.rs` of a crate with no library, so that the plain build has something to compile; when it ends the item is dropped and the branch removed
through `hel destroy-branch`. A branch that holds a commit the drill did not make is kept and named. A box
that ends before a command runs is reported with its own reason. `ask` is `--dry-run`, so
it reaches nobody. `review` is a real review on the sign-in: `--sign-in`, else the builder's first
boxed one. `--stand-in` puts `spira/acceptance-acp.sh` in the tool's place, needing no sign-in; `release
smoke` runs it that way. `--test` is what `work test` is given (default `-p bias-pure`).

## A tool that speaks ACP

`persona.<rune>.sign_ins` lists what the rune runs on, each entry `<tool>:<path>`: `claude` with a Claude
Code config directory, or a `[tool.<name>]` with the podman volume or host directory that is the tool's
`HOME`. A session on a `[tool.<name>]` entry runs that tool with Spira as its Agent Client Protocol client:

| Key | Meaning |
|---|---|
| `command` | The program and its arguments as the box sees them; a leading `~/` is the sign-in. |
| `ask_mode` | The id of the session mode in which the tool asks before it edits or runs a command (Codex: `read-only`). Unset, or not offered by the tool, the session is declared as not asking. |
| `signed_in` | The file under a sign-in that the tool's own login writes. Unset, a sign-in holding nothing is the missing one. |
| `left_out_repos` | Repositories whose items never run on this tool. An unregistered name here keeps the tool off every item. |
| `hook` | `agy`, for `agy`: it does not ask before it reads, so its own PreToolUse hook puts every call to the fences. A tool whose program is `agy` is refused without it. Local executor only. |
| `addresses` | Every `host:port` the box opens. |
| `dirs`, `env` | Install directories mounted read-only, and the tool's environment. |

The choice between entries is the one between Claude accounts, with two limits: an item sent back twice
runs only on a `claude` entry, and `left_out_repos` removes a tool from that repository's items. A missing
sign-in is refused naming the entry, the tool and how to sign in. The session's tool and model are written
on the item (lifecycle fact `ran`), on each commit as `Spira-Tool: <tool> <model>`, and on the cockpit's
session row.

The client is `saga-adapter acp` (crate `saga-acp`). It runs on the host and reaches the tool in the box.

- **Start.** It sets `ask_mode` before the first message. The persona's instructions head the first message,
  and are also given as the session's `systemPrompt`.
- **Fences.** Each call is written to the saga as it starts and judged by the fences' own commands. It is
  allowed only when every one allows it: a fence that dies, cannot be started or does not answer refuses.
  Only a single permission is ever granted, never a standing one.
- **Hook.** With `hook`, the box mounts a hooks file over the tool's own and asks the adapter on a socket only the
  tool's user can open. Each call is judged once, before it runs. A file tool reaches the work tree and `/tmp`,
  links followed, and the fences judge a link by where it leads too. Commands are not stopped while a file tool
  is judged or runs, so a command racing that window could swap a checked path for a link before the tool uses
  it. A tool or argument the adapter does not know (`saga-acp/src/hook.rs`) is recorded and refused,
  and a call that completes without having been asked about ends the session. The work tree's `.agents`,
  `_agents`, `.agent` and `_agent` are mounted read-only and may hold only `skills` and `rules`, since other
  config there turns the hook off or runs a program as the tool's user.
- **Refusal.** The reason is a `from-Spira` entry and reaches the tool as the next message.
- **Mail.** Mail and amendments arrive on the session's next `work` command, or as the next message when the
  turn ends first.
- **Box.** A permission request cannot prove that a tool asks before every call, so the session is declared
  as needing a box whatever its mode.
- **Failure.** A tool that exits, stays silent for three quarters of the session's lease (so before the lease lapses) or sends a line that is not ACP ends
  the adapter with exit 69: the item is released and no attempt is charged.

On a registered executor the adapter's `run` starts the same program, and the box is the executor's: the
request's `box` states the sign-in and the addresses.

## How it fails

| Trigger | What is printed or recorded | What clears it |
|---|---|---|
| No such rune file, a dead `RUNE_*` key, or a missing `RUNE_WORKING_EXITS` | `FATAL …` on stderr, exit 1 | Fix the rune. |
| Config does not resolve | `FATAL <rune>: config resolution: …`, exit 1 | Fix the config document. |
| Empty or unscoped `RUNE_LABELS` | `FENCE …` lines and `refusing to claim behind an unfenced predicate`, exit 1 | Add the scope label, or set the scope label empty. |
| At capacity, halted, stopped, draining, paused | One log line, ledger `awake <rune> <reason>`, exit 0 | The condition lifting. |
| Ready query or lifecycle machine unanswered after retries | `claim-error …`, ledger `awake … claim-error`, exit 1; never reported as idle | The store answering. |
| This dwarf name already holds a WORKING bead under a live session | `refusing to claim`, exit 1 | That session ending. |
| Directed bead not claimable | `FATAL direct <bead>: <reason>` and a refusal file for the launcher | The row returning to a claimable state. |
| Worktree belongs to another repository and cannot be moved | `FATAL … could not be moved aside` | Remove the obstruction by hand. |
| Landing ref unresolvable | Bead note explaining the missing `base`; exit 1 | Declare the base in the repository map. |
| Declared core statute missing | `core statute(s) declared but not found`; no session starts | Enact the statute or fix the list. |
| A box that cannot be set up | `the box could not be set up: <what>` in the trace; harness red, no attempt charged | What it names. |
| No `model-bin/work` in the release | `work-env: … refusing to start the model` | Activate a release that ships it, or set the override directory. |
| No build directory base configured for a building rune | Harness red, no attempt charged | Set the build base key. |
| Every build directory leased | `lease-refused`, bead released | A lease ending. |
| Session cannot be recorded for checkpointing | Log line; a later stop is not checkpointed | The lifecycle store answering. |
| `dwarf stop` with no live dwarf on the bead | `dwarf stop: no live dwarf on <bead>`, exit 1 | None needed. |

## How it is tested

Unit tests sit beside each module and in `src/tests.rs`. They drive `Run` through the port traits in
`ports.rs` (`Bd`, `Seam`, `Git`, `Exec`, `Launcher`, a clock and a sleep), so the claim loop, each
post-claim release, the disposition table, the heartbeat decisions, brief rendering, the restricted
environment, the settings JSON and the argv grammar are tested with recording fakes and no store, git or
model. `persona_tools_tests.rs` pins a property of the shipped runes.

Integration tests under `tests/` need the `integration` feature: `fences.rs` exercises the worktree hooks
and session fences against real git repositories, `session_descendants.rs` and `session_tmp_ignored.rs` the process and scratch-directory handling.
`boxed.rs` holds the escape tests of a boxed session. They need rootless podman, so they are ignored except in a
`testenv --tests` run that names them, and in a round; the mark is enough. Not covered here: a real model
session, and the fast tier against a real toolchain (`dwarf fast-tier` exists so acceptance can run it).

See also [the group document](../docs/components/dwarves-and-work.md).
