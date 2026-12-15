# spira-pub

`spira-pub` is the publishing half of the harness's message bus. The bus is an MQTT 5 broker reached over a
Unix socket; a component that knows a fact (a bead changed state, a gate finished, a condition is raised)
publishes it on a named topic, and whoever cares subscribes. This crate exists so that every publisher
connects, names itself, classifies its messages and survives a broker restart in the same way. It is a
library used by the store bridge, the queue, the gate, the dwarf, the runtime and the watchers, plus a small
program for shell scripts. It calls `spira-config` for the broker's socket path and `spira-otel` for its own
metrics. The reading half is [`spira-sub`](../spira-sub/README.md).

## Interface

**Program.** `spira-pub --as <name> --topic <topic> --class <state|chatter> < payload.json` publishes one
message. The payload is one JSON value on standard input. Bare arguments are refused.

| Exit | Meaning |
|---|---|
| 0 | the broker took the message |
| 1 | not delivered: the broker is down, slow, or dropped the message |
| 2 | refused: usage, payload, config or topic is wrong; trying again cannot help |

The topic is checked before the broker is looked for, so a malformed topic is refused with the broker down.

**Library.**

| Entry point | Purpose |
|---|---|
| `Publisher::new(name)`, `from_config(name, cfg)`, `with(name, Options)` | build a publisher; nothing connects yet |
| `Publisher::resident()` | mark the publisher as long-lived, so subscribers are told when it goes |
| `Publisher::on_connect(hook)` | a hook run after every connect; it receives a `Republish` to re-send retained state |
| `Publisher::connect()` | connect now and wait for the broker |
| `Publisher::publish(class, topic, &value)` | queue one message |
| `Publisher::clear(topic)` | remove a retained value (a zero-byte retained message) |
| `Publisher::flush(deadline)` | wait until queued messages are acknowledged |
| `topics::{Class, family, filter_is_well_formed, filter_meets_family, filter_selects, identity, segment}` | topic and filter rules shared with subscribers |
| `report::{Bus, Reporter, Report, level}` | a one-shot helper for programs that publish a single condition or event |

`PubError` has the variants `Config`, `BadName`, `BadTopic`, `TooLarge`, `QueueFull`, `Unreachable`, `Timeout`
and `Undelivered`. `is_refusal()` is true for the first four.

**Config keys.** `SPIRA_RUN` and `SPIRA_BROKER_SOCKET` (the socket path, relative to the run directory),
`SPIRA_SEED` (seed for the client id's random part; empty means the operating system's),
`SPIRA_PUB_CONNECT_DEADLINE_MS` (how long a publish waits for the broker to accept its connection), and
`SPIRA_METRICS_ENDPOINT`.

**Topics.** Every publisher owns `publisher/<name>`. All other topics belong to the callers; the table of
families is in [Messaging and law](../docs/components/messaging-and-law.md).

## State it owns

The retained topic `publisher/<name>`: `{"state":"up","since_ms":…}` while connected and `{"state":"gone"}`
after. Nothing on disk.

## How it works

**Two classes of message.** `Class::State` is a fact that stays true until replaced: it is sent at QoS 1 and
retained, so a subscriber that connects later still receives the latest value. `Class::Chatter` is an event
that matters only when it happens: QoS 0, not retained. The class is the publisher's choice per message.

**Topic rules.** A publisher name is one topic level: it may not contain `/`, `+`, `#` or NUL.
`topics::segment` turns arbitrary text into a level by replacing those characters with `-`. A topic's
*family* is its shape with the variable levels replaced by `+`: the first level is kept, and any later level
that is not all lowercase letters becomes `+` (`bead/sp-1/state` belongs to `bead/+/state`).
`topics::identity` names the payload fields that decide whether two values of one topic are the same news;
for `bead/+/state` these are `state` and `at`, for every other family all fields.

**Reading retained values.** `Retained` mirrors every retained value under one filter in the reading process. It
refuses until the broker's retained burst has ended and again from the moment the broker is lost.

**One connection, one thread.** A `Publisher` owns a worker thread named `spira-pub`. The thread connects on
the first `publish` or `connect` call. Its MQTT client id is `spira-pub-<name>-<pid>-<random hex>`, so two
processes that use one name never evict each other. Messages wait in a queue of at most 1024; a payload may
be at most 256 KiB.

**Presence.** On every connect the worker first publishes the greeting on `publisher/<name>`, then runs the
`on_connect` hook. The connection carries a last will: the broker itself publishes `{"state":"gone"}` on the
same topic if the process dies. Dropping a `Publisher` publishes the same value, flushes for at most one
second and disconnects. Each message carries the MQTT user property `spira-publisher` (the name) and, for a
resident publisher, `spira-resident`.

**Reconnect without a timer.** When the connection is lost the worker does not poll. It sleeps on a wake
pipe and on `SocketWatch`, an inotify watch on the directory that holds the broker's socket; the broker
recreates its socket when it starts, which wakes the worker. A caller that asks to publish also wakes it.
After the reconnect the hook re-sends the caller's retained state, which is how values survive a broker that
restarted with an empty store. The hook runs on the worker thread; a panic in it is caught and logged.

**No retry of a message.** A message that fails is logged as
`spira-pub[<name>]: publish failed (<what>): <err>` and counted. `flush` then returns `Undelivered(n)`. The
caller decides whether the fact is worth saying again; for state the reconnect hook usually does.

**Reporter.** `Reporter` wraps a short-lived publisher for programs that are not daemons. `retain(topic,
Some(value))` publishes state and `retain(topic, None)` clears it, each with a flush of two seconds or
the publisher's connect deadline, whichever is longer.
`report(text, at)` publishes chatter on `watch/<name>/event` with the payload `{level, text, at}`; `level`
is the most urgent of the words `P0` to `P3` found in the text, and `P2` when there is none.

**Metrics.** `spira_pub_publishes`, `spira_pub_failures` (labelled by reason) and `spira_pub_queue_depth`,
all labelled by publisher, are sent from a separate thread so a slow metrics endpoint cannot delay a publish.

## How it fails

| Trigger | What the caller sees | What clears it |
|---|---|---|
| name or topic malformed | `BadName` or `BadTopic`; the program exits 2 | fix the name or topic |
| payload over 256 KiB | `TooLarge`; exit 2 | send less |
| config keys unresolvable | `Config`; exit 2 | fix the configuration |
| 1024 messages already waiting | `QueueFull` | the broker returning, or publishing less |
| broker socket absent or refusing | `Unreachable` after one second; exit 1 | the broker starting |
| broker accepted the connection but did not acknowledge in time | `Timeout`; exit 1 | a later `flush` |
| messages lost with the connection | `Undelivered(n)` from `flush`; exit 1 | publishing again |

A publisher that cannot reach the broker never blocks its caller for longer than the deadline it was given.

## How it is tested

Unit tests sit in each module and cover topic and filter rules, the queue bound, level parsing and client id
construction; none needs a broker. `tests/broker.rs` (feature `integration`) starts a real broker through
`testkit` and checks retention by class, `clear`, the last will when the process is killed, republish after
a broker restart, the queue bound, the metrics and the program's exit codes. A broker that is slow rather
than absent is covered only through the deadlines.
