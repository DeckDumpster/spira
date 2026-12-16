# bead

`bead` is the filing tool: the program that creates and amends beads (work items) under the filing
contract. The contract is the set of rules a bead must meet to enter the graph: it names a persona and a
repository, it carries that persona's lane labels and no hand-set ones, it does not break a statute, and
for a builder it has a build spec and came from a reviewed draft. The crate exists so those rules live in
one place and apply to every writer. The operator's session and the scheduler call the `bead` program
(through the `spira/bead.sh` wrapper); `spira-lc`, `work`'s broker, `mail`, `rule`, intake and landing link
the library. It writes content through the content door of `spira-lc` and creates the lifecycle row beside
it.

## Interface

Programs: `bead`, and `bdsim`, a test stand-in that answers bead-store subcommands from a fixture file.
`spira/bead.sh` loads the config and executes `bead --home <dir>`, exiting 75 when `bead` is not installed.

| Verb | What it does |
|---|---|
| `file "<title>" --for <persona> --repo <name> [--priority N] [--body-file F] [--express] [--anew] [--depends-on <id>]… [--stack-after <id>] [--parent <id>] [--drafted-by <request>] [--target …] [--json]` | Files a work bead for a persona. With `--drafted-by` and no `--body-file`, the body is the request's last draft of the title, through its `Open:` line. |
| `file "<title>" --kind <kind> [--repo <name>] [--part N]` | Files a non-work bead (a question, an incident, a proposal). |
| `decline-draft --request <id> --title "<t>" --reason "<why>"`, `withdraw-decline …` (same flags) | Records that a request's draft is not filed, or withdraws that record, each noted on the request. A declined draft is refused by `file` and `amend --replace`. Once a request has no title left to apply, file or decline, whichever step settled it releases every item its review still holds (`bead::settle`); `spira-lc skuld-apply <request>` finishes a release that failed. |
| `owed-done --request <id> --title "<t>" --did "<what was done>"` | Records on the request that the steps a draft or replacement owes before filing (its `Before filing: <what>; by <who>` lines) are done, and by whom, and notes it. Until then `file` and `amend --replace` refuse the draft (exit 2, naming the steps and this command), and Spira neither files nor applies it. The record covers the lines as they read; other lines hold the draft again. A blank `--did`, a title the request does not hold, or a draft with no such line is refused and nothing is written. |
| `backfill-drafted-by --filed-before <ISO>` | Sets the drafting-request field (`drafted_by`, which `file --drafted-by` writes) on every open item filed before that time, from the `filed` entry its request holds; an item that has it is left alone. Run once, at the release's activation time, before the first `bias set` that names a `request:` rule. |
| `file … --submitted --tip <sha>` | Files a work bead already SUBMITTED, creating its branch at the tip. |
| `pilgrimage <design-file> --repo <name> --after <build-id>… [--priority N]` | Files a design's pilgrimage bead, blocked by the build beads. |
| `amend <id> [--note …] [--priority N] [--body-file F --replace \| --append-body F] [--express]` | Changes a bead that is not being worked. |
| `amend <id> --live --note … \| --append-body F [--ack-within <dur>]` | Sends an amendment to the dwarf working the bead. |
| `amend <id> --ack <amend-id> --accept \| --decline "<why>"`, `amend --enforce <amend-id>` | Records the dwarf's answer; enforces an unanswered amendment. |
| `label add\|remove <id> <label>` | Changes a label, refusing lane labels. |
| `drop <id> --reason <text>` | Retires a bead. |
| `dep add\|remove <id> <dep> [--type …]`, `dep epic-edges`, `dep convert` | Dependency edges. |
| `lint [--all \| <id>…]`, `contract` | Checks beads against the contract; prints the contract. |
| `event <kind> <target\|-> <title> [detail]` | Records a rate-limited operational event. |
| `czar-fence <class>` | Exit 0 act, 1 shadow, 2 otherwise, for a class of escalation. |

Library modules: `guard` (the write guards the content door applies), `filing`, `bdq` (argument
classifiers), `claimdesc` (the description hash a claim records), `door`, `lc`, `event`, `identity`,
`statute`. Config keys read include the repository map, `SPIRA_SCOPE_LABEL`, `SPIRA_ASK_LABEL`,
`SPIRA_RUN`, the statute guard registry and the identity registry; overrides `SPIRA_BEAD_LANE_OVERRIDE`
and `SPIRA_BDQ_STATE_WRITE`.

