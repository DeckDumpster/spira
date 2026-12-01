# archivist

`archivist` rescues the unfinished business of an interactive session before its context is cleared. An
operator's long conversation with the agent accumulates questions asked and never answered, findings
stated and never filed, and decisions never recorded; when the conversation is cleared they are lost. The
archivist reads the session's transcript with a model session of its own and files each item where it
belongs: a bead, a note, a question, or a wiki page. It is started by the scheduler's `persona.archivist`
task on a cadence, by the operator's session-start hook (`archivist now`), and by hand. It calls the agent
program, the `ctx-meter` library for turn counts, `dwarf::capacity` for the account pause, `work` and
`mail`.

## Interface

One program, `archivist <verb>`; with no verb it runs `sweep`.

| Verb | What it does |
|---|---|
| `sweep` | Looks at every live session and archives the ones that have drifted far enough. |
| `list` | Prints what the sweep sees and what it would do, without acting. |
| `now [<session-or-path>]` | Archives one session immediately, whatever its drift. |
| `mark <session> <state> [<n>]` | The running archivist session's own progress writes. |
| `state [<session>]` | Prints the state the status line and dashboard read. |
| `digest <transcript> [<from-turn>] [--full]` | Renders a transcript small enough for a model to read. |
| `claim <session> <key> [--ask <question> [--bead <id>]…]` | Takes the right to file one item. Exit 3: already filed. Exit 4: the question is already held. |
| `progress <session> <turn>` | Advances the covered mark. |
| `record <line>` | Queues one filed finding for the day's digest. |
| `digest-send` | Mails the day's digest, at most once a day, and empties the queue. |

Exit codes: 0 done, 1 an error or a run that will be retried, 2 usage, 3 and 4 from `claim`, 75 another
archive holds a lock, 77 the account refused the session, 124 the session timed out.

Config keys, all required: `SPIRA_RUN`, `SPIRA_DB`, `SPIRA_RUNES_DIR`, `SPIRA_TOKEN_PROJECTS`,
`SPIRA_WIKI` (empty means none), `SPIRA_AGENT`, `SPIRA_TZ`, `SPIRA_ARCHIVIST_EVERY`,
`SPIRA_ARCHIVIST_IDLE`, `SPIRA_ARCHIVIST_MODEL`, `SPIRA_ARCHIVIST_TIMEOUT`, `SPIRA_ARCHIVIST_PER_PASS`,
`SPIRA_ARCHIVIST_TIMEOUT_RETRIES`, `SPIRA_ARCHIVIST_FAIL_RETRIES`, `SPIRA_ARCHIVIST_FAIL_BACKOFF`,
`SPIRA_CTX_WARN`, `SPIRA_CTX_HIGH`, `SPIRA_CTX_LIMIT`, and `SPIRA_ASK_LABEL` for `claim --ask`.

Library: `run::prepare`, `run::agent_args`, `run::commit_after` and `run::settle` are the four steps of one
archive, which the scheduler task runs separately; `config::from_lookup` builds the settings from the
scheduler's pinned config.

## State it owns

Everything lives under `<run>/archivist/` unless noted.

| Path | Format |
|---|---|
| `<session>.state` | Flat `key=value` lines: `state` (`sweeping`, `archiving`, `safe`, `failed`, `capacity`, `timeout`, `retry`), `at_turn`, `items_filed`, and `retry_at` when a retry is scheduled. |
| `<session>.covered` | The covered cursor: the turn up to which the session has been handled. |
| `<session>.filed`, `<session>.filed.lock` | One key per item already filed, and the lock taken while a key is added. |
| `<session>.timeout_count`, `<session>.fail_count` | Consecutive timeouts and failures. |
| `<session>.live` | Present while a sweep of a session that is still being written runs. |
| `archivist.lock`, `<session>.lock` | File locks held for one archive run. |
| `sweep.state` | Whether the last pass ran or was skipped for capacity. |
| `digest.pending`, `digest.lock`, `digest.sent` | The day's queue of recorded findings, its lock, and the mark that today's digest was mailed. |
| `cwd/` | The archivist session's working directory. |
| `<run>/archivist-<session>.log`, `.system.md`, `.task.md` | The session's trace and its brief. |

## How it works

**Which sessions.** `transcripts.rs` lists the agent's transcripts and keeps those that are a live session
at the keyboard. It drops transcripts untouched for longer than the idle window, empty ones, and any whose
project directory lies under `<run>`: a dwarf's unfinished business is its bead, and the archivist's own
session runs with its working directory inside `<run>` so it is excluded the same way.

