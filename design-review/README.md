# design-review

`design-review` puts one design page from the operator's wiki in front of the operator, in the Margin reader
or in a claude.ai doc, and says what becomes of it on the retained topic `review/<key>`. In Margin each
revision of the page becomes a new version of the same document, so earlier comments keep their place. It
is run by hand by the operator's session; no unit or other program starts it. It calls the reader through
`margin-client`, reads the page from the wiki directory, publishes through `spira-pub` and keeps the last
comment seen in the lifecycle store.

## Interface

One program. Arguments are named; a positional argument is refused.

| Verb | Effect |
|---|---|
| `design-review post --page <path>` | First time: post the page as a collection, with the cover note read from standard input, and print its URL. Later: post the page's new text as a new version. Says `opened` |
| `design-review post --page <path> --doc <link>` | Open the page for review in that claude.ai doc, with the ask read from standard input. Nothing is posted to Margin. Says `opened` |
| `design-review reply --page <path> --thread <id>` | Post standard input as a reply in that Margin thread and print the comment's URL |
| `design-review comment --page <path> --id <id> --author <who> --anchor <text>` | Say a comment read off the review (its text on standard input) and record it as the last seen |
| `design-review seen --page <path>` | The last comment recorded, or `none` |
| `design-review verdict --page <path> --approved\|--closed [--last-comment <id>\|--no-comments]` | End the review: close its Margin collection and say the verdict. `--approved` first opens the same pair of duties as `owe`, owed to the operator and closed only on his grant; a store that refuses fails the verdict, which can be run again. A doc review needs one of the last two flags, matching the record |
| `design-review owe --page <path>` | Open the file duty and the land duty for a page whose record is already approved, due `SPIRA_DESIGN_FILE_WITHIN_SECS` and `SPIRA_DESIGN_LAND_WITHIN_SECS` from now; refused unless approved; opens nothing for a page that already has its pair |
| `design-review close --page <path>` | `verdict --closed` for a Margin review; refused for a doc review |
| `design-review status` | One line per posted page: page, state, version, URL, time posted |

`<key>` is the page path with `/` replaced by `__`.

`--page` is a path relative to the wiki root and must lie under its `wiki/` directory.

Configuration keys: `SPIRA_WIKI` (the wiki root), `SPIRA_RUN` (the run directory), `SPIRA_MARGIN_URL`
and `SPIRA_MARGIN_TOKEN_FILE`, read by `margin-client`, and the keys `spira-pub` and the store client read.

## State it owns

`<run>/design-review/<key>.json`: one record per page, written by rename. It holds the page path, surface
(`margin` or `doc`), ask, collection id, document id (both empty for a doc), current version, URL, the
SHA-256 of the text last posted, the state (`open`, `approved` or `closed`) and the time posted in
milliseconds.

In the lifecycle store, one `review-seen` fact per comment said, under `review:<key>:<8 hex of the doc
link>`; the newest is the last comment seen. A new doc for the same page starts its own.

## How it works

`post` reads the page and hashes its text, then decides by the page's record:

| Record | Action |
|---|---|
| Open, same hash | Nothing is posted; the URL is printed again |
| Open, different hash | The text is posted as a new version of the recorded document; the record takes the new version and hash |
| None, approved or closed | A new collection is created holding the page as one document of kind `prose`. The title is the page's first `# ` heading, or its file name. The cover note must be non-empty |

After creating a collection it reads the collection back to learn the document's id and version, and writes
the record. `reply` fetches the thread, checks that it stands on the recorded document, and posts the reply
not held, so the operator sees it at once. `verdict` closes the collection in the reader, says the verdict
and marks the record; a later `post` of that page starts a new review.

A comment is said before it is recorded, so a record is evidence it was published. A verdict on a doc review
is refused unless the comment it names is the recorded one: a comment on a claude.ai doc reaches nothing on
its own, and an approval must be of the doc as commented.

## How it fails

Every refusal is one line on standard error beginning `design-review: `. The text after that prefix:

| Trigger | Message | Exit | What clears it |
|---|---|---|---|
| No verb | `no command; use one of post, reply, comment, seen, verdict, owe, close, status (see -h)` | 2 | A verb |
| Unknown verb | ``unknown command `<x>`; the commands are post, reply, comment, seen, verdict, owe, close, status (see -h)`` | 2 | A listed verb |
| `post` of a page open on the other surface | `<page> is open as a <surface> review; give it its verdict before posting it as a <other> one` | 2 | `verdict` first |
| A verdict on a doc review with neither read flag | `a verdict on a doc review needs the read of its comments: …` | 2 | Reading the doc and its comments |
| The read flag disagrees with the record | `the read is not recorded: this verdict read through <x>, the store records <y> on <page>; …` | 2 | `comment` for each comment read |
| `close` of a doc review | ``a doc review is closed by `verdict --closed` with the read of its comments`` | 2 | `verdict --closed` |
| `comment` or `verdict` on a review that is not open | `<page> has no open review; its last one is <state>` | 2 | `post` |
| The broker does not take an event | `posted, but review/<key> was not published: …; run the same post again`, or `review/<key> was not published: …` | 1 | The broker; run the verb again |
| Unknown flag | ``unknown flag `<flag>` for `design-review <verb>` (see -h)`` | 2 | A flag the verb takes |
| A positional argument | ``positional argument `<arg>` is not accepted; name it: `--page <arg>` `` | 2 | Naming it |
| `--page` missing | `--page <path under the wiki> is required` | 2 | Giving `--page` |
| The path has a `..`, root or `.` component, does not start with `wiki`, or is `wiki` alone | `<page> is not a page under wiki/ of the wiki` | 2 | A path under `wiki/` |
| The file does not exist | `<page>: no such file at <path>` | 2 | The page existing under `SPIRA_WIKI` |
| The file cannot be read | `<path>: <error>` | 2 | A readable file |
| A new collection is needed and standard input is blank | `the cover note is empty; give it on stdin` | 2 | A cover note on standard input |
| `reply` or `close` for a page with no record | `<page> has not been posted` | 2 | `post` first |
| `reply` without `--thread` | `--thread <id> is required` | 2 | Giving the thread id |
| `reply` with blank standard input | `the reply is empty; give its text on stdin` | 2 | Reply text on standard input |
| The thread stands on another document | `thread <id> is not on <page>` | 2 | A thread of this page |
| The reader returned a collection with no document | `the reader returned a collection with no document` | 1 | A reader fault; nothing is recorded |
| The reader is unconfigured, refuses or does not answer | The `margin-client` message, unchanged | 1 | See [margin-client](../margin-client/README.md) |
| The record cannot be read | `reading <file>: <error>`, or `<file>: <parse error>` | 1 | A readable, well-formed record file |
| The record cannot be written | `creating <dir>: <error>`, `writing <file>: <error>` or `renaming <file>: <error>` | 1 | A writable run directory |
| `SPIRA_WIKI` or the run directory does not resolve, or standard input cannot be read | The configuration error, or `reading stdin: <error>` | 1 | The key resolving |

If a collection is created but the record cannot then be written, no record pairs them, so the next `post`
creates a second collection. `close` cannot reach the first, because it finds a collection only through
the record.

## How it is tested

Unit tests in `src/tests.rs` run each verb through `run` with a temporary wiki and run directory,
`FakeMargin` in place of the reader, and a virtual clock. There is
no test against a live reader; the wire format is covered in `margin-client`.

See the group document: [Cockpit](../docs/components/cockpit.md).
