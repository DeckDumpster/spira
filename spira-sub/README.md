# spira-sub

`spira-sub` is the reading half of the harness's message bus. A session that supervises the system (the
Concierge, the operator-facing agent session) needs to be told when something changes, without polling and
without being told the same thing twice. `spira-sub` holds a set of standing subscriptions to bus topics on
that session's behalf, turns each new value into one line of text, and hands the lines to the session
through a channel plugin, waiting for proof that each one was read. It is called by a systemd unit (the
long-lived `run`), by the session and its hooks (the control verbs), and by Claude Code (the `channel` verb,
which the plugin starts). It calls the broker, the lifecycle store for the record of topic families, and the
`mail` crate to mark delivered mail as seen. Publishers are described in
[`spira-pub`](../spira-pub/README.md).

## Interface

One program, `spira-sub`. Every verb takes `--as <name>`, the subscriber's name; it defaults to `concierge`
except on `run`, where it is required.

| Verb | Purpose |
|---|---|
| `run --as <name>` | the long-lived subscriber: holds the broker connection, the set and the control socket |
| `add <filter> [--note <text>] [--once \| --batch <interval>]` | add a subscription to an MQTT topic filter |
| `set <id> (--now \| --batch <interval>)` | change how a subscription is delivered |
| `drop <id>` | remove a subscription |
| `list` | the set, the broker state, the reading state and the publishers behind each watched family |
| `follow` | print deliveries as they happen; an observer that spends nothing |
| `channel [--resumed <version>]` | the MCP server Claude Code starts; delivers into the session |
| `hello` | queue one "channel attached" line for the attached reader |

| Exit | Meaning |
|---|---|
| 0 | done |
| 1 | failed: `run` is not up, or the verb could not keep running |
| 2 | refused: usage, malformed filter, unknown id, or configuration |

**Config keys.** `SPIRA_RUN`, `SPIRA_SUB_CONTROL_DIR`, `SPIRA_BROKER_SOCKET`, `SPIRA_MAIL`,
`SPIRA_MAIL_READERS`, `SPIRA_SUB_GONE_GRACE_SECS`, `SPIRA_TOKEN_PROJECTS` (where session transcripts live;
`channel` only) and `SPIRA_METRICS_ENDPOINT`. The environment variable `SPIRA_CONCIERGE=1`, set only by the
Concierge's launcher, marks the session that may take deliveries.

**Units.** `systemd/spira-sub@.service` runs `spira-sub run --as %i` with `Restart=always`; the installer
instantiates it per subscriber and instance. The broker itself is `systemd/spira-broker.service`.

**Plugin.** `spira/claude-plugins` is a Claude Code plugin marketplace named `spira` holding one plugin,
`spira-sub`, whose `.mcp.json` starts `spira-sub channel --as concierge`. `managed-settings.json` enables
channels and allows that one plugin. The installer registers the marketplace and installs the plugin
disabled; the Concierge's launcher enables it for its own session only. `spira/hooks/session.sh` prints the
standing filters a new Concierge session should hold and runs `spira-sub hello` after a compaction or clear.

**Topics.** Subscribes to its own presence topic, `publisher/+`, and every filter in the set. Publishes
`subscriber/<name>` and `subscriber/<name>/reading`.

## State it owns

| What | Format |
|---|---|
| `<control dir>/<name>.sock` | Unix socket; one JSON request line, one JSON reply line, then a stream for some requests |
| `<control dir>/<name>.subs` | the set, JSON, rewritten atomically on every change: next id, each subscription (id, filter or instant, note, once, batch interval, digest last delivered per topic), the reader's session, and lines not yet repeated |
| `<control dir>/<name>.lock` | lock file that keeps a second `run` of the same name from starting |
| `subscriber/<name>` | retained `{"state":"up","since_ms":…}`, or `{"state":"gone"}` (also the last will) |
| `subscriber/<name>/reading` | retained `{state, since_ms, last_ack_ms, unacked}`; `state` is `reading`, `unconfirmed` or `gone` |

## How it works

**The pieces.** `core.rs` is the pure state machine: the set, what has been delivered, what is owed. `run.rs`
wraps it with the broker connection, the control socket, timers and the set file. `client.rs` is what the
short verbs use to talk to `run`. `mcp.rs` is the channel server and `transcript.rs` is how it learns that a
line was read. `render.rs` produces the two things a person reads: a delivery line and the `list` screen.

**Subscriptions.** Each gets an id `s<n>` that is never reused. A filter subscription matches topics by MQTT
rules. Three delivery modes exist: at once (the default); `--once`, which is removed after its first
delivery is acknowledged; and `--batch <interval>`, which collects lines and delivers them together at the
next multiple of the interval under a header `[batch] n=<k> since <instant>`. `--at` is gone: a promise with a
deadline is a `duty add`. An `--at` entry in an old set file is listed, droppable and never fired.

