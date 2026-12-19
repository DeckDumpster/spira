# Messaging and law

This group covers two things that every other part of the harness leans on. The first is how facts and
questions travel: between components, to the agent sessions that supervise the system, and to the operator.
The second is how the rules of the system are written down and put in front of a session at the moment they
apply. Both are about the same problem: an agent session only knows what it has been told, so the harness
needs dependable ways to tell it things.

Messaging has two transports with different purposes. The *bus* is an MQTT broker on a Unix socket. It
carries machine-readable facts on named topics: short JSON values, either retained (the current state of
something) or transient (an event). *Mail* is a set of maildir mailboxes on disk. It carries prose written
for a reader, and it is the only way a question reaches the operator.

Law has two bodies of text, both kept in the planning store and written only through `spira-lc`'s content
door. A *statute* is a standing rule, one paragraph
under a slug `law-<name>`. A *runbook* is a structured procedure for a known failure, under `sop-<name>`.

## Members

| Crate | What it does | Document |
|---|---|---|
| `spira-pub` | library and program for publishing to the bus; presence, classes, reconnect | [README](../../spira-pub/README.md) |
| `spira-sub` | standing subscriptions for a session, delivered as lines through a channel plugin, with acknowledgement | [README](../../spira-sub/README.md) |
| `mail` | maildir mailboxes; the checks on outgoing mail; asks; replies applied to beads | [README](../../mail/README.md) |
| `spira-submission` | SMTP submission so a mail client can send replies; certificate and firewall provisioning | [README](../../spira-submission/README.md) |
| `rule` | enact, retire, list and show statutes; keeps store, mirror, wiki page and numbered book in step | [README](../../rule/README.md) |
| `statute-check` | ranks the statutes that govern a text; the hook that shows them before a decision command | [README](../../statute-check/README.md) |
| `sop` | the shelf of runbooks: validate, match to an incident, record each use | [README](../../sop/README.md) |
| `source-submission` | Holds the SMTP submission listener and delivers what it accepts into mailboxes. | — |

Three things outside the crates belong here too: the broker unit `systemd/spira-broker.service`; the
session channel plugin under `spira/claude-plugins`, which is configuration that starts `spira-sub channel`;
and `rule.sh`, the wrapper at the root of the harness through which every caller reaches `rule`.

## Flow: a fact reaches a session

1. A component learns something. The store's bridge sees a bead change state; the gate finishes; a watcher
   raises a condition. It calls `spira-pub` with a topic, a class and a JSON value.
2. `spira-pub` sends it to the broker. State is retained, so the broker now holds the latest value for that
   topic. Chatter is passed on and forgotten.
3. `spira-sub run`, one long-lived process per subscribing session, holds that session's filters. It
   compares each state value with what it last delivered for the topic and drops what is not news.
4. News becomes one line, `[sub:<id>] <topic> k=v … — <note>`, sent to the acking reader: the
   `spira-sub channel` process that Claude Code started from the plugin.
5. The channel injects the line into the session as a channel notification, then watches the session's
   transcript. When the line appears there, it acknowledges, and `run` records the value as delivered.
6. If the session is cleared, compacted or replaced, `run` notices the new session and replays every
   standing value once.

Nothing in this path polls. A publisher wakes when the broker's socket reappears; the subscriber wakes on a
message or a timer it set itself; the channel wakes on a transcript write.

## Flow: a question reaches the operator and its answer returns

1. A session or component runs `mail send operator --kind question …`. `mail` checks that the question has a
   class, a default and the required sections (among them `## What was read`: the approved designs, rulings
   and statutes the asker read, and why none answers it), runs the statute check on the text, applies the duplicate
   guards, and files an *ask*: a bead that tracks the question. The message lands in the operator's maildir.
2. The runtime's mail task publishes each unread message on `mail/<mailbox>/<id>`, so sessions that
   subscribe (the Concierge subscribes to its own mailbox) are told through the bus.
3. The operator replies from a mail client. The client submits over SMTP to the `source-submission` program, which
   uses `spira-submission`'s protocol rules and hands the message to `mail`'s `sendmail` path. That delivers
   the reply to the asker's mailbox and marks the original replied.
