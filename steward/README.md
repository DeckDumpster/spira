# steward

A product's brief, `.spira/product.md`, and the only ways it changes.

`steward brief-check <checkout>` exits 0 for a brief with the six sections **Purpose**, **Surfaces**,
**Conventions**, **How to run it**, **Rulings** and **Known departures**, each entry well formed, and every
backticked file path it names present in that tree. A failure exits 1 and prints one line per fault:
`<section>: <entry>: <what is wrong>`.

| Section | An entry is a `- ` item that |
|---|---|
| Surfaces | names, in backticks, the path that serves it and its siblings |
| Conventions | states the rule, then `example: ` a canonical path and `code: ` the shared code path |
| Rulings | carries a `YYYY-MM-DD` date and the operator's words in quotes |
| Known departures | names an item id, or reads `accepted, because ...`; it may add `still: `text` in `path`` (the departure stands while that text is in that file), which upkeep reads as the departure's own check |

`steward look <repo> <ref> <screen>... [--widths <w>,<w>...]` captures the named screens of a commit through
`testenv shots`' capture path (its `[shots]` declaration and image). `<ref>` is one of:

| `<ref>` | Kept in |
|---|---|
| `spira/<id>`, or `spira/<id>@<commit>` (a landed tip, its branch gone) | `<run>/shots/<id>/<tip>/`, with the screens captured listed in its `look` file |
| any other ref or commit of the checkout (`origin/main`, a sha) | `<run>/shots/commit.<repo>/<sha>/`, printed; it stands as no item's capture |

A screen is a Surfaces entry's label; every backticked URL path (a span starting with `/`) its entry lists
before `siblings:` is captured, each once (an entry with none there gives the ones after it). `--widths` names the pixel widths in place of the declared ones; the height is the
capture script's. Exit 1: the product did not start or a capture is missing (its last output lines are
printed and nothing is recorded); 2: could not tell; 3: refused (no brief, no `[shots]`, a malformed
`--widths`, a screen the brief does not name, listing the named ones, or one with no URL path).

`steward rule <repo> --ask <ask-id> --brief-file <path>` lands a new brief on the operator's recorded
answer, read from the fields of the ask record: state `ANSWERED` with a quote, closed either by the operator
(`SPIRA_OPERATOR_ACTOR`) or on channel `chat`, which is how a session records the words he gave in chat
(`resolve --ask <ask-id> --chat-answer ...`). The brief committed is the file's, except under **Known
departures**: the landing ref's entries are kept, and each entry of the file they lack (compared without its
number) is appended in file order, numbered from one past the highest number there. So a ruling strikes no
departure: the command names each entry it kept that the file does not list. It exits 3, filing and
committing nothing, when the ask is not answered (open, withdrawn or defaulted), was closed by anyone else
on any other channel, the brief fails the check against the landing ref's tree, or the commit would change
nothing, or any path but the brief. Otherwise it files an item of its own (as `steward-rule`), builds one
commit off the landing ref whose message quotes the ask id and the answer (for a chat answer, also saying so
and naming the session that recorded it), makes the item SUBMITTED at that commit, so no builder can claim
it, and hands `spira/<item>` to `queue submit`, which lands it by lint. Exit 2 means it could not tell; if
the landing failed, running the same command again lands the same item's ruling and files no second one (an
item that could not be made SUBMITTED is held `manual` until then). Run while it is in delivery or after it
has landed, it says so; with a brief that says more than the ruling committed it exits 3, since one answer
rules once.

`steward depart <item>` enters a departure the steward recorded on `<item>` under **Known departures**, without an ask.
The entry names the item and the brief line and reads `introduced by <item>`, so upkeep does not propose
striking it when `<item>` lands. Where the request `<item>` was drafted from, or that request's redraft origin,
is a trusted GitHub issue (`github:`), the entry and the commit name the issue as their authority; otherwise
they say it is accepted because the steward advises and never blocks. It is committed and submitted by lint
as `rule` does, on a builder item filed to carry it, once: a `steward-departure-entry` fact names the carrier and says when
its commit reached the queue. A departure recorded
after that, on a line no entry of the item yet names, gets an entry of its own. A failed landing withdraws the commit and holds the carrier (`manual`), so no builder claims it until the next
try releases it; a carrier sent back is committed again from the new landing ref, a submitted one is left as it
is, and a dropped one is replaced. Exit 3: refused, naming the exit (no departure, a brief that would fail the
check). Exit 2: could not tell. The `steward-departure` task runs it; nothing holds `<item>` for it.

`work submit` refuses any branch that changes `.spira/product.md`; `rule` is its exit.

