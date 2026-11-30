# spira-lc — DESIGN

The lifecycle machine's CLI and system service. The transition tables are the `lifecycle`
crate (pure); this binary is the I/O around them. This document starts with sp-arpjt, which
moved the three shell libraries every harness caller sourced — `lc.sh`, `lc-delivery.sh`,
`lifecycle-cert.sh` (615 lines) — into it as **caller verbs**.

## 1. Intent

One place where "apply this lifecycle event on behalf of a caller" is implemented, typed,
and switched. Before sp-arpjt that was three sourced bash libraries that each re-parsed
`spira-lc show` JSON with inline python, spelled event JSON by hand, and each had its own
copy of the on/off switch — and a caller that had not sourced the right one silently had
no lifecycle writes at all (dwarf's `lc_hold` answered "command not found" for as long as
it existed).

## 2. Contract

**Primitives** (unchanged; what the `serve` daemon answers): `show`, `list`, `history`,
`event`, the cutover verbs, `classify`, `work`, `serve`. Exit codes on `event`: 0 applied,
3 refused, 2 cannot tell.

**`topics [--limit N] [--after <family>]`** lists the topic families ever published on the
broker as `{"topics": [<record>…], "next": <family|null>}`, in family order and paged in the
store (default 2000, at most 10000; `next` is the `--after` of the next page). A record is
`family` (`spira_pub::topics::family`), `retained` (the last publish's flag), `mixed` (both flags
seen), `first_seen` and `last_seen` (ms), and the `publishers` and `resident` names stamped as
the MQTT 5 user properties `spira-publisher` and `spira-resident: true` (sorted, at most 16
each). Only the topic tap in `serve` writes it, at `topics/<family>`, at most once per flush
interval, so a listing can trail the broker by that long; a publish made while the tap is not
subscribed is not recorded, and neither is a retained value the broker already held then. There
is no verb that creates, changes or deletes a record. A record is written again only when something
in it other than `last_seen` changes, or `last_seen` is at least an hour (`LAST_SEEN_RESOLUTION`)
newer than the one last written, so a listed `last_seen` can trail the last publish by up to that
long. 0 done · 2 cannot tell.

**`admin-create-beads --prefix P --host H --port N --database D`** creates the beads store on
that server from `beads-schema.sql`, the schema's source: the database, its tables and views,
`issue_prefix`, one Dolt commit, then `<SPIRA_DB>/.beads/metadata.json`, written last. It runs in
the caller's process. A database that already holds the whole store under that prefix is success
and is not touched (a missing `metadata.json` is written). A database holding only part of one,
another prefix, or a `metadata.json` naming another database is refused by name (3). A database
that is absent or holds no table is created into, announced on stderr first
(`spira_store::lifecycle_row::CREATING_BEADS_DATABASE`): only after that line may a caller drop
the database a failed run left. 0 done · 3 refused · 2 cannot tell.

**Caller verbs** — compositions of `show`/`list`/`event`, run client-side (callers.rs):

