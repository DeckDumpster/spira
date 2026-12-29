# concierge

`concierge` starts, stops, wakes and describes the one interactive session the operator talks to. The
session is an agent client in a tmux server of its own, reachable from the operator's phone. It is called
through the `concierge.sh` wrapper at the root of the harness, which loads the configuration, refuses with
exit 75 when `concierge` is not on the path, and passes `--root <where the wrapper stands> --home <harness home> --repo <checkout>`.

## Interface

| Verb | Purpose |
|---|---|
| `start [--opening-prompt-file <path>] [--model <id>]` | launch the session, or do nothing when it runs. The opening prompt is used only by a session that starts afresh |
| `here` | `start` if needed, then attach |
| `attach` | attach to the session |
| `designate <id>` | record that session as the Concierge's; refused inside any agent session |
| `brief` | render the system prompt and print its path |
| `status` | say whether it is up; exit 1 when it is not |
| `wake "<text>"` | one try to type a prompt; exit 75 when the input line holds text or is moving |
| `stop` | end the session and wait until its client has ended; exit 1 when it has not |

`start` exits 3 when a client with no terminal holds the recorded session, 4 when one with a terminal does or
another client holds the session's remote-control name, 5 when a resume fails although the transcript is
intact, and 1 on any other failure. A wrong command line exits 2.

`free-scope` and the verbs that begin with `_` are for the launcher, `doctor` and the tests.

**Environment.** `CONCIERGE_SESSION`, `CONCIERGE_SOCKET` and `CONCIERGE_RUNE` name the tmux session, its
socket and the persona; each is `concierge` when unset. `CONCIERGE_RECOVER_HEADLESS=1` lets `start` end a
client that has no terminal.

## How a launch works

1. The session record, `<run>/concierge-session`, names the session to resume. It is resumed only in the
   directory it ran in. Otherwise a new id is recorded before the client starts.
2. `<run>/concierge-launch.sh` is written beside the old one and moved into place. It frees the scope the
   client runs in and starts the client there.
3. `systemd-run` opens the tmux session in a transient unit of its own. When a tmux server is already there
   the session joins it and the new unit holds nothing. Which unit holds the server is told from the
   server's pid before and after, and the other unit is stopped.