## State it owns

| Path or record | Format |
|---|---|
| Bead content rows | Written through the content door; the store is owned by `spira-lc`. |
| `<run>/events.log` and `<run>/events/<key>` | One line per event; the key files hold the last time each event fired, for rate limiting. |
| `<mail>/dwarf-<bead>/amend/am-*.json` | A pending live amendment for a working dwarf. |
| `refs/heads/spira/<id>` | Created only by `file --submitted`. |

## How it works

**Filing.** `file` resolves the persona's rune and reads its labels, so the bead is labelled for exactly
one lane plus `repo:<name>`. It then runs the guards in order and stops at the first refusal:

1. The repository must be in the repository map, and the persona must be admitted to that repository's
   lanes.
2. The identity guard: text for one repository may not carry terms the identity registry assigns to
   another.
3. The statute guard: each registry row is a slug, an action (`refuse`, `show` or `plan`) and a pattern; a
   `refuse` match stops the write, and an unreadable registry refuses everything.
4. A persona whose rune sets `RUNE_REQUIRES_BUILD_SPEC` needs a `## Build` heading with content.
5. A persona whose rune sets `RUNE_REQUIRES_SKULD` needs `--drafted-by <request>`, and the body must match
   the text under `### Draft: <title>` in that request's notes exactly; with no `--body-file` the body is
   taken from the request: the last draft of that title, through its `Open:` line. The fence binds a filing made by
   the Concierge session (`SPIRA_CONCIERGE=1`), except one whose parent process is `rule`. No steward
   verdict is asked of a draft. A steward session (`SPIRA_RUNE=steward`)
   files nothing.
6. A `Depends:` line in the body must agree with the `--depends-on` flags, and each named bead must exist. A reference to an issue or request (`drafts::depends`) stands for the items `spira-lc skuld-depends` resolves it to; one not yet resolved is refused.

The repository map is read through `spira-config`'s parser, so the lane vocabulary has one spelling. A map
that parser cannot read in full (for example one row naming an unknown lane) is treated as an empty map,
and every `--repo` is then refused as not in the map. A bead filed with `--parent` does not inherit the
parent's labels: the label set `file` computed is already complete, and a parent's `branch:` label must not
reach the child.

Filing writes the content row in the planning store, then the lifecycle row in the control store with
`spira-lc create-bead`. The row is born `OPEN`, which no dwarf can claim. `bead file` then writes the
bead's `blocks` edges and calls `spira-lc promote-filed`, which moves the row to `READY`; a failed edge
leaves the row `OPEN`, and the scheduler's `bead-sweep` task promotes a row left that way. With
`--submitted --tip <sha>` the row is born `SUBMITTED` instead and is not promoted. `spira-lc create-bead
--ready` creates a row directly in `READY`; `bead file` does not use it, and names it as the repair when
its own row write failed. The content write and the row write are keyed by a request id so a retry after a
lost reply does not file twice. Express is a lifecycle property, not a label.

**Retries.** Before it creates, `file` reads the items that could be this filing's own: the same title,
labels and type, the same drafting request for a drafted filing, created within
`SPIRA_BEAD_FILE_RETRY_WINDOW_SECS`, whether their content row is open or closed, insights included. State
is the lifecycle row's; an item with no row has no state and counts as live. A live item holding the body
this filing sends (or any body, when the filing gives none) is a retry: `file` completes it, prints its id
and says on stderr that nothing new was created. An insight holding the body is a retry too. Any other
match refuses the filing: a finished item whatever its body, or a live one holding another body. A refusal
writes nothing to the item or its drafting request. If the items, or the state of one, cannot be read,
nothing is created and `file` exits 75. `--anew` skips the lookup and files an item of its own, which only
that filing's own resends can answer; `issue-match file --again` uses it.

**Amending.** A bead no dwarf holds is edited in place. A bead under a live session cannot be: `--live`
writes an amendment file into the dwarf's mailbox, and the session's `dwarf-amend-block.sh` hook blocks
every tool call until it answers with `work ack`. `--enforce` handles an amendment whose acknowledgement
window passed.

**Write guards.** `guard` is what the content door runs before any content write, whoever the caller is.
`guard::write` applies them in a fixed order and stops at the first refusal, each with exit 1:

