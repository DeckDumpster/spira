# steward

A product's brief, `.spira/product.md`, and the only ways it changes: the operator's ruling (`rule`), a departure the
steward recorded (`depart`), and a Surfaces entry a landed change made untrue (`surfaces`).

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

`steward surfaces <repo> --head <sha> --items <id>,... --brief-file <path|->` corrects the Surfaces entries a
landed change made untrue, without an ask: a Surfaces entry records what the code serves, and the landed change
decided that. It refuses a brief that changes anything outside Surfaces, changes an entry that names no path
missing from the landing ref, adds an entry, or fails `steward brief-check`, and it refuses when every Surfaces
path resolves. It is committed and submitted by lint as `depart` does, on an item filed to carry it and titled
by the missing paths, so a failed landing is retried on the same item (held `manual` until then) and no second is
filed. The commit message names the landed items and each entry as it was and as it reads. It prints the carrier
last. Exit 3: refused, naming the exit. Exit 2: could not tell.

`work submit` refuses any branch that changes `.spira/product.md`: drop the change and submit, since the steward
updates Surfaces after the change lands. A change to any other section is put to the operator, and `rule` lands
it.

`steward overrule <item> "<why>" [--ask <ask-id>]` admits past the source check what the operator will not
have redrafted: `<item>` is the Skuld request whose drafts or amendments have no `match`, or a follow-up it
holds. The authority is the operator's own act (a terminal on stdin and no agent session's mark in the
environment) or `--ask` of an ask they answered, under the same rule as `rule`, whose answer says the why. It
records the overrule over those drafts' text in the request's metadata, notes it, and applies the reviews and
amendments that were held. It writes nothing to the brief, and no verdict of the steward's takes an overrule.
Exit 3: refused, naming the exit (nothing held by the source check, an empty why, no authority). Exit 2: could
not tell; if the overrule was already recorded, running it again finishes it.

`steward render <repo> spira/<item>@<tip> <url-path> --width <css-px>` captures one URL path of an item's tip at
one width through the same path, keeps it in `<run>/shots/match.<item>.<page>-<width>/<tip>/` and prints the
file. It is what the issue-match pass compares with the images of an item's issue; it records no screen capture.
It exits as `look` does.
With `--image <file>` the viewport is the image's pixel height over the scale (image width / `--width`), rounded
up, the render is scaled to the image's pixel size, and it is kept under
`match.<item>.<page>-<width>x<height>.<image-width>x<image-height>/`. A kept file of any other size is removed and
the capture fails, naming both sizes.

Both forms take steps, repeatable and run in the order given after the page loads: `--click <locator>`,
`--hover <locator>`, `--scroll <locator>` and `--type <locator> <text>`, each on the one element its Playwright
locator matches (`>> nth=<k>` picks one of several). The page settles after each. A step that matches none or
several, or fails in the browser, fails the capture naming it, and nothing is kept. A render with steps adds
`-s<hash of the steps>` to the page's name in its path, and a source render's `.source` file has a `step:` line
for each. A query or fragment on a `--source` URL is loaded with the page.

`steward render <repo> spira/<item>@<tip> --source <page-url> [--file <attached-html>] --width <css-px> --image
<file>` renders a source page an issue links, with the same image, browser, viewport, scale and size as the render
of the tip against that image: the tip's `[shots]` runs, and the capture script serves the source's tree in place of
the product. `<page-url>` is a file of a repository (`.../blob/<branch>/<path>.html`; the branch may hold a slash),
read from the checkout's remote-tracking ref as `work issue-match show` last fetched it, with every file of that
commit beside it. A request outside the page's folder that the tree does not hold at its path (a root-absolute
asset) is served the one file whose path ends with it; that and every unanswered request are printed after the render. An attached page takes `--file`, the download `show` kept, and is
rendered alone. It is kept under `<run>/shots/source.<item>.…/<tip>/` with a `.source` file naming the URL, the
commit and the image, so it is never a render of the tip. The checkout or copy it renders from is removed when it
ends. Exit 1: the capture failed; 2: the page could not be read; 3: refused.

## Drafts

No Skuld draft takes a steward verdict: `work done` files no pass for a request and `bead file
--drafted-by` asks for none. The steward reads each item once it is submitted.

## The change pass

The steward reads a built change and leaves a note. It never blocks: no landing path in any land mode reads a
steward fact, and a tip is admitted, rebased and landed the same with or without one.

A submitted tip is read when its diff touches a file the brief at that tip lists under Surfaces or Conventions
(`spira_config::change_pass`). The runtime's `steward-change` task files one pass per such tip at submit, with
the item's request, brief, diff and branch and no note of the builder's, and records each such landing.
`work verdict show` fits one recorded answer: the item and the capture command are whole, a diff that
does not fit is shortened, then the brief, each with the `git` command that reads the rest. A pass that
can give no verdict ends with `work done --no-verdict "<why>"`, which notes the why on the item.
`work verdict` takes `fits` or `departs`, on an item SUBMITTED, in a round or already LANDED. `departs` quotes
the diff and cites the brief line; it is noted on the item and recorded as a `steward-departure` fact, which
`steward depart` enters. `return` is refused, and no verdict moves the item's state. A pass that fails, stalls
or is never claimed leaves only a missing note, and a pass whose tip the item has moved off may end with none.

The "Product stewards" Grafana row charts the passes, pass minutes, captures and mechanism answers.

## Keeping the brief current

The `steward-upkeep` task is woken by the `LANDED` transition of an item, in every land mode, and
checks the brief against the landing ref's new head. No landing path waits on it and its failure holds
nothing. Landings that arrive while a pass runs fold into one pass over the newest head.

- A path only Surfaces names that no longer resolves is corrected with no ask. Where every such path was
  renamed, the pass follows the renames and lands the brief (`steward surfaces`). Where one was removed or
  replaced, a steward session judges what now serves the surface from the landed items, their diffs and the
  tree, and lands the brief with `work verdict surfaces --body-file <file>`; it strikes an entry whose surface
  the landing removed. A correction whose brief would fail `brief-check` is not committed, and the faults are
  amendments as below.
- Any other path the brief points at that no longer resolves is an amendment, with the corrected text when the
  landing renamed it.
- A table, topic, task or verb (`steward machinery`, before and after, for Spira) or a new directory
  (other products) that Surfaces does not list is an amendment that adds an entry.
- A known departure whose fixing item landed, and whose paths are gone or whose `still: \`text\` in
  \`path\`` no longer holds, is proposed for striking.
- A ruling that points at a path the landing changed, or two rulings pointing at one path, are put to
  a steward session, which is dispatched only when the pass found a candidate. It asks nobody: the
  amendment it proposes is a note on its pass.

Each amendment other than a Surfaces correction is one ask to the operator carrying the whole proposed brief and a default, recorded as a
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
