# margin-client

`margin-client` is the client library for the Margin reader, an external web application in which the
operator comments on line ranges. It is used for whole-code reviews and nothing else. It is the only code in
the harness that knows the reader's HTTP routes, so a route change is made in one place. It builds no program.
`cr` and the program that delivers their comments call it; it calls the reader over HTTP with the `ureq` crate.

## Interface

The `Margin` trait is what callers hold:

| Method | Reader call | Purpose |
|---|---|---|
| `post_collection(title, cover, docs, source)` | `POST /api/collections` | Create a collection of documents with a cover note; returns its id and URL |
| `post_comment(collection, anchor, body, held, in_reply_to)` | `POST /api/collections/<id>/threads` or `POST /api/threads/<id>/comments` | Start a thread on a line range, or reply in one. `held` hides it until the operator publishes |
| `collection(id)` | `GET /api/collections/<id>` | State (`open`, `published`, `closed`), title, documents |
| `thread(collection, id)` | `GET /api/threads/<id>` | One thread with its comments |
| `threads(collection)` | `GET /api/collections/<id>/threads` | Every thread, held ones included, following pagination |
| `document_text(document, version)` | `GET /api/documents/<id>/versions/<n>` | The text of one version |
| `close(collection)` | `PATCH /api/collections/<id>` | Set the state to `closed` |
| `post_version(document, text)` | `POST /api/documents/<id>/versions` | Post a document's next version; the reader carries every thread onto it |
| `amend(collection, cover, source)` | `PATCH /api/collections/<id>` | Replace the cover note and the source commit |

Three implementations:

| Type | Use |
|---|---|
| `HttpMargin` | The real reader. `HttpMargin::configured(cfg)` builds it from configuration |
| `Unconfigured(String)` | Stands in when configuration is missing: every call returns the configuration error, so a verb that never reaches the reader still runs |
| `FakeMargin` | An in-memory reader that records every post, for tests in this and other crates |

Configuration keys: `SPIRA_MARGIN_URL` (the reader's base URL) and `SPIRA_MARGIN_TOKEN_FILE` (a file holding
the agent's bearer token). Neither has a default; an empty value is refused by name.

`Comment::by_agent` distinguishes authors: the reader names the operator `reader`, and every agent has a name
of its own.

## State it owns

None. The token file is read, never written. The example program `record_margin` (built only with the
`record` feature) writes a fixture file of recorded requests and replies.

## How it works

The token file is read at the first call and the token is held in memory, shared by every clone of the client; no later call or change-feed request reads the file. A refusal (HTTP 401 or 403), whether seen by a call or reported through `token_refused` by the change feed, drops the held token, and so does a failed read: the next use reads the file again, so a rotated token takes effect without a restart. The client never resends a refused call itself.
The token goes in an `Authorization: Bearer` header and never appears on a command line or in output: a
transport error message has the token replaced by `<token>` before it is returned.

Ordinary calls wait up to 5 seconds. Listings request pages of 200 and follow the reader's `next` cursor
until none is returned. The change feed holds the request open for up to 30 seconds, and its deadline is the
call timeout plus the hold. The feed is not a `Margin` method: `HttpMargin::changes_request` returns the
request (`GET /api/changes?after=<n>&wait=<s>`) as data (URL, token, deadline) so a caller can send it over
a transport of its own and hand the status and body to `ChangesRequest::reply`.

A thread whose lines a later version changed or removed reads as `changed`; the reader keeps it at the nearest line.

The reader identifies the document version a thread stands on by an internal version id. A `Resolver` turns
that into a document id, version number and path: it checks the collection's current versions first and only
lists a document's older versions when the id is not among them. Times arrive in seconds and are returned in
milliseconds.

## How it fails

Every method returns `Err(String)`; nothing panics and nothing is retried.

| Trigger | Message |
|---|---|
| A configuration key is empty | `<KEY> is empty; name it in the config, it has no default` |
| The token file cannot be read, or is empty | `SPIRA_MARGIN_TOKEN_FILE: cannot read <path>: <error>` / `… is empty` |
| The reader answers with an HTTP error | `the reader at <base> refused <METHOD> <route>: HTTP <code>: <first 300 characters>` |
| The reader does not answer in time or the connection fails | `the reader at <base> did not answer <METHOD> <route>: <why>` |
| The reply is not the expected JSON | `the reader at <base> answered <METHOD> <route> with a reply that is not the expected JSON: <error>` |
| A thread stands on a version the collection does not hold | `the reader holds no document version <id> in this collection` |

The caller decides what a failure means; `cr` prints the message and exit 1.

## How it is tested

Unit tests in `src/http/tests.rs` replay a recorded session. `scenario::run` is one fixed sequence of calls
(create a collection, hold a comment, reply, post a version with a request of its own, list threads, read texts, publish, read
changes, close). The `record_margin` example runs that sequence through a local recording proxy against a
real reader and writes each request, status and reply to `fixtures/scenario.json`, never the bearer. The
tests serve that fixture back and assert what each step returned, so the client is checked against the
reader's real wire format without a reader present. `FakeMargin` can be told to fail a chosen comment or to
be down, which other crates use to test resumption. Not covered: a live reader in any automated run.

See the group document: [Cockpit](../docs/components/cockpit.md).
