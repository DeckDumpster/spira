# design-review

`design-review` posts one design page from the operator's wiki to the Margin reader so the operator can
comment on it line by line, and keeps that page and its reader collection paired across revisions. Each
revision of the page becomes a new version of the same document, so earlier comments keep their place. It
is run by hand by the operator's session; no unit or other program starts it. It calls the reader through
`margin-client` and reads the page from the wiki directory.

## Interface

One program. Arguments are named; a positional argument is refused.

| Verb | Effect |
|---|---|
| `design-review post --page <path>` | First time: post the page as a collection, with the cover note read from standard input, and print its URL. Later: post the page's new text as a new version |
| `design-review reply --page <path> --thread <id>` | Post standard input as a reply in that thread and print the comment's URL |
| `design-review close --page <path>` | Close the page's collection |
| `design-review status` | One line per posted page: page, state, version, URL, time posted |

`--page` is a path relative to the wiki root and must lie under its `wiki/` directory.

Configuration keys: `SPIRA_WIKI` (the wiki root), `SPIRA_RUN` (the run directory), and `SPIRA_MARGIN_URL`
and `SPIRA_MARGIN_TOKEN_FILE`, read by `margin-client`.

## State it owns

`<run>/design-review/<page with "/" replaced by "__">.json`: one record per page, written by rename. It
holds the page path, collection id, document id, current version, URL, the SHA-256 of the text last posted,
the state (`open` or `closed`) and the time posted in milliseconds.

## How it works

`post` reads the page and hashes its text, then decides by the page's record:

| Record | Action |
|---|---|
| Open, same hash | Nothing is posted; the URL is printed again |
| Open, different hash | The text is posted as a new version of the recorded document; the record takes the new version and hash |
| None, or closed | A new collection is created holding the page as one document of kind `prose`. The title is the page's first `# ` heading, or its file name. The cover note must be non-empty |

After creating a collection it reads the collection back to learn the document's id and version, and writes
the record. `reply` fetches the thread, checks that it stands on the recorded document, and posts the reply
not held, so the operator sees it at once. `close` closes the collection in the reader and marks the record
`closed`; a later `post` of that page starts a new collection.

## How it fails

Every refusal is one line on standard error beginning `design-review: `. The text after that prefix:

| Trigger | Message | Exit | What clears it |
|---|---|---|---|
| No verb | `no command; use one of post, reply, close, status (see -h)` | 2 | A verb |
| Unknown verb | ``unknown command `<x>`; the commands are post, reply, close, status (see -h)`` | 2 | A listed verb |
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
`FakeMargin` in place of the reader, and a virtual clock. They assert how many collections and versions
were posted, the record written, and each refusal. There is no integration target and no test against a
live reader; the wire format is covered in `margin-client`.

See the group document: [Cockpit](../docs/components/cockpit.md).