**Connect.** `run` uses one MQTT connection with the client id `spira-sub-<name>`. On connect it subscribes
to its own presence topic, `publisher/+` and every filter (QoS 1), then publishes `up`. Because the broker
sends retained values before live ones, the echo of that `up` marks the end of the retained burst. If the
broker kept its retained state the set is now in sync; if the broker started empty, `run` notes that every
standing value will arrive again as publishers reconnect.

**What counts as news.** A retained (state) value is delivered only when the digest of its identity fields
differs from the digest last delivered for that topic and subscription; null fields are dropped first. This
is what makes a reconnect or a publisher's republish silent. Chatter has no previous value, so it is
de-duplicated only across overlapping filters. A cleared topic forgets its digest. `run` never delivers its
own reading topic.

**The line.** A delivery reads `[sub:<id>] <topic> k=v k=v — <note>`, fields in payload order, control
characters flattened to spaces so one delivery is one line.

**Readers and acknowledgement.** A reader attaches over the control socket. `follow` is an observer: it sees
lines and spends nothing. A `channel` (or `receive`) reader is the *acking reader*, and there is only one at
a time; a newer one displaces the older, which is sent `{"superseded":true}` and does not come back. Each
delivery to the acking reader is a JSON line `{seq, subs, text}` and stays owed until the reader answers
`ack` with that `seq`. Only an ack spends a `--once` or a batch, and only an ack records a digest
as delivered. An unacknowledged line is sent again after five seconds. Sequence numbers start from the
clock, so a restarted `run` never reuses one.

**Reading state.** `run` publishes whether its session is taking what it is sent: `reading` while acks
arrive, `unconfirmed` once a line has waited fifteen minutes, `gone` when no acking reader is attached.
Other components read this topic to decide whether the Concierge can be reached this way.

**Session change.** The acking reader names the session it feeds. When that changes (the session was cleared
or replaced) `run` forgets the delivered digests of the families whose publishers declare that their retained
values are cleared when the thing ends: the new session is told what is open. A family that keeps ended
values retained (`bead/+/state`, `pr/#`, `issue/#`) keeps its digests, and a value of it that changes later is
news. A family whose kind no publisher declared, or whose publishers declared different kinds, is replayed whole,
as before; `list` says `undeclared`, or `conflicting` with each publisher and its kind. A publisher declares a kind in the
topic record with `Publisher::ended_values`.
`spira-sub adopt --as <name> <session-id>` puts the
saved session right without that replay: when the session record names `<session-id>`, the delivered digests
count as given to it, none is taken back and nothing is delivered. It refuses any other id.

**Publishers going away.** `run` reads from the lifecycle store the record of topic families and which
*resident* (long-lived) publishers feed each. When `publisher/<name>` for a resident publisher of a watched
family turns `gone` and stays so for `SPIRA_SUB_GONE_GRACE_SECS`, the subscriptions that depend on it get
`[publisher] <topic> <fields> — blinds <ids>`. Its return is told the same way.

**The channel.** `spira-sub channel` speaks JSON-RPC on standard input and output as an MCP server. Inside
the Concierge it declares the experimental capability `claude/channel` and sends each delivery as a
`notifications/claude/channel` notification with the line as content and `{seq, sub}` as metadata. It does
not ack on send. It acks when the session's transcript file contains the row for that `seq`: a user row
whose origin is this plugin's channel, or a queued-command attachment. The transcript is found from
`<run>/concierge-session` (session id, then working directory) under `SPIRA_TOKEN_PROJECTS`, and is watched
with inotify only while something is unacknowledged. Outside the Concierge the server answers the protocol
but declares no channel and takes no delivery.

**Mail.** When an acknowledged delivery was on `mail/<mailbox>/<id>` and the mailbox is listed in
`SPIRA_MAIL_READERS`, `run` marks that message seen in the maildir. Being told about a message through the
channel therefore counts as reading it.

## How it fails

| Trigger | What is seen | What clears it |
|---|---|---|
| `run` is not up | short verbs exit 1 with the socket error; `follow` and `channel` wait for it | the unit restarting |
| malformed filter | exit 2 before `run` is contacted | a valid MQTT filter |
| unknown id on `set` or `drop` | exit 2 | `list` shows the ids |
| a second `run` with the same name | exit 1; the lock is held | stop the other one |
| broker down | `list` shows `broker DOWN`; standing subscriptions are kept and resubscribed on reconnect | the broker starting |
| reader not acking | lines repeat every five seconds; reading state turns `unconfirmed` after fifteen minutes | the session reading, or a new reader attaching |
| reader superseded | the older reader receives `{"superseded":true}` and stays detached | nothing; it is by design |
| topic record unreadable | publisher-gone lines are not produced; a warning accompanies `add` | the store answering |
| `channel` outside the Concierge | a note on standard error; no deliveries | start it from the Concierge |

## How it is tested

Unit tests cover `core` (news detection, batching, once and at, session change, publisher going), the
protocol, the MCP exchange and transcript row recognition, with a virtual clock. `tests/broker.rs` (feature
`integration`) runs the real program against a real broker with a stand-in for the store's topic record and
fixture transcript rows. No test drives a real Claude Code client; the channel is exercised with scripted
JSON-RPC.