`steward overrule <item> "<why>" [--ask <ask-id>] [--draft <title>] [--ruling-item <item-id>]` admits what
the steward returned: `<item>` is a submitted item whose tip was returned, or the Skuld request holding a
returned draft (`--draft` picks one of several). The authority is the operator's own act (a terminal on stdin
and no agent session's mark in the environment) or `--ask` of an ask they answered, under the same rule as
`rule`, whose answer says the why. It records the overrule (a `steward-overrule` fact binding the tip, or
metadata on the request binding the draft's text), after which the change pass and `bead file --drafted-by`
take it as a fits; a returned tip goes back from REWORK to SUBMITTED. The why becomes a dated entry under
Rulings, committed and landed exactly as `rule` does it, on `--ruling-item` or else on a builder item it
files for the purpose. It counts `spira_steward_overrules` by product. Exit 3: refused, naming the exit
(no standing return, an empty why, no authority, a tip or draft that has moved, a held item, a red that is
not the steward's, a brief that would fail the check). Exit 2: could not tell; if the overrule was already
recorded, running it again finishes it without recording or counting twice.

## The draft pass

When a Skuld request for a repository with a brief finishes with drafts, `work done` files a pass for the
`steward` persona. The pass records one verdict per draft with `work verdict` (`work help verdict`), kept as
metadata on the request and bound to the draft's text. `bead file --drafted-by` admits only a fits or
fits-with; a return declines the draft and files a Skuld request to draft it again. An `--express` filing
skips the draft pass; its built change is read at submit, where the brief selects it.

A request whose source is a GitHub issue the intake trusted has no draft pass: `work done` holds nothing and
`bead file --drafted-by` asks for no verdict. Where the repository has a brief, each item filed from it gets its
own pass, read at once. Its verdicts are notes on the item and hold nothing:
`fits`, `fits-with`, or `departs`, which quotes the draft's words and the brief line, is recorded as a
`steward-departure` fact and is noted on the item. `return`, `work ask` and `work blocked` are refused there:
the operator's issue takes precedence, and the departure note is the record.

## The change pass

The steward reads a built change and leaves a note. It never blocks: no landing path in any land mode reads a
steward fact, and a tip is admitted, rebased and landed the same with or without one.

A submitted tip is read when its diff touches a file the brief at that tip lists under Surfaces or Conventions
(`spira_config::change_pass`). The runtime's `steward-change` task files one pass per such tip at submit, with
the item's request, brief, diff and branch and no note of the builder's, and records each such landing.
`work verdict` takes `fits` or `departs`, on an item SUBMITTED, in a round or already LANDED. `departs` quotes
the diff and cites the brief line; it is noted on the item and recorded as a `steward-departure` fact, which
`steward depart` enters. `return` is refused, and no verdict moves the item's state. A pass that fails, stalls
or is never claimed leaves only a missing note, and a pass whose tip the item has moved off may end with none.

## Overruled returns

Every return is a fact: `steward-verdict` on a submitted tip, `steward-draft-return` on the request or item
whose draft it declined, each beginning with the tip or the draft's digest; a `steward-overrule` fact beginning with the same word overrules it. The
"Product stewards" Grafana row charts the passes, overrules, pass minutes, captures and mechanism answers.

## Keeping the brief current

The `steward-upkeep` task is woken by the `LANDED` transition of an item, in every land mode, and
checks the brief against the landing ref's new head. No landing path waits on it and its failure holds
nothing. Landings that arrive while a pass runs fold into one pass over the newest head.

- A path the brief points at that no longer resolves is an amendment, with the corrected text when the
  landing renamed it.
- A table, topic, task or verb (`steward machinery`, before and after, for Spira) or a new directory
  (other products) that Surfaces does not list is an amendment that adds an entry.
- A known departure whose fixing item landed, and whose paths are gone or whose `still: \`text\` in
  \`path\`` no longer holds, is proposed for striking.
- A ruling that points at a path the landing changed, or two rulings pointing at one path, are put to
  a steward session, which is dispatched only when the pass found a candidate. It asks nobody: the
  amendment it proposes is a note on its pass.

Each amendment is one ask to the operator carrying the whole proposed brief and a default, recorded as a
`steward-amendment` fact so a later landing does not ask it again. Accepting it is `steward rule` with
that ask. While one is open, a change to a surface it names is passed to the steward as if the brief
listed it. The "Product stewards" row shows each product's open amendments, the oldest one's age and its
broken pointers.

## machinery

`steward machinery <tables|topics|tasks|verbs|keys> [--checkout <dir>] [--lc-socket <path>] [--runtime-socket <path>] [--sub-dir <dir>]`
answers what Spira already has of one kind, so a draft can ask "what already does this" before it is
written. It keeps no list: each answer is read, at the time of asking, from the code of a checkout and,
for topics and tasks, from the running system.

| Kind | Read from the code | Read from the running system |
|---|---|---|
| `tables` | each `CREATE TABLE` in the checkout's `.sql` files and non-test Rust | |
| `topics` | each topic published (its client names), each `spira-sub add` filter | the store's topic record, the subscribers' saved sets |
| `tasks` | each `Task` row of `spira-runtime`, with the causes it declares | the scheduler's `scheduler status` |
| `verbs` | each tool's `usage:` lines and `work`'s manual | |
| `keys` | the registry under `spira/conf.d`, through `spira-config` | |

The checkout defaults to the release's own tree. A running part that cannot be reached is named in the
answer, which then comes from the code alone. A kind that finds nothing exits 1: the scan is at fault,
not the system empty. An unknown kind exits 2, naming the five. The store read is held to 100 ms; a
socket or directory left unset counts as unreachable.