**Which to archive.** For each candidate the sweep reads the turn count through `ctx-meter` and subtracts
the covered cursor to get the drift. `candidates::would_archive` fires when the drift reaches
`SPIRA_ARCHIVIST_EVERY`. The trigger is turns since the last sweep, not how full the context is, because
the cost of a run is proportional to the turns it must read. A session in `retry` or a retrying `failed`
state waits for its `retry_at`; a `failed` state with no `retry_at` is terminal and only `now` reopens it.
Candidates are sorted by drift, largest first, and at most `SPIRA_ARCHIVIST_PER_PASS` are archived per
pass. A sweep does nothing while the account capacity pause is set.

**One archive.** `prepare` takes the archivist-wide lock (the sweep skips when it is held; `now` waits) and
the per-session lock, writes state `sweeping`, and renders the brief from `<runes>/archivist.md` by
substituting tokens: the transcript path, session id, turn range, lineage of earlier transcripts, the keys
already filed, whether a client process still holds the session, and where craft knowledge goes. It
snapshots the wiki checkout's dirty paths. The session then runs with the tools `Bash,Read,Grep,Glob,Write`
under a timeout that grows with each consecutive timeout.

**What the session calls back.** The model reads the transcript through `archivist digest`, which drops
tool results (or with `--full` keeps them cut to 300 characters), keeps tool calls with their arguments cut
to 160 characters, and numbers turns the way the context meter does: one per distinct assistant message
id, so a turn number here and in the status line name the same turn. Before filing an item it
runs `archivist claim <session> <key>`; a key seen before is refused, so a rerun never files twice. With
`--ask`, the claim is also refused when an open question in the store or the live session's own transcript
already holds it (`covered.rs`). `mark` records progress, `progress` advances the cursor, and `record`
queues the finding for the digest.

**After the session.** `commit_after` commits the wiki paths that were clean or differently dirty before
and are dirty now, by explicit path, so another writer's changes are never staged (`brain.rs`). `settle`
then records the outcome:

| Outcome | State written | Return |
|---|---|---|
| Session succeeded and the wiki committed | `safe`; cursor set to the turn read; counters cleared; digest mailed | 0 |
| Wiki checkout has another writer's changes | `retry` with `retry_at` | 1 |
| Wiki pages written but the commit failed | failure recorded | 1 |
| Timed out | `timeout`, or a failure once the timeout budget is spent | 124 |
| Account refused the session | `capacity`; the shared capacity pause is set | 77 |
| Any other exit | failure recorded | the session's code |

A failure is retried after a wait that doubles each time; the `SPIRA_ARCHIVIST_FAIL_RETRIES`-th consecutive
failure is terminal. A `retry` for another writer's wiki changes is not a failure and is not counted
toward that limit.

The state files are read by the status line's writer and the dashboard, and three properties of them
matter to those readers. `at_turn` is written as the work happens, not only at the end, so a reader can
show a verdict as "safe as of N turns ago" when the session has moved on. The covered mark only moves
forward, and never past the turn the run read. `sweep.state` is always overwritten (`sweep_state=ran`, or
`skipped` with the reason) and never removed, because the status line's writer learns of a change from a
write event and a removal raises none.

The two locks are file locks on open descriptors, so they are released the moment the holding process
exits, however it exits; no cleanup step has to run. They cover both entry points, so a `sweep` and a `now`
never archive concurrently. After each pass the sweep forgets the bookkeeping of sessions whose transcript no
longer exists.

## How it fails

| Trigger | Printed | Clears with |
|---|---|---|
| A config key does not resolve | `archivist: <key>: …`, exit 1 | Set the key. |
| No prompt at `<runes>/archivist.md` | `archivist: no prompt at …`, exit 1 | Install the rune. |
| Another archive is running | `skipped — another archive is already running`, 75 | The other run ending. |
| The same session is being archived | `<session> is already being archived`, 75 | The other run ending. |
| Capacity pause set | `skipped — account capacity paused for another Ns` | The pause expiring. |
| Account refuses mid-pass | `sweep stopped — the account's window is shut` | The window reopening. |
| Repeated failure | `FAILED for good after N consecutive failures … force a sweep with: archivist now <session>` | Run the named command. |
| `claim` of a filed key | `already filed: <key>`, exit 3 | Nothing; do not file it. |
| `claim --ask` already held | `not filing, already covered: <why>`, exit 4 | Nothing; the question exists. |
| Open asks cannot be listed | `cannot list open asks; checking the transcript only` | The store answering. |

## How it is tested

Every unit test runs against a recording `FakeSeam` in place of the capacity pause, the meter, the mail
tool and the agent. The pure modules (`state`, `candidates`, `digest`, `transcripts`, `prompt`, `covered`,
`config`) are table-tested; `run` tests cover the sweep budget, each `settle` outcome, retries and stale
cleanup in temporary directories. `tests/exit_commit.rs` (integration) checks the wiki commit against a
real git repository. No test runs a real model session.

See also [the group document](../docs/components/dwarves-and-work.md).
