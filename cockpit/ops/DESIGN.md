# cockpit-ops design

## ensure-cockpit

`ensure-cockpit up|rotate|status` is the one command for the cockpit and the Concierge session. It is a
program of the release (`<release>/bin/ensure-cockpit`); `spira-install` links `~/.local/bin/ensure-cockpit`
to `<releases>/current/bin/ensure-cockpit`, so an activation moves it and a second installation gets it, fixes
included, by installing.

### Intent

- **up** leaves the cockpit with a Concierge pane attached, or says why it could not. It never starts the
  Concierge under a rotation: the rotation's stop/start gap is where a start would launch a session with no
  opening prompt.
- **rotate** replaces a long-lived session, whose writes grow with it, by a fresh one that is handed what the
  old one knew. It must not lose the old conversation (its id is archived, never deleted), must not stop a
  session it has not written a handoff for, and must not kill work that would die with the session.
- **status** reports and changes nothing.

### Contract

Environment: `SPIRA_TOML` and `SPIRA_RELEASE` from the operator's login environment; each missing one is
refused by name (exit 1). Every path comes from the resolved configuration: `SPIRA_RUN`,
`SPIRA_TOKEN_PROJECTS`, `SPIRA_WIKI`, `SPIRA_MAIL`, `SPIRA_OVERRIDES`, `SPIRA_FORGE_REPO`, `COCKPIT_SESSIONS`,
and the `[repo.*]` tables for the repositories the handoff lists. `CONCIERGE_SOCKET` and `CONCIERGE_SESSION`
are read as `concierge.sh` reads them.

Exit codes: 0 done; 1 refused or failed, with the reason on stderr; 2 usage. `-h` prints every argument.

| Mode | Arguments | Reads | Writes |
|---|---|---|---|
| `up` | `--no-attach`, `--force` | rotation unit state, `world.reboot-drain`, the session record, tmux | runs `concierge.sh free-scope` and `cockpit.sh --no-attach [resume] [--force]`; attaches the terminal |
| `rotate` | `--force`, `--dry-run`, `--in-unit` (the unit's own re-entry; not for hand use) | the session scope's processes, the session record, the transcript | `concierge-notes/handoff.md`, `concierge-notes/opening-prompt.md`, `concierge-session.retired.<ts>`, `concierge-notes/rotations.jsonl`, `concierge-notes/detached/rotate.log`; an alert by mail |
| `status` | none | everything above | nothing |

The rotation runs as the transient unit `spira-run-concierge_2drotate-session.service`, started through the
runtime's `Units` port. No other program reads that name.

Each mode's outcome is one OTLP `op.done` record (`ensure-cockpit.<mode>`).

### How each mode decides

- **State is typed.** The rotation unit's and the session scope's state, and the processes in the scope, come
  from the user manager over D-Bus. The Concierge's pane is `tmux list-panes -F #{pane_dead}`; whether the
  cockpit's session pane is attached is whether a client of the Concierge's tmux server is the pane's process
  or its child. No program's prose is read for a state.
- **Round work** is a process in the session's scope whose `comm` is one of Spira's round programs
  (`ROUND_PROGRAMS`). Nothing walks `/proc`.
- **Every wait is an event and a deadline.** The rotation unit's end: the manager's completion signal. The old
  claude: a `pidfd`. The healer's reopen cooldown: a `client-attached` hook on the Concierge's tmux server that
  signals a `wait-for` channel. The new session's confirmation: inotify on the run directory and the
  transcript directories, re-reading the transcript as JSON records on each change.
- **The transcript is JSON.** Only an assistant text block that opens with `Handoff confirmed:` confirms.

### rotate

1. Preflight: round work in the scope is refused, each offender named, with `--force` as the way out.
2. A rotation already in flight is refused.
3. The handoff is written. When it cannot be, the rotation is refused and the session is not touched.
4. `--dry-run` stops here and says what it would do.
5. The rotation is started as a unit that outlives the session and `rotate` returns. The unit then:
   records the start; reads the old session's model; stops the session and waits (deadline) for the old claude to
   exit; archives the session record; frees the scope; starts the fresh session with the handoff as its opening
   prompt and the old model; relaunches the cockpit as `up` does; waits (deadline) for the confirmation;
   records the end.
6. A failed fresh start restores the archived id, resumes the old conversation so the operator is not left
   sessionless, records the rotation FAILED and alerts the operator. It is never reported as a rotation. An
   unconfirmed handoff alerts the operator. Routine steps are logged and alert no one.

### The handoff and the opening prompt

Both ship inside the binary and are rendered at run time. The repositories (those the configuration lands
through a queue), the forge repository and every path come from the configuration; no name is in the text.

### Deliberate changes from the private copy it replaces

- Nothing is typed into a pane: the `wake` fallback is gone. An unconfirmed handoff alerts instead.
- `up` waits on the rotation unit's end signal, not a 240-iteration `sleep 1` loop; the healer's cooldown
  and the old process's exit are likewise events with deadlines.
- Pane and unit state are typed, not grepped from `cockpit.sh`'s or `systemctl`'s output.
- The session's process and its round work are read from its scope unit, not by walking `/proc` or `pgrep`.
- A failed fresh start is FAILED and alerted; the old fallback reported it as a rotation.
- The rotation writes a record (`rotations.jsonl`) that `status` reads; the old one grepped a log.
- The handoff is written by the calling `rotate`, before the unit starts, so a refusal is immediate.
- The handoff drops the detached-jobs section (the units it listed belonged to the private launcher) and
  lists the one forge repository the configuration names.
- `rotate` returns when its unit has started; the cockpit is relaunched inside the unit, so no `up` follows.
  `cockpit-remote rotate` runs the same call in-process, then follows that rotation's log and record until
  its end, the unit exiting without one or `COCKPIT_ROTATE_WAIT_SECS`, and attaches as `up` does, without waiting on the unit: the
  record's end is the last thing a confirmed rotation writes.
- Run from the login environment with `SPIRA_TOML` and `SPIRA_RELEASE`; there is no default path.

## Registered Concierge profiles

`[concierge.<name>]` registers a provider program. Spira owns the layout and the rotation; the provider owns the session behind the profile's pane (`profile-<name>` window). Verbs: `identity`, `status`, `inspect`, `resume`, `start-with-handoff`, `confirm`, `stop`, each one JSON object on stdout. The built-in Claude Concierge stays on `concierge.sh` and is the profile when none is named.

A rotation is an operation: its Start record (with the generation it replaces and the caller's `--request` key) is written under the profile's lock before its unit starts, so a replay returns or follows it, and a later rotation takes the next generation. A failed start resumes the old conversation; an unconfirmed one keeps it.
