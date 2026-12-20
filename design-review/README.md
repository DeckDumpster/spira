# design-review

`design-review` puts one design page from the operator's wiki in front of the operator in a claude.ai doc,
and says what becomes of it on the retained topic `review/<key>`. It is run by hand by the operator's
session; no unit or other program starts it. It reads the page from the wiki directory, publishes through
`spira-pub` and keeps the last comment seen in the lifecycle store. The Margin reader is for whole-code
reviews ([cr](../cr/README.md)) only.

## Interface

One program. Arguments are named; a positional argument is refused.

| Verb | Effect |
|---|---|
| `design-review post --page <path> --doc <link>` | File the page's [approval ask](#the-approval-ask) and open it for review in that claude.ai doc, with the ask read from standard input; a later post keeps the ask unless given a new one. Says `opened` |
| `design-review comment --page <path> --id <id> --author <who> --anchor <text>` | Say a comment read off the review (its text on standard input) and record it as the last seen |
| `design-review seen --page <path>` | The last comment recorded, or `none` |
| `design-review verdict --page <path> --approved\|--closed --last-comment <id>\|--no-comments` | End the review, answer its [approval ask](#the-approval-ask) and say the verdict; the read flag must match the record. `--approved` first opens the same pair of duties as `owe`, owed to the operator; a store that refuses fails the verdict, which can be run again |
| `design-review owe --page <path>` | Open the file duty and the land duty for a page whose record is already approved, due `SPIRA_DESIGN_FILE_WITHIN_SECS` and `SPIRA_DESIGN_LAND_WITHIN_SECS` from now; refused unless approved; opens nothing for a page that already has its pair |
| `design-review status` | One line per posted page: page, state, version, URL, time posted |

`<key>` is the page path with `/` replaced by `__`.

`--page` is a path relative to the wiki root and must lie under its `wiki/` directory.

Configuration keys: `SPIRA_WIKI` (the wiki root), `SPIRA_RUN` (the run directory) the keys `spira-pub`
and the store client read, and, for the ask, the keys `mail send` reads.

## The approval ask

A posted design carries one open design ask for the operator, filed as `mail send operator --kind question
--class design` files it. Standard input is the ask's body and needs that door's sections
([mail](../mail/README.md)): `## Question`, `## Default`, `## Class basis` and `## What was read`. The
ask's default is the `## Default` section. A body the door refuses fails the post, and nothing is opened.

A post files no ask when an open design ask already names the page. An ask `post` filed names only its own
page, on its `Design page:` line; any other names a page by path, slug or artifact URL outside
`## What was read`. A verdict records `approved` or `closed` as the operator's answer on each such open
ask. One already closed keeps its answer.

## State it owns

`<run>/design-review/<key>.json`: one record per page, written by rename. It holds the page path, surface
(`doc`), ask, collection id and document id (both empty), version, URL, the SHA-256 of the page's text when
posted, the state (`open`, `approved` or `closed`) and the time posted in milliseconds.

In the lifecycle store, one `review-seen` fact per comment said, under `review:<key>:<8 hex of the doc
link>`; the newest is the last comment seen. A new doc for the same page starts its own.

## How it works

`post` reads the page, sees to its ask, hashes its text and writes the record with the doc's link, then says `opened`.
`verdict` says the verdict and marks the record; a later `post` of that page starts a new review.

A comment is said before it is recorded, so a record is evidence it was published. A verdict on a doc review
is refused unless the comment it names is the recorded one: a comment on a claude.ai doc reaches nothing on
its own, and an approval must be of the doc as commented.

## How it fails

Every refusal is one line on standard error beginning `design-review: `. The text after that prefix:

| Trigger | Message | Exit | What clears it |
|---|---|---|---|
| No verb | `no command; use one of post, comment, seen, verdict, owe, status (see -h)` | 2 | A verb |
| Unknown verb | ``unknown command `<x>`; the commands are post, comment, seen, verdict, owe, status (see -h)`` | 2 | A listed verb |
| `post` without a doc link | `a design is reviewed in a claude.ai doc: give its link with --doc <link>` | 2 | `--doc <link>` |
| A first `post` with blank standard input | `the ask is empty; give it on stdin` | 2 | The ask on standard input |
| The ask cannot be filed | `<page>: not posted, its approval ask was not opened: <why>` | 1 | What `<why>` names; post again |
| A verdict whose ask cannot be found or answered | `<page>: <why>; run it again` | 1 | The store answering; run the verdict again |
| A verdict with neither read flag | `a verdict needs the read of its comments: …` | 2 | Reading the doc and its comments |
| The read flag disagrees with the record | `the read is not recorded: this verdict read through <x>, the store records <y> on <page>; …` | 2 | `comment` for each comment read |
| `comment` or `verdict` on a review that is not open | `<page> has no open review; its last one is <state>` | 2 | `post` |
| The broker does not take an event | `posted, but review/<key> was not published: …; run the same post again`, or `review/<key> was not published: …` | 1 | The broker; run the verb again |
| Unknown flag | ``unknown flag `<flag>` for `design-review <verb>` (see -h)`` | 2 | A flag the verb takes |
| A positional argument | ``positional argument `<arg>` is not accepted; name it: `--page <arg>` `` | 2 | Naming it |
| `--page` missing | `--page <path under the wiki> is required` | 2 | Giving `--page` |
| The path has a `..`, root or `.` component, does not start with `wiki`, or is `wiki` alone | `<page> is not a page under wiki/ of the wiki` | 2 | A path under `wiki/` |
| The file does not exist | `<page>: no such file at <path>` | 2 | The page existing under `SPIRA_WIKI` |
| The file cannot be read | `<path>: <error>` | 2 | A readable file |
| `seen`, `verdict`, `comment` or `owe` for a page with no record | `<page> has not been posted` | 2 | `post` first |
| The record cannot be read | `reading <file>: <error>`, or `<file>: <parse error>` | 1 | A readable, well-formed record file |
| The record cannot be written | `creating <dir>: <error>`, `writing <file>: <error>` or `renaming <file>: <error>` | 1 | A writable run directory |
| `SPIRA_WIKI` or the run directory does not resolve, or standard input cannot be read | The configuration error, or `reading stdin: <error>` | 1 | The key resolving |

## How it is tested

Unit tests in `src/tests.rs` run each verb through `run` with a temporary wiki and run directory, a
scripted store, the `mail` library over a scripted bead store, and a virtual clock.

See the group document: [Cockpit](../docs/components/cockpit.md).
