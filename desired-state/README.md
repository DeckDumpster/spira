# desired-state

`desired-state` (package `spira-desired-state`) defines what the host is supposed to look like and the
schema of the documents components exchange about it. It solves two problems. First, desired values need
one typed, versioned home instead of being scattered through code: producers write fragments, the composer
merges them into one composite, and readers such as the reconciler load it. Second, the goodput loop needs
a contract for what a component publishes about itself (a section) and for a corrective step against it (an
intent), so that the store can refuse a malformed write whoever sends it. The crate builds the `spira`
program and is linked by the reconciler family, the store (`spira-lc`), and every section owner (`sentinel`,
`watchtower`, `incident`, `gate`, `groomer`, `round-vm`).

## Interface

Program `spira`:

| Verb | Purpose |
|---|---|
| `apply <document>` | Install one fragment as the host's whole desired state. |
| `compose [<fragment>...]` | Merge fragments and materialise the composite. With no arguments, merges every `*.toml` in `SPIRA_DESIRED_FRAGMENTS_DIR`, sorted by name. |
| `schema` | Print the JSON Schema every resource spec validates against (checked in as `schema/resources.schema.json`). |

All three exit 0 on success and 1 on any refusal, with the reason on stderr prefixed `spira:`.

Config keys: `SPIRA_DESIRED_DIR` (where the composite lives), `SPIRA_DESIRED_FRAGMENTS_DIR`,
`SPIRA_METRICS_ENDPOINT`.

Library modules:

| Module | Contents |
|---|---|
| `resource` | The resource kinds a fragment may carry: `Fleet`, `Units`, `Store`, `Cockpit`, `Release`, `Queue`, `Flow`, `Disk`. `API_VERSION` is `spira/v1`. |
| `producer` | `Fragment` and `Provenance`; `parse_fragment`. |
| `compose` | `compose`, `Composite`, `ComposeError`, `section_specs`, `publish_specs`. |
| `store` | `FsStore`, `default_dir`, `MaterializeOutcome`, RFC 3339 helpers. |
| `section` | `Section`, `Status`, `Condition`, `Flow`, `Distance`, `Action`, `ActionClass`, `admit`, `admit_publish`, `freshness`, `caught_up`, and the store key constants. |
| `sections` | The registry of section kinds and each kind's typed spec and status. |
| `distance` | The expression grammar for a section's distance. |
| `intent` | `Intent`, `Ack`, `Judgement`, `intent_key`, `admit_put`. |

Registered section kinds and their owners:

| Kind | Published by | Actions |
|---|---|---|
| `Lifecycle` | the lifecycle store | none; goodput ratio and rate |
| `DwarfFleet` | the sentinel's call pass | step the live-dwarf ceiling up or down by one |
| `Host` | `watchtower` | shed or restore one gate slot; reap stale build output |
| `Alarms` | `incident` | re-send one failed alarm |
| `Gate` | the gate worker | none |
| `VmPool` | `round-vm` | none |
| `Supply` | the groomer | none |
| `Probe` | nothing; used by conformance tests | exercises every schema rule |

`examples/` holds the canonical default fragment (`default.toml`) and one fragment per section kind.

## State it owns

Under `SPIRA_DESIRED_DIR`:

- `versions/<six-digit number>.toml`: one file per materialised version of the composite, with the
  provenance of the fragments that produced it.
- `current`: a pointer to the latest version.

A new version is written only when the composite's content hash changes.

The crate also defines, but does not store, these lifecycle-store key spaces: `telemetry/sections/<Kind>/<name>`
for sections (kept seven days), `intents/<Kind>/<name>/<id>` for intents (kept 48 hours),
`telemetry/reconciler/pass`, `telemetry/reconciler/passes/<n>` (kept a day) and
`telemetry/reconciler/standby`.

## How it works

A fragment is a TOML file with a `[producer]` table (producer name, version, time) and a list of
`[[resources]]`, each with `apiVersion`, `kind`, `metadata.name` and `spec`, in the style of Kubernetes
manifests. Every spec type denies unknown fields, so a misspelt setting is an error rather than a value
nobody reads.

`compose` merges fragments into a `Composite`. It refuses the whole compose, not only the offending
resource, on an unknown kind, an unsupported `apiVersion`, an invalid spec, or one `(kind, name)` claimed by
two producers. It never picks a winner. `apply` is the same composer handed exactly one fragment.

`FsStore` materialises the composite: it compares the content hash with the latest version and writes a new
numbered version and updates `current` only on change. `read_current` re-parses the stored composite
against the present schema, so a reader on a newer binary sees the same refusal a fresh compose would give.
After materialising, the program sends each section spec in the composite to the store with
`spira-lc section apply-spec --actor compose`, body on stdin, bounded by the lifecycle call deadline, and
prints how many were published.

A section follows the same object model plus three fields of its own. `flow` names the terms it consumes
and produces. `distance` is an expression over the section's own numeric status fields, in a closed grammar:
numbers, field names, `+ - * /`, `max`, `min` and parentheses, so it cannot reach outside the section.
`actions` are the levers the reconciler may pull, each with a class (`Local`, `CapacityRaise`,
`CapacityLower`, `Destructive`), a closed-form step (`+N`, `-N`, `N% fewer|more` with N at most 25, or
`one <thing>`), the status field it moves, an expected effect and a horizon.

`section::admit` is the schema every write passes: the kind must be registered, spec and status must fit
the kind's types, conditions must be among those the kind declares, the distance must parse over declared
numeric fields, and a section with actions may not use a window longer than an hour. `admit_publish` adds
that an owner's publish states when it observed and how long that stays good. `freshness` is the one rule
readers use: fresh while `now - observedAt <= max_age`. The store keeps the `observedAt` of a publish
that moves nothing else in memory and commits nothing, so an owner keeps an unchanged section fresh by
republishing it. An owner whose `target_latency` is within five minutes is heard again that soon after a
restart, so its stored copy is rewritten only to renew its TTL; a slower one's also past half its `max_age`.

An intent is a reconciler step stored at its own key, never inside a section, so an operator's spec apply
cannot overwrite it. The reconciler writes it with the lock token, the target section's owner acknowledges
it once (applied or refused, after comparing the knob with the intent's `from`), and the reconciler later
writes its judgement. `admit_put` enforces this shape.

## How it fails

- Unreadable or unparsable fragment: `spira: <path>: <error>`, exit 1.
- Compose conflict or invalid resource: one `spira: refused: <error>` line per problem, exit 1; nothing is
  written.
- `compose` with no arguments and no fragments in the directory: an error naming the directory, exit 1.
- `SPIRA_DESIRED_DIR` does not resolve: a refusal naming the key.
- Publishing section specs fails or passes its deadline: `spira: publishing section specs: <error>`, exit 1.
  The composite version is already written; running the verb again republishes.
- An unknown verb prints the usage and exits 1.
- A section or intent write that breaks the schema returns a `Refusal` naming the field, the rule and a
  short code; the store returns it to the writer.

## How it is tested

Unit tests cover resource parsing and schema generation, the composer's refusals with synthetic fragments,
`FsStore` in a `testkit` temp directory, the distance grammar, step parsing, admission (`section/tests.rs`)
and each section kind's typed spec and status. The example fragments are parsed by tests so they cannot
drift from the schema. The `spira` program itself has no test target (`test = false`); its publish step
against a live store is not covered here.