4. The mail task runs `mail`'s reconcile steps: note the answer on the ask and on the work bead, close the
   ask, lift the hold on the work bead. Each step is recorded so a retry resumes.
5. The store's bridge publishes the ask's closing on `ask/<id>`, and the bead's new state on
   `bead/<id>/state`. Whoever was waiting is told by the first flow.

A dwarf receives mail differently: a hook in its session moves new files from its mailbox into the session
as context after each tool call.

## Flow: a rule reaches a decision

1. A session enacts a statute with `rule.sh enact`. `rule` validates the text, writes it to the store,
   synchronises the on-disk mirror, regenerates the wiki page and the numbered book, and commits both. A
   failure before the statute is readable rolls the store back.
2. When a session starts, its prompt includes the core statutes in full and the rest as a list of slugs
   (`rule render-memories`, and the equivalent in `dwarf`).
3. Before each shell command, the `statute-check` hook classifies the command. For a decision verb it ranks the statutes
   against the command; if the session has not been shown one of them since its context was last compacted,
   it blocks once and prints that text. Statutes already shown are named only. The retry passes. A command that touches a guarded resource without its sanctioned tool is
   stopped once and shown the tool, again after ten minutes.
4. Outgoing mail to the operator or Concierge, new beads and builder plans are matched against the statute
   registry (`spira/statute-guards`) by `bead::statute`, which either shows a statute or refuses.
5. When an incident is raised, `sop match` (or `watchd`, using the library) finds runbooks whose `MATCH`
   fits. A runbook that declares a `RUN` tool can be run before escalating. Whoever applies a runbook
   records it with `sop applied`.

## Topic families

A topic's family is its shape with variable levels written `+`. *Retained* means the broker keeps the latest
value; such topics are cleared when the thing they describe ends. Every payload is a JSON object.