1. The create-time fences, on a creating verb only: a `repo:` label the repository map does not hold (the
   refusal names every valid key); an ask without a question, a `Default:` line and a `Class:` line; and a
   title or description containing `DELETE FROM schema_migrations`, which nothing overrides.
2. The ask-label fence: adding the ask label with `label add` or `update` is refused, because an ask is
   created whole through the shape check above.
3. The state-verb fence: `close`, `reopen`, `defer`, `undefer` and a status-moving `update` are refused,
   because a bead's state is its lifecycle row's. `SPIRA_BDQ_STATE_WRITE=<reason>` admits the write and the
   override is logged.
4. The czar fence: a czar session with an escalation class set may reopen a bead, or update or close any
   bead but its own trigger, only while that class's stage (`SPIRA_CZAR_STAGE_<CLASS>`) reads `act`. An
   unset stage is `shadow`.
5. The claimed-description check: an `update` that edits the title or description of a bead a dwarf holds
   is refused without `--force-claimed "<reason>"`, because the holder read the bead once, at claim.

**Dependency edges.** `dep add` with a `blocks` type reads the target first. An epic closes only when its
children close and an incident re-arms on every recurrence, so a `blocks` edge onto either could never be
satisfied and is refused. When the dependent is itself an incident, a successful `blocks` edge also moves
the incident registry rows naming it to the bead it now waits on.

**Lint.** `lint` reads the named beads (or all of them) through the content door and prints one line per
defect: a bead it could not read; a work bead with no `repo:` label; a bead awaiting dispatch (its
lifecycle row is claimable) that carries no rune's lane label and not the no-loop label; a `branch:` label
that names another bead; a `blocks` edge from an ask onto an ask, or from anything onto an incident; a
builder bead awaiting dispatch with no build spec; and an open incident whose open remedy is linked only
as related. It prints `bead: <n> bead(s) checked, ok` when there is none.

**Events.** `event` appends one tab-separated line (UTC time, `kind:`, `target:`, title, optional detail)
to `<run>/events.log`. It writes at most one line per kind and target per `SPIRA_EVENT_COOLDOWN` seconds
(default 3600). A repeat inside the window only increments a count in the key file, and the next line the
window allows carries `(+N more since HH:MMZ)`. The window is measured from the last line written, not from
the last suppressed repeat. The cooldown decision takes its time from `SPIRA_NOW` when set; the logged
timestamp is always the wall clock. Key files older than twice the window are pruned on each call.

## How it fails

