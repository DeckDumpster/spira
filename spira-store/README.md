# spira-store

`spira-store` is the client other crates use to talk to the store server, [`spira-lc`](../spira-lc/README.md).
It exists so that there is one way to send a request and one reading of every answer: how long to wait, what may
be sent again, what "refused" and "cannot tell" mean, and how a lifecycle row parses. About fifty crates depend
on it, from the scheduler and the cockpit to the bead-filing tools. It depends on `lifecycle` for the state
machines' types, `ports` for the stream and dial traits, and `spira-config` for the socket path and binary
location. It holds no state of its own. The group is described in [Stores](../docs/components/stores.md).

## Interface

The crate is a library of six modules.

| Module | What it offers |
|---|---|
| `lc_call` | `LcClient` and its transports, the request and reply framing, deadlines, retry rules, thread-scoped task names and request ids. |
| `lc_state` | Typed reads of lifecycle rows: `Row` (strings, as printed) and `Bead` (the machine's enums), `Lookup<T>`, state predicates, hold and snooze helpers. |
| `lifecycle_row` | Row writes: creating and closing asks, closing and reopening beads, promoting a filed row, express, recording a landing or a delivery exit, and `call_idempotent` with `Retry`. |
| `incident` | The row of an unfiled incident and the pure rules that move it (`raise`, `claim`, `record`, `retry`). |
| `planning` | Which planning-store command lines are writes (`is_planning_write`) and which beads' claim inputs a write changes. |
| `asks` | `parse` for the open asks as `spira-lc list-asks` prints them. |

`LcClient` constructors and calls:

| Call | Meaning |
|---|---|
| `LcClient::configured()` / `for_bin(bin)` | The route the configuration declares (see below). |
| `LcClient::socket(path)` / `over(transport, is_socket)` | A given socket, or a caller-supplied `Transport` (tests, and [`store-view`](../store-view/README.md)'s wrapper). |
| `.within(d)` / `.at_most(d)` / `.not_running_wait(d)` | Bound each attempt at `d`; bound the whole call, retries and all, at `d`; cap only the wait for an absent server. |
| `.call(argv)` / `.call_stdin(argv, body)` | One request. Any exit code is an answer (`Reply`); `Err(LcError)` only when there is none. |
| `.answer(argv)` | The standard output when the call applied; a refusal or anything else is an error. |

Configuration and environment read:

| Key | Effect |
|---|---|
| `SPIRA_LC_SOCKET` | The server's Unix socket. Declared empty selects direct mode: the `spira-lc` program is run per call. A key that does not resolve is refused. |
| `SPIRA_LC_BIN` (environment) | A stand-in program for fixtures; when set, every call runs it. Otherwise the binary is `spira-lc` in the release. |
| `SPIRA_LC_RETRY_BACKOFF_MS`, `SPIRA_LC_RETRY_BACKOFF_MAX_MS`, `SPIRA_LC_RETRY_BUDGET_MS` | A call cut, dropped or refused is sent again, read or write: the pause starts at the first, doubles up to the second, and the whole call ends at the third. Read only once a retry is wanted; a missing key is refused by name. |
| `SPIRA_METRICS_ENDPOINT` | A call that ends because its retry budget ran out pushes one `spira_lc_budget_spent_ms` point here (verb, caller, attempts, last failure), which watchtower raises as the slow-store alarm. Empty: nothing is pushed. A caller's shorter cap ending a call pushes nothing. |
| `SPIRA_LC_IDEMPOTENT_RETRY_SECS` | How long `Retry::configured()` keeps resending an idempotent write the store could not answer. |
| `SPIRA_RUNE`, `SPIRA_CZAR_CLASS`, `SPIRA_CZAR_TRIGGER_BEAD`, `SPIRA_CZAR_STAGE_*`, `BEAD_*_CONSIDERED` | Carried to the server with a `content` request, so the server judges the write on the caller's guard variables. |

## State it owns

None. `run_bounded` writes two temporary capture files and removes them before it returns.

## How it works

**The protocol.** A request is one line: the argument vector as a JSON array, or, when it carries a body, guard
variables, a task name or a request id, an object `{"argv", "len", "caller", "task", "request_id"}` followed by
exactly `len` bytes of body. A reply is one line `{"exit_code", "len", "err_len", "read_ended"}` followed by
`len` bytes of standard output and `err_len` of standard error. One connection carries one exchange.

**Exit codes.** 0 applied. 3 is a refusal: the machine looked at the request and said no (`LcError::Refused`).
2 is "cannot tell": the machine could not answer (`LcError::Fault`, or `ReadEnded` when the server ended a
store read at its limit). Whether an answer is "cannot tell" is decided by the code, never by its text.

**Deadlines.** A client waits 5 s for an ordinary call. A `watch` waits its own hold (30 s unless `--wait-ms`
names another) plus one second. The repair sweeps wait 12 s. `.within(d)` cuts any of these to a shorter `d`.

**What may be sent again.** Three failure kinds are told apart:

| Kind | Meaning | Retry |
|---|---|---|
| `NotRunning` | The socket was refused or absent; nothing was sent. | Any call, every 50 ms, within the not-running wait. |
| `Dropped` | The server took the connection down or never answered. | A read only (`is_read`), within the budget. A write that reached the server has one attempt. |
| `Final` | Anything else, including a reply lost after the request was on the wire. | Never. |

A write is sent under one request id: the id in scope from `as_request`, else a freshly minted one. If the server
answers that it cut the write at its own deadline, the client sends it again under the same id while its budget
allows; the server's ledger answers the resend with the first send's result.

**Recorded requests.** When the server answers `queued wr-<n>`, the verb was recorded for the scheduler to run.
The client then polls `work-request show <id>` every 500 ms for up to 330 s and returns the recorded exit code
and output; past that it returns "cannot tell" naming the request.

A registered session's `work submit` is a submit ask: the session door records it on the session's attempt
(`ask-attempt`) before the before-submit sync, and adds the ask's identity to the request it relays. The recorded
request carries that identity and the claim fence of the ask's attempt, written in the same commit that records
it, and is found again by the identity, not by `request_id`: `send-ask` on an ask whose request is queued, running
or finished applied or refused records nothing and answers that request's own `wr-<n>`, after a service restart,
past `lc_request_ledger_secs` and past the request TTL. A finished ask request carries a typed `answer` field,
`applied`, `refused` or `undecided`, and the ask is read from it, never from the exit code or the words. A request
that was never started, was cut or lost, or could not tell reads `undecided`; so does the immediate answer of a
service that recorded nothing (scheduler not answering, world halted, `broker.exec` observing). An undecided
request is settled from the item's history first (an applied Submit of the ask's tip under the attempt's claim
makes the ask applied) and is otherwise recorded again. The scheduler refuses a submit whose fence a later claim
has passed, finishing it `refused` as stale with nothing changed on the item.

**Thread scopes.** `as_task(name, f)` names every store call made on the thread inside `f`; `as_request(id, f)`
sets the request id. `ThreadReads::begin(answerer)` offers every bodiless call on the thread to an in-memory
answerer first, so reads made deep inside libraries are served from memory.

**Typed reads.** `lc_state` reads `spira-lc show <id>` and `spira-lc list` (`--state`, `--live`, `--ids` in
chunks of 100). `bead_on` returns `Lookup::Found`, `NoRow` (exit 1) or `CannotTell`, so a caller cannot mistake
an unreachable store for a missing row. The predicates name decisions: `is_terminal` (`LANDED`, `SUPERSEDED`,
`DROPPED`, `DONE`), `is_working` (`WORKING`), `is_claimable` (`READY`, `REWORK`), `past_builder` (anything but
those three non-terminal builder states).

**Row writes.** Some verbs exist only in the `spira-lc` program and not on the socket (express, recording a
landing, a delivery exit). For a socket client the `*_on` functions read the row and send the primitive event
the verb would have sent; `plan_delivery` holds the rules both paths apply. `call_idempotent` resends a request
while the store answers "cannot tell" or nothing, with a backoff from 250 ms doubling to 5 s, until the `Retry`
bound; a refusal is final.

**Incidents.** `incident::raise` makes a new row pending or adds an event to a held one; `claim` moves a pending
row, or a filing row whose claim lapsed, to filing; `record` removes a filed row unless newer events arrived
during the claim, or marks it refused or unread. The server's verb and the intake's in-memory fake both call
these functions.

## How it fails

| What the caller sees | Trigger | What clears it |
|---|---|---|
| `store not running: nothing was sent to <socket>; <verb>: N attempt(s) over M ms…` (`LcError::NotRunning`) | No server on the socket for the whole retry budget (or the caller's shorter cap). | Start the store server. |
| `cannot tell: <verb>: N attempt(s) over M ms, the retry budget spent; the last: …` | Every attempt was cut or dropped. For a write it adds that it is not known whether it landed, with the request id. | Read the state, or resend under that id. |
| `cannot tell: the lifecycle service is not answering on <socket>: …` | The connect failed for another reason. | Check the socket path and permissions. |
| `cannot tell: the lifecycle service took the request but its reply was lost (…)` | The connection dropped, or the reply was malformed, after the request was sent. | For a write, do not assume it failed: read the state, or resend under the same request id. |
| `cannot tell: deadline` (exit 2) | The server cut the call at its own deadline. | The client resends it itself, within the budget. |
| `cannot tell: the lifecycle service socket (SPIRA_LC_SOCKET) does not resolve: …` | The configuration does not declare the key. | Fix the configuration. |
| `refused: request wr-N was recorded at … and did not start within 330s … will not be run` (exit 3, stderr) | The scheduler did not take the request before the caller stopped waiting; the store finishes it abandoned when it next offers it. | `work note` with the tip you meant to submit, then exit. |
| `<bin> <argv> timed out after Ns` | Direct mode: the program ran past the deadline. | Retry; check the store. |
| `list-asks: not an array` / `row without ask_id` | An unreadable list. It is an error, never an empty list. | Check the server's answer. |

## How it is tested

Unit tests in every module. `lc_call` tests drive `LcClient` through scripted `Transport` doubles and through
real Unix socket pairs, and count program launches to prove a socket client starts none. `lifecycle_row` tests
run retries on a virtual `Pace`. `lc_call::fake` is a shared fixture module (for example the open-asks JSON)
that other crates' tests use too. There is no integration tier in this crate: the protocol against a real
server is exercised from `spira-lc`'s tests. Not covered here: the server's side of the request-id ledger.