| verb | replaces | exit |
|---|---|---|
| `hold <id> <poison\|ask\|wait\|manual> [cause] [actor=sentinel] [--purpose <sequence\|verify>]` (`manual` requires `--purpose`; every other kind refuses it) | `lc_hold` | 0 applied · 1 no row · 2 cannot tell · 3 refused |
| `unhold <id> <kind> [actor]`, `release <id> [actor]`, `holder-dead <id> [actor]` | `lc_unhold`, `lc_release`, `lc_holderdead`/`lc_holder_dead` | same |
| `drop <id> <reason> [actor]`, `returned <id> <reason> [actor]` | `lc_drop`, `lc_returned` | same; the typed reason is `unwanted` / `batch-ejected`, the prose stays the caller's |
| `content-on-base <id> <proof> [actor=hel]` | `lc_content_on_base` | same |
| `state <id>` | `lc_show` + a state read | prints the state; 0 · 1 no row · 2 cannot tell |
| `holds <id>` · `held <id> <kind>` | `lc_holds` · `lc_held` | kinds one per line, 0 · 0 held / 1 not |
| `list-held <kind>` · `list-state <state>` · `list-all` | `lc_list_*` | `id` · `id\tlease\tholds,` · refused (3): `list-all` reads every row ever filed; read by state, by `--ids`, or by `list --bare --after <id> --limit <n>`; the others always 0 |
| `deliver pr-merged <repo> <id> <branch> <sha>` · `pr-closed <id>` · `push-delivered <id> <sha>` · `push-requeued <id> <tip>` · `push-returned <id>` | `lc_deliver_*` | 0 applied · 1 skipped (no delivery row / wrong state, logged) · 2/3 as `event`; lib.sh `log` lines on stdout |
| `certify <id> <tip> <pass\|red\|infra\|nothing> [detail] [actor=lifecycle-cert]` · `resubmit <id> <tip> [actor]` | `lc_certify` · `lc_resubmit` | 0 · 2 cannot tell · 3 refused/skipped; each outcome appended to `$SPIRA_RUN/lifecycle-cert.log` as before |
| `renew <id> <holder> <lease-until>` | `bd heartbeat` (sp-2jf0a: the dwarf's heartbeat renews its lifecycle lease) | 0 renewed · 1 not this holder's WORKING row · 2 cannot tell · 3 refused (race, or a deadline that does not advance); the machine refuses a non-holder with `NotHolder` |

**Two verbs release a claim or close an epic** (sp-hyo5e —
nothing in shell writes a claim, a status or a close around the machine any more):

| verb | replaces | exit |
|---|---|---|
| `unclaim <id> <actor>` | `release_own_claim`'s `lc_release_bead` + `bdq update --status open --assignee ""` | the machine's `Release` when the row is WORKING under `<actor>`, refused when another holder has it, success when the claim is already over; bd is not written (the row is the claim). 0 released · 1 another holder, or no such bead · 2 cannot tell, usage |
| `close-epic <id> <reason>` | pilgrimage.sh's `bdq close` | `bd close` through reconcile-content's writer, only for an `epic` whose children are all terminal; an epic has no lifecycle record, so none is written. reconcile-content closes any open epic once its children finish (`reconcile-epics` is its older name). 0 closed · 2 cannot tell / usage · 3 refused (not an epic, a child not terminal) |

**Two verbs touch no lifecycle state.** `content-landed <repo> <branch> <base>`
(0 base holds every change the branch makes · 1 not · 2 usage) and `close-on-land <id> [sha]` (closes a
submitted, unclosed work bead citing the sha, marks the ledger LANDED, reaps the branch through
`hel`; best-effort, always 0). The first replaces lib.sh's bash merge-tree check; the second
is what every landing path calls to close a landed bead (hel's seam directly; the queue still
through lib.sh's one-line shim until sp-du6dl), in place of the landing pass's own subcommand.

**Two verbs write only bd** (the supersede-duty handler's store half, after the row has moved):
`bd-supersede <id> <succ>` runs `bd supersede <id> --with <succ>`, refusing (3) a self-supersede or a
non-id; `bd-note <id> <text>` runs `bd note <id> <text>`, refusing an empty note. 0 done · 1 bd failed ·
2 usage · 3 refused before bd ran. Neither touches the control store.

**One verb reads a repo's publish backlog.** `unpublished <repo>` measures from the remote-tracking
ref already in the checkout (the repo's per-repo `[publish.<name>]`, else the default remote and the land ref's branch) and
never waits on the network for it: it prints `{"forge_tip","landing_tip","count","oldest_arrival"}`, where `count` is `rev-list --count`
of forge..landing and `oldest_arrival` the unix time of the first landing-ref reflog entry that
contains the oldest unpublished commit (null at 0). A tip 15 s old or more is refreshed by a detached background fetch
(one at a time, bounded at 20 s, off the call's budget); a tip 60 s old or more is answered
`"stale":true` with `forge_tip_age_secs`. Only a repo with no tip at all fetches inline, under a 2 s bound: a timeout there is
answered stale from the tip's reflog, a refusal is an error. The whole call owns a 4 s budget, under the client's 5 s. A repo that is not queue.local, publishes
nowhere, whose forge refuses the fetch or whose reflog cannot place the oldest commit is
refused (2), never answered with a zero. The publish-backlog watcher calls it over the socket.

**There is no switch.** `lifecycle_enforce` once gave every caller verb an off-answer that
touched nothing; sp-v62vn retired the off mode, so every verb reaches the machine
(tests/switch.rs proves it with a listener that counts connections). A config or environment
that still says off is refused by spira-config, naming the exit.

**CAS from the caller's own read.** Every event verb reads the row once and applies its
event under that row's `(state, version)` — a stale view is refused (3), never forced.
`certify` keeps lifecycle-cert.sh's tip invariant: WORKING/REWORK/CERTIFIED-at-another-tip
are first moved by `Submit` (REWORK has no such transition, so it is refused and the verdict
skipped — the shell's behaviour too), and the verdict lands only on SUBMITTED.
`deliver pr-merged`'s proof is `merge-tree` when the merge commit holds the branch's
content (`git_evidence::content_on_base`, the `content-landed` verb's proof), else `gh-merged`.

## 3. Decisions

- **Client-side composition, not new daemon verbs.** A daemon from an older release still
  answers a newer client; `deliver pr-merged`'s git read runs as the caller, in the caller's
  checkout, never as the service user.
- **Positional arguments mirroring the shell functions**, so every call site is a
  one-word swap (`lc_hold "$id" wait …` → `spira-lc hold "$id" wait …`) and parity is
  checkable call for call.
- **Events are built from the `lifecycle` types** (`BeadEventKind`, `HoldCause`,
  `GateRedReason`, …) and serialized, not spelled as strings — byte-identical to what the
  shell spelled (asserted), and a new variant cannot be misspelled.
- **Intended differences, named.** (1) An unparseable `show` answer is "cannot tell" (2)
  where the shell read empty fields as "no row" (1). (2) `pr-pass-branch.sh`'s delivery log
  lines lose its `landing-pass <id>:` prefix (they are spira-lc's own lines now). (3) The
  gate's certification actor is `gate` (it was `lib.sh`, the `$0` of the gate's seam).
  (4) Every lib.sh caller now reaches the machine when the switch is on, not only those that
  had sourced lc.sh (dwarf's `park_unmapped`/rapid-recur holds and the eviction-race hold
  were silent no-ops in ON mode before).
- **Transitional adapters.** `lc_certify`/`lc_resubmit` remain in lib.sh as one-line calls
  of `spira-lc certify/resubmit` for batch.sh's stale-certification sweep, whose own port
  (wave 2b) calls the verbs directly; delete them with batch.sh.
- **Tests are one file per feature.** A module's tests live in `<module>/tests/`, a shared rig
  in `tests/mod.rs` and each feature in its own file (`sections/tests/`, `serve/tests/`,
  `control/store/rounds/tests/`). A new feature adds a file and does not append to an existing
  one, plus its `mod` line in `tests/mod.rs`. Two features landing together do not conflict in a
  test file; adjacent `mod` lines can still collide, and that one-line rebase is the known limit.

## 4. Parity (sp-arpjt)

The retired libraries (local/main) and these verbs against ONE fake machine answering the
primitives over the service socket and logging every request: 40 calls × both switch
positions — every verb, every refusal and absence, every delivery exit and wrong-state
skip, every certify arm — identical exit code, stdout, primitive request sequence (so the
exact event JSON, CAS and order), final state, and certification log: 80/80.

## 5. Landstate semantics

Where the landstate ledger's facts live once its readers are deleted: `DESIGN-landstate.md`.