| Family | Publisher | Retained | Payload fields |
|---|---|---|---|
| `publisher/<name>` | every `spira-pub` publisher; also the broker, as the last will | yes | `state` (`up`, `gone`), `since_ms` |
| `subscriber/<name>` | `spira-sub run` | yes | `state` (`up`, `gone`), `since_ms` |
| `subscriber/<name>/reading` | `spira-sub run` | yes | `state` (`reading`, `unconfirmed`, `gone`), `since_ms`, `last_ack_ms`, `unacked` |
| `bead/<id>/state` | store bridge in `spira-lc` | yes | `state`, `from`, `actor`, `at` |
| `bead/<id>/sessions` | store bridge | yes | `sessions`, `holder`, `at` |
| `bead/<id>/filed` | `spira-lc` content writer, as each create commits | no | `id`, `title`, `issue_type`, `created_at`, `labels`, `metadata`; `bead file` waits on it for a create whose answer was lost |
| `bead/<id>/content` | `spira-lc` content writer, as each close or reopen commits | no | `status` (`open`, `closed`); wakes `content-drift-check` |
| `rework/<repo>/<item>` | store bridge | no | `from`, `event`, `reason`, `actor`, `tip`, `at` |
| `release-run/<repo>/<workflow>` | `forge.changed` | yes | `repository`, `workflow`, `run`, `url`, `conclusion`, `version` (null before a candidate number was chosen; the number a failed cut was trying), `outcome` (`passed`, `did-nothing`, `failed`), `kind`, `done`, `idle`, `job`, `step`, `error`, `unread`, `summary`, `at` |
| `incident/<ref>` | store bridge | yes | `reference`, `title`, `repo`, `state`, `reason`, `events`, `first_at`, `last_at`, `bead` |
| `ask/<id>` | store bridge | yes, cleared after closing | open: `state`, `subject`, `class`, `work_bead`, `default`, `at`; closed: `state`, `work_bead`, `closed_by`, `quote`, `channel`, `at` |
| `session/<bead>/state` | `dwarf` | yes, cleared at end | `state` (`started`, `lingering`, `ended`) with `bead`, `rune`, `started_at`, `sessions`, or `rc`, `wall_s`, `at` |
| `session/<bead>/age/<15m\|30m\|60m>` | `dwarf` | yes, cleared at end | `at`, `sessions` |
| `round/<repo>/<batch>` | `queue` (the round's event), `round-vm` (the pass's progress) | yes, cleared when the round ends | `kind`, `by`, `at`, `fields`, and `progress` while a pass has said one; the stall watchdog, `loom`, the publish hold and `watch.transitions` read `progress` |
| `ref/<repo>/<full refname>` | whoever moved the ref: `queue`, the runtime's `queue.step` and `publish`, `landing-pass` | yes, cleared when the ref is deleted | `repo`, `ref`, `old` (null for a new ref), `new`; also said by each of their fetches, pushes and rebases that moves one. `queue`, `landing-pass` and `hel` clear it when they delete the branch |
| `unit/<name>/ran` | `unit-run` | yes, cleared when a one-off unit (a name made for one run) is gone, and at each `unit-run` start for those already gone; expiring after seven days. A clearing is not an end: it wakes nothing | `unit`, `result`, `exit_code`, `exit_status`, `ended_at`, `invocation_id` |
| `gate/<repo>/<bead>` | `gate` (a trial's result), `landing-pass` and `gate.worker` (the job's moves) | yes | a move: `phase` (`queued`, `claimed`, `verdict`, `dropped`), `branch`, `tip`; a result, on its own or in a `verdict`: `status`, `rc`, `reason`, `over_cap`, `killed_by` |
| `persona/<rune>/pass` (`groom`, `mimir`) | a session's `work pass-done` (through `spira-lc`) | yes | `state` and `at`: `finished` with `session`, `wanted` with `prompt`, or `nominal`; `trigger.groom` and `trigger.mimir` decide from it |
| `test/<id>/red` | `gate` | no | `tree`, `touches_crate`, `at` |
| `review/<id>` | `cr`, `design-review`, the runtime's `margin-comments` | yes | `kind` (`opened`, `comment`, `published`, `approved`, `closed`), `surface` (`doc`, `margin`), `link`; `ask`; a comment's `id`, `author`, `anchor`, `comment`; a doc verdict's `read_through` |
| `pr/<repo>/<n>` | runtime task that read the pull request: `queue.step` for `spira/queue/` batch pull requests, `publish` for `spira/publish/` ones | yes | `state`, `sha`, `at`, `fail` |
| `issue/<repo>/<number>` | runtime task `intake.gh`, published by the scheduler's resident source, `spira-runtime` | yes | `state`, `reason`, `commit`, `pr`, `at` |
| `mail/<mailbox>/<id>` | runtime mail task | yes, cleared when read | `from`, `subject`, `kind`, `at` |
| `watch/<row>/<subject>` | runtime watch tasks; `dwarf` for `watch/dwarf/submit-blocked`; `queue` and `batcher-cut` for `watch/in-force/<blocker>` | yes, cleared when the condition ends | `level`, `text`, `since`, `at` |
| `watch/<writer>/event` | runtime watch tasks; `dwarf`, `testenv`, `watchdog` through `Reporter`; `spira/overrides.sh` through the program | no | `level`, `text`, `at` |
| `alarm/<key>` | `heimdall`, `incident` | yes, cleared when ended | `text`, `since`, `at` |
| `alarm/grafana/<rule uid>` | `incident grafana-alarms` | yes, cleared when the rule resolves | `text`, `title`, `summary`, `state`, `since`, `at`, `runbook` |
| `alarm/strand/<name>` | `strand` | yes | `text`, `since`, `at` |
| `alarm/watchdog` | `watchdog` | yes, cleared on each healthy pass | `text`, `since`, `at` |
| `alarm/host-round-slot` | `round-vm`, a pass waiting for the host round slot | yes, cleared when that holder lets go or the pass takes the slot | `text`, `since`, `at` |
| `host/pressure` | the scheduler's resident source, `spira-runtime` | yes | `cpu`, `io`, `cpu_over`, `io_over`, `at` |
| `release/active` | `release` at activation | yes | `sha`, `at`, `restarted` |
| `world/state` | `world` (stop, start, drain, resume, cutover-mode) | yes | `state` (`running`, `draining`, `halted`), `by`, `why`, `at`, `halted_planes` |
| `stop/<scope>` | whoever sets or lifts it: `world`, `queue`, `batcher-cut`, `dwarf`, `dwarves`, `slay`, the runtime's lift effects | yes, cleared on lift | the stop's own record; `<scope>` is the repository, `reserve-<bead>`, the hold's id, the capacity-pause file's name, or `incoming` (its record is the lifecycle store's) |
| `gate/<repo>/yield/record` | `yield.sh`, at each write of a gate-red record | yes | `branch`, `bead`, `tree`, `reason`, `outcome`, `verdict`, `at` |
| `gate/<repo>/<bead>/noverdict` (a host-wide reason stands on `gate/<repo>/<reason>/noverdict`) | `landing-pass` at each counted no-verdict; a bead's is cleared by `landing-pass` and `hel` when they remove its counters | yes, cleared on removal | `branch`, `reason`, `outcome`, `count`, `at` |
| `throttle/queue` | the sentinel's throttle check | yes, cleared on lift | `since`, `depth`, `since_land_m` |
| `claim/<bead>/lapsed` | `spira-claim lapse-record`, from a dwarf's teardown | yes, cleared by `hel` when it destroys the bead's branch | `quiet`, `last`, `tip`, `at` |
| `serve/spira-lc` | `spira-lc serve`, once it has bound its socket, and again at each reconnect to the broker | yes | `release`, `at` |
| `serve/writer-grants` | `spira-lc serve`, when a content store that did not answer its writer-grant check answers | yes | `at` |

The store also listens to everything: its topic tap subscribes to `#` and records, per family, which
resident publishers feed it. `spira-lc topics` serves that record, and `spira-sub` reads it to know which
publisher's absence blinds which subscription.

## Contracts with other groups

**What this group needs.**

- From [configuration and releases](configuration-and-releases.md): the config registry for every key named
  in the member documents, the release's program directory on the path (the hook, `rule.sh` and `RUN` tools
  resolve programs only there), and the installer, which instantiates the `spira-sub` unit, registers the
  channel plugin and creates the operator's mailbox.