| Trigger | Printed | Exit | Clears with |
|---|---|---|---|
| No title | `bead: title required` | 2 | Give a title. |
| Unknown option or kind | `bead: unknown option: <o>`, `bead: unknown kind: <k>` | 2 | Correct the call. |
| `--kind` with `--for` | `bead: --kind and --for are mutually exclusive` | 2 | Use one. |
| Work bead without persona or repository | `bead: --for <persona> required`, `bead: --repo <name> required` | 2 | Supply the flag. |
| Repository not in the map | `bead: repo:<r> is not in the repo map; valid keys: <list>` | 2 | Use a mapped name. |
| Kind lookup could not run | `bead: cannot look up kind <k>: <observed> — the lookup did not run to an answer; retry` | 75 | Retry; if it repeats, run `<home>/schema.sh type-of <k>` and read its stderr. |
| Unknown persona, or one without lane labels | `bead: no such persona: <p>`, `bead: persona <p> has no partition labels` | 2 | Name an existing rune. |
| Lane not admitted | `bead: repo:<r> does not admit lane <l> — refused by …`, then `bead: override: SPIRA_BEAD_LANE_OVERRIDE=1` | 2 | File for an admitted lane, or set the override. |
| Identity guard | `bead: refusing: this bead is for repo:<r> but carries another repo's identity terms:` and the terms | 2 | Remove the terms or change the repository. |
| `schema.sh name <key>` or `schema.sh kinds` cannot run (spawn error, non-zero exit, deadline kill, signal) | `bead: cannot read schema name <key>: <schema.sh> name <key>: <observation>: <stderr>; retry`, `bead: cannot list kinds: …; retry` | 75 | Retry once schema.sh runs. |
| Statute registry unreadable | `bead: refusing: cannot read the statute registry <path>: <error>` | 2 | Restore the registry. |
| No draft | `a builder bead the Concierge files needs --drafted-by <request-id>: …` | 2 | Get a Skuld draft and file its text. |
| Filing by a steward | `bead: refusing: a steward session cannot file work; …` | 2 | `work verdict`, or `work note`. |
| Declined draft | `bead: refusing: <request> records draft "<title>" declined: <why>; …` | 2 | A new Skuld request, or `withdraw-decline`. |
| Step owed before filing | `bead: refusing: draft "<title>" on <request> is held before filing: <what>, by <who>; once it is done, record it: bead.sh owed-done …` | 2 | Do the step, then run the command named. |
| Draft request missing | `--drafted-by <id>: no such bead; get a draft or review: …` | 2 | Name the request. |
| `Depends:` line disagrees with flags | `bead: refusing: <why>` | 2 | Make the two agree. |
| `--depends-on` names nothing | `bead: --depends-on <id>: no such bead` | 2 | Name an existing bead. |
| `--submitted` without a tip | `bead: --submitted requires --tip <sha>: the lifecycle row is created SUBMITTED at that tip, so no claimable READY window exists` | 2 | Pass `--tip`. |
| Proposal without a part | `bead: refusing: a law proposal is filed into a Part of the code. Pass --part <n>; the Parts are:` and the list | 2 | Pass `--part`. |
| The item holding the title is finished, or holds another body | `bead: file: refusing: <id>, in state <S>, already holds the title "<t>" and is finished` (or `holds another body`); `nothing was created and the body given was not recorded anywhere`, then the way on: `issue-match file --again`, `bead.sh amend <id> [--live] --append-body <file>`, or a new title. Nothing on stdout | 2 | Run the command named. |
| The items holding the title, or the state of one, cannot be read | `bead: file: cannot read …` or `cannot tell what state <id> is in …; nothing was created; retry` | 75 | Retry. |
| Content written, lifecycle row not | `bead: file: <id> filed but its lifecycle row was not created: <error>; … Repair: spira-lc create-bead <id> --ready` | 1 | Run the named repair. |
| Hand-set lane label | `bead: label <verb>: refusing — <label> is a partition label; …` | 1 | Let `--for` choose labels. |
| `amend --body-file` without `--replace` | `bead: amend: --body-file REPLACES the description of <id>; pass --replace to do that, or --append-body F …` | 2 | Choose one. |
| `amend --ack` of an unknown amendment | `bead: amend: no amendment <id>` | 1 | Use the id from the mailbox file. |
| `dep add` of a `blocks` edge onto an epic or an incident | `bead: dep add: refusing — <dep> is an epic, …` or `… carries the <incident> label and can never finish …` | 1 | Use a parent-child edge for an epic, a related edge for an incident. |
| `dep add --file` | `bead: dep add: --file bulk wiring is not wrapped; …` | 2 | Add each edge separately. |
| `lint` finds defects | One line per defect on stderr | 1 | Fix each bead named. |
| `event` with an empty kind or title, an uncreatable `<run>/events`, or an unwritable log | Nothing, or `spira_event: cannot write <path>: <error>` | 1 | Supply both; fix the directory. |
| `event` with `SPIRA_RUN` unset or empty | `spira_event: SPIRA_RUN resolved empty — refusing rather than drop the event` | 2 | Run under the loaded config. |
| `dep convert` on a non-epic | `bead: dep convert: refusing — <id> is not an epic` | 1 | Name an epic. |
| Store client cannot be built | `bead: <error>` | 90 | Fix the socket configuration. |
| `czar-fence` in shadow | `czar-fence: <class> is shadow — mutation refused (SPIRA_CZAR_STAGE_<CLASS>=act to enable)` | 1 | Set the stage to `act`. |
| `czar-fence` with an unknown stage | `czar-fence: unknown stage <s> in SPIRA_CZAR_STAGE_<CLASS> (shadow or act)` | 2 | Fix the key. |

## How it is tested

Unit tests run with thread-local seams for the door and git, so each guard, the two-write filing, the
amendment protocol and argument parsing are tested without a store. `tests/door_contract.rs` pins the
argv the crate sends to the content door. `tests/no_fork_edges.rs` checks which programs the crate may
start. `bdsim` and `tests/fixtures/bdsim.rs` supply canned store answers to this and other crates' tests.

See also [the group document](../docs/components/dwarves-and-work.md).
