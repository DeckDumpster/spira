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
| `file "<title>" --for <persona> --repo <name> [--priority N] [--body-file F] [--express] [--depends-on <id>]… [--stack-after <id>] [--parent <id>] [--drafted-by <request>] [--target …] [--json]` | Files a work bead for a persona. |
| `file "<title>" --kind <kind> [--repo <name>] [--part N]` | Files a non-work bead (a question, an incident, a proposal). |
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
| `judge-create <labels> [type]` | Says whether a creation with these labels would be admitted. |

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
   the text under `### Draft: <title>` in that request's notes exactly.
6. A `Depends:` line in the body must agree with the `--depends-on` flags, and each named bead must exist.

Filing writes the content row in the planning store, then the lifecycle row in the control store with
`spira-lc create-bead`. The row is born `OPEN`, which no dwarf can claim. `bead file` then writes the
bead's `blocks` edges and calls `spira-lc promote-filed`, which moves the row to `READY`; a failed edge
leaves the row `OPEN`, and the scheduler's `bead-sweep` task promotes a row left that way. With
`--submitted --tip <sha>` the row is born `SUBMITTED` instead and is not promoted. `spira-lc create-bead
--ready` creates a row directly in `READY`; `bead file` does not use it, and names it as the repair when
its own row write failed. The content write and the row write are keyed by a request id so a retry after a
lost reply does not file twice. Express is a lifecycle property, not a label.

**Amending.** A bead no dwarf holds is edited in place. A bead under a live session cannot be: `--live`
writes an amendment file into the dwarf's mailbox, and the session's `dwarf-amend-block.sh` hook blocks
every tool call until it answers with `work ack`. `--enforce` handles an amendment whose acknowledgement
window passed.

**Write guards.** `guard` is what the content door runs before any content write, whoever the caller is:
the creation fences above, a refusal to change the description of a claimed bead without
`--force-claimed`, a refusal to add the ask label except through the mail tool, and a refusal of
state-changing verbs, which belong to the lifecycle machine.

## How it fails

| Trigger | Printed | Exit | Clears with |
|---|---|---|---|
| No title | `bead: title required` | 2 | Give a title. |
| Unknown option or kind | `bead: unknown option: <o>`, `bead: unknown kind: <k>` | 2 | Correct the call. |
| `--kind` with `--for` | `bead: --kind and --for are mutually exclusive` | 2 | Use one. |
| Work bead without persona or repository | `bead: --for <persona> required`, `bead: --repo <name> required` | 2 | Supply the flag. |
| Repository not in the map | `bead: repo:<r> is not in the repo map; valid keys: <list>` | 2 | Use a mapped name. |
| Unknown persona, or one without lane labels | `bead: no such persona: <p>`, `bead: persona <p> has no partition labels` | 2 | Name an existing rune. |
| Lane not admitted | `bead: repo:<r> does not admit lane <l> — refused by …`, then `bead: override: SPIRA_BEAD_LANE_OVERRIDE=1` | 2 | File for an admitted lane, or set the override. |
| Identity guard | `bead: refusing: this bead is for repo:<r> but carries another repo's identity terms:` and the terms | 2 | Remove the terms or change the repository. |
| Statute registry unreadable | `bead: refusing: cannot read the statute registry <path>: <error>` | 2 | Restore the registry. |
| No draft | `a builder bead the Concierge files needs --drafted-by <request-id>: …` | 2 | Get a Skuld draft and file its text. |
| Draft request missing | `--drafted-by <id>: no such bead; get a draft or review: …` | 2 | Name the request. |
| `Depends:` line disagrees with flags | `bead: refusing: <why>` | 2 | Make the two agree. |
| `--depends-on` names nothing | `bead: --depends-on <id>: no such bead` | 2 | Name an existing bead. |
| `--submitted` without a tip | `bead: --submitted requires --tip <sha>: the lifecycle row is created SUBMITTED at that tip, so no claimable READY window exists` | 2 | Pass `--tip`. |
| Proposal without a part | `bead: refusing: a law proposal is filed into a Part of the code. Pass --part <n>; the Parts are:` and the list | 2 | Pass `--part`. |
| Content written, lifecycle row not | `bead: file: <id> filed but its lifecycle row was not created: <error>; … Repair: spira-lc create-bead <id> --ready` | 1 | Run the named repair. |
| Hand-set lane label | `bead: label <verb>: refusing — <label> is a partition label; …` | 1 | Let `--for` choose labels. |
| `amend --body-file` without `--replace` | `bead: amend: --body-file REPLACES the description of <id>; pass --replace to do that, or --append-body F …` | 2 | Choose one. |
| `amend --ack` of an unknown amendment | `bead: amend: no amendment <id>` | 1 | Use the id from the mailbox file. |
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