- From [stores](stores.md) and [lifecycle](lifecycle.md): the content door for statute and runbook keys and
  for bead notes; lifecycle verbs to file, close and answer asks and to lift ask holds; the topic record.
- From [runtime](runtime.md) and [runtime tasks](runtime-tasks.md): the `source-submission` program that holds the
  SMTP listener, and the tasks that provision it, reconcile mail, publish unread mail and lint the shelf.
- From [foundations](foundations.md): bounded child processes, virtual time, and metrics.
- A running broker. Publishers and subscribers tolerate its absence and recover without a restart, but
  nothing is delivered while it is down.
- A wiki checkout (`SPIRA_WIKI`) for the generated statute files. Without one, statutes still take effect;
  only the generated copies are skipped.

**What this group offers.**

- To every publisher: `spira_pub::Publisher` and `Reporter`, with the guarantee that a failed publish never
  blocks the caller beyond its deadline and that presence is announced and withdrawn automatically.
- To [dwarves and work](dwarves-and-work.md): `mail send` for asks and reports, mail delivered into the
  session by hook, the statute section of the prompt, and the statute hook on shell commands.
- To [cockpit](cockpit.md): the topic families above as the live feed, `subscriber/<name>/reading` as the
  signal that the Concierge is reachable, and the maildirs as the operator's inbox.
- To [detection and repair](detection-and-repair.md): `mail` as the escalation path with its repeat guard
  and alarm tidying, `alarm/…` and `watch/…` topics as the place to raise and clear conditions, and
  runbooks with `sop match` and `run_spec` for a first automatic response.
- To [rounds and landing](rounds-and-landing.md) and [gates and tests](gates-and-tests.md): the doors
  registry, which points a session at the sanctioned tool when it reaches for the landing branch, the
  active release or a round's state by hand.

**Invariants other groups may rely on.**

- A retained topic holds the latest value or nothing; a cleared topic means the thing ended.
- A line delivered to a session is repeated until the session's transcript shows it.
- A question to the operator always has a tracking ask, and the ask closes only by a reply or an explicit
  lifecycle verb.
- A statute that `rule` reports as in force is readable from the mirror.
- An unreadable shelf, registry or store is reported as such and never treated as empty.
