# Upgrading

What each release asks of an installation that takes published releases, newest first. A release with
no section here asks nothing. The steps of an upgrade are in [install](install.md#upgrading), and each
release's notes open with its section from this page.

A change that alters something an installation depends on (an executor verb, a configuration key, a
systemd unit, a command or a stored format) adds its line here in the same change, under the heading for
the next version, one above the newest published tag. It adds that heading if it is missing.

## 0.1.38

- **Each program a unit starts is handed the id that started it, and keeps a first entry.** The `STARTED_BY`
  variable joins a started unit's environment, `<spira.run>/<program>.asks` gains `run:` and `gh:` lines, and
  a store write from a program carries a `because` in its request head. `spira.starts_named = false` turns
  all of it off; what was written stays readable.
  - Who: nobody; a `spira.toml` that lacks the key takes the default.
  - Check: `edda --why <entry>` on a queue or gate step names the scheduler step that started it.
  - If not done: nothing changes in what Spira does; an edda shows those starts with no cause.
- **The test daemon keeps its container database on the run root** (`--transient-store`). Activation
  restarts `spira-test-docker-<instance>.service`. Its start script removes what the daemon cannot serve: a
  container in storage that its database no longer lists, and a database entry whose container the storage
  cannot fetch (one such entry made every listing fail). Containers it can fetch stay across a restart;
  images stay.
  - Who: nobody has to act. If a listing on the test daemon fails, the Concierge restarts the unit:
    `systemctl --user restart spira-test-docker-<instance>.service`.
  - Check: `systemctl --user cat spira-test-docker-<instance>.service` shows `--transient-store=true`, and
    `docker -H unix://<socket> ps -a` exits 0.
  - If not done: the daemon stops answering while its disk is busy, and rounds fail on it.
- **The planning store is collected at archive level 0, and its server runs with `GOGC=10`.** Dolt 2.4.2 at
  its default level needs tens of GB once a store's archives hold duplicate dictionaries. Activation
  restarts `dolt-beads.service`, whose start step sets `archive_level: 0` in an installed `dolt-server.yaml`.
  - Who: the installation's operator, once, after activation: `store-persist gc --full` converts the store.
  - Check: it prints `store-persist: <database>: collected, live … B -> … B`, and
    `grep archive_level <data dir>/dolt-server.yaml` shows 0.
  - If not done: the store stays unconverted until a daily pass squashes history, the only time it
    collects in full.
- **A registered executor's `run` verb prints a saga.** `run` must start the tool through the release's
  `saga-adapter claude <prog> <args…>`, print the saga on stdout and print the tool's raw output on
  stderr. The "Executors" section of `dwarf/README.md` is the contract.
  - Who: the executor's maintainer, together with the activation of this release. Nobody, if no
    `[executor.<name>]` is registered.
  - Check: once an item first filed after the upgrade has run on the executor,
    `grep '"entry":"session_opened","version":1' <spira.run>/<item id>.saga` prints a line.
  - If not done: each item run there fails with `executor <name> printed no saga: …`, is released, and is
    charged no attempt.
- **Three personas are gone: take them off the roster.** `source-check`, `issue-match` and `steward` no
  longer ship.
  - Who: the installation's operator, after activating this release and before the next activation:
    `spira-config set spira.runes '["<persona>", …]' <spira.toml>`, naming every persona you keep.
  - Check: `spira-config get spira.runes <spira.toml>` prints a list naming none of the three.
  - If not done: the next activation is refused with
    `spira.runes rosters "<name>" but persona.<name>.model is not declared`.
- **Five configuration keys are removed**, none added: `spira.issue_match_deadline_secs`,
  `spira.issue_match_label`, `spira.source_check_deadline_secs`, `spira.source_check_label` and
  `spira.steward_label`. The `[persona.source-check]`, `[persona.issue-match]` and `[persona.steward]`
  tables go with them.
  - Who: nobody, because activation does it. It leaves them in the config document for this release and
    drops them at the next activation.
  - Check: after the next activation,
    `grep -E 'issue_match_|source_check_|steward' <spira.toml>` prints nothing.
  - If not done: this release ignores each key and warns that it is retired.
- **A persona's sign-ins are one list, `persona.<rune>.sign_ins`.** Each entry is `"<tool>:<path>"`: the tool
  is `claude` or a `[tool.<name>]`, and the path is the Claude Code configuration directory, or the podman
  volume or host directory that is the other tool's home. It replaces `persona.<rune>.claude_config_dir`,
  `persona.<rune>.tool` and `tool.<name>.signin`.
  - Who: nobody, because activation carries each old value over into `sign_ins`.
  - Check: `spira-config get persona.<rune>.sign_ins <spira.toml>` prints the list, each entry starting
    with its tool, and `spira-config get persona.<rune>.claude_config_dir <spira.toml>` prints nothing.
  - If not done: a `spira.toml` written by hand after the upgrade with one of the three old keys is refused
    as an undeclared key.
- **`cockpit-spira`, the laptop's command for the cockpit, ships for the first time.** Its install step,
  `cockpit-spira-install`, is under "On the laptop" in [operating](operating.md).
  - Who: the installation's operator, on each laptop, once the worker runs this release. Only where the
    cockpit is wanted from a laptop.
  - Check: the install step prints `installed …/.local/bin/cockpit-spira; it opens the cockpit on …`, and
    `cockpit-spira status` prints the worker's `release: <path>` line followed by `== world`.
  - If not done: nothing breaks; the laptop has no `cockpit-spira`, and `cockpit-remote` on the worker
    works as before.
- **The old long values of the planning store's events can be moved out of it.** They stay whole in the live
  server until they are moved. The "The history that leaves the store" section of `spira-lc/README.md` is the
  contract.
  - Who: the installation's operator, once, after activating this release, with the backup's credentials in
    the environment: `spira-lc admin-history move`. It takes minutes and grows the store before the next full
    collection shrinks it, so it needs that room free. It can be run again at any time; nothing runs it on a
    schedule. A run that stops partway cuts nothing it has not archived; run it again and it finishes.
  - Check: a second run prints `0 rows cut`, and `spira-lc admin-history show <bead-id>` prints that item's
    events with their full values.
  - If not done: nothing fails; the old values stay in the server's memory, its copies and its collections.

## What is coming

These are the contracts to expect to change next. None has a date, and nothing here is a promise.

**More coding agents, through the Agent Client Protocol (ACP).**

- Shipped in 0.1.38, and off: Spira is the ACP client, in the same program as the Claude Code adapter. A
  `[tool.<name>]` table names a tool and `persona.<rune>.tool` puts a rune on it. Such a session runs in a
  container and writes the same saga; a tool that dies or stops answering releases its item with no attempt
  charged. With neither key set, nothing changes.
- Settled and to come: any persona's sign-in list may name a sign-in on any tool; a tool's own program is
  pinned to a version Spira names; and reads a tool does not ask about pass the fences too. Until the last
  one ships, do not put a tool on a rune whose sessions may reach anything private.

**The container sessions run in.**

- Settled: nothing a boxed session wrote runs as the host user or where the tool's sign-in can be read;
  the repository's declared checks run in the confined test runner, with the same results as for any
  session; a container a builder session started is removed when the session ends.
- A tool that speaks ACP runs boxed. Not settled: whether sessions on Claude Code will.

**The history of what happened across Spira.**

- Settled: a command, `edda`, will read what happened between two points in the order it was recorded,
  with no clock deciding order; how far back it reaches will be a declared configuration key.
- Not settled: none of it has shipped; the entry format an installation could read and the length of that
  reach are not stated.
