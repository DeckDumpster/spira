# gh-intake

`gh-intake` turns issues on a public GitHub tracker into beads, and later tells each issue what became of the
work. A public tracker accepts text from anyone, so the crate exists to decide who may put work into the graph:
an issue from someone with write access becomes a work bead, and any other issue becomes an inert record that
the operator is told about. The crate is mostly a library. The `intake.gh` and `intake.gh_closeout` tasks in
`spira-runtime` call its rules, text builders and adapters; `queue` runs its `closeout` verb after a landing;
`cr` borrows `model::github_slug`. It calls the GitHub REST API (with a token from `broker token`), the
lifecycle store through `spira_store::lc_call::LcClient`, the `mail` library, the `gh` CLI and local `git`.

## Interface

The crate builds one program, `gh-intake`.

| Invocation | What it does |
|---|---|
| `gh-intake [--dry-run]` | One ingest pass over every target repository, by hand. `--dry-run` prints what would be filed and writes nothing. |
| `gh-intake backfill --repo <name> [--dry-run]` | Files every open issue of a registered repository that no bead carries, now. See [Backfill](#backfill). `--dry-run` prints `would file` lines and writes nothing. |
| `gh-intake closeout <bead-id> <sha> <repo-path>` | Comments one bead's landed commit on its issue and closes the issue unless another item on it is unfinished. |
| `gh-intake -h`, `--help` | Prints usage. |

Exit codes of the ingest pass: 0 for a completed or deferred pass, 1 for a refusal (named on stderr with the
prefix `gh-intake:`), 2 for an unknown argument, a priority outside 0 to 4, or a release path that cannot be
established. `backfill` exits 0 when every issue was judged, 1 for a refusal (the name has no checkout with a
GitHub remote, a lookup, filing or fetch was refused, or the rate limit was hit) and 2 for a missing `--repo`,
a bare word or an unknown argument. `closeout` exits 0 once it starts work and prints one log line per action; it exits 1 when the
home, run directory, config or store client cannot be resolved, and 2 on wrong arguments.

Library modules other crates use:

| Module | Contents |
|---|---|
| `logic` | The triage rules (`run`, `reopen_verdict`, `in_flight`, `author_has_access`, `actor_has_access`, `membership_hidden`), the GitHub readers (`fetch_open_issues`, `rate_limit_reset`, `accept_actor_of`, `reopen_event_of`, `closer_of`, `comments_since`, `epic_of`) and the text builders (`work_body`, `reopen_body`, `untrusted_body`, `work_labels`, `render_digest`, `digest_subject`, `unverifiable_note`, `seen_again_note`, `promoted_reason`, `reopened_reason`). |
| `model` | `GhIssue`, parsers for issue pages, events and comments, `epoch`, `github_slug`. |
| `ports` | One trait per external dependency: `Http`, `Bd`, `Lifecycle`, `Repo`, `Mail`, `Gh`, `Git`, `Closeouts`, `Stamp`, `Seen`. |
| `real` | The production adapter for each port, plus `by_ref_on`, `parse_show`, `parse_pending`. |
| `store` | `KnownRef` (a bead the store answered for one external reference) and its parsers. |
| `closeout` | `drain`, `gh_issue_closeout`, `trail_of`, and the comment builders. |

Config keys read through `spira_config::process::cfg`:

| Key | Use |
|---|---|
| `SPIRA_GH_INTAKE_REPO` | An explicit `owner/name` slug to ingest, in addition to registered repositories. May be empty. |
| `SPIRA_GH_INTAKE_BEAD_REPO` | The registered repository that beads from the explicit slug are labelled with. Required when the slug is set. |
| `SPIRA_GH_INTAKE_PRIORITY` | Priority of a work bead, `0` to `4`. |
| `SPIRA_GH_INTAKE_API` | API base URL; empty means `https://api.github.com`. |
| `SPIRA_SCOPE_LABEL` | The label a dwarf's claim predicate needs; every work bead must carry it. |
| `SPIRA_SKULD_LABEL` | The drafting partition label: a work bead is filed as a request to draft builder items, not as a builder item. |
| `SPIRA_MAIL_BIN` | A stand-in mail program for fixtures; empty sends in-process. |
| `SPIRA_GH` | The `gh`-like program the closeout runs; empty means `gh`. The environment variable `GH_TIMEOUT` (default 120 s) bounds each call. |
| `SPIRA_METRICS_ENDPOINT` | Where the program's run metric is pushed. |

The crate publishes and subscribes to no topics itself. No unit starts the program; the runtime tasks call
the library, and `queue` and the operator run the binary.

## State it owns

- Beads. A work bead has external reference `github:<owner>/<name>#<n>`, type `bug`, the configured priority
  and the labels `<scope>,<skuld label>,repo:<bead repo>`. An untrusted record has external reference
  `github-untrusted:<owner>/<name>#<n>`, the label `gh-untrusted` and priority 4.
- `<run>/gh-closed/<bead-id>`, `<run>/gh-reported/<bead-id>` and `<run>/gh-left-open/<bead-id>`: empty marker
  files. They mean, in order: the issue is settled for this bead; a comment was posted for this bead; this bead
  has had its say and a later item closes the issue.
- Written only by the hand-run ingest pass: `<run>/gh-intake.last-ok` (epoch seconds of the last good fetch),
  `<run>/gh-intake.seen/<owner>__<name>` (the issue numbers open at the first read, one per line) and
  `<run>/gh-intake.seen/last/<owner>__<name>` (`<external ref> <bead id>` of the last work bead filed).

The pending closeout rows belong to the lifecycle store; this crate reads them and records outcomes on them.
The `intake.gh` task keeps its own carried state and does not read the three `gh-intake.*` files.
`backfill` reads and writes none of these files.

## How it works

### Ingest

`logic::run` builds the target list: the explicit slug first, then every registered repository whose checkout
has a GitHub remote (`origin` if present, else the first remote), skipping a slug already listed. Each target
pairs a forge slug with the registered repository its beads are labelled with.

For each target, `fetch_open_issues` pages `GET /repos/<slug>/issues?state=open`, 100 per page, up to 20 pages.
Pull requests are dropped, and an entry without a number is skipped. The page length that decides whether to
keep paging is taken before pull requests are dropped.

The first read of a repository obeys `[repo.<bead repo>] existing_issues`, set by `spira-config repo set
<name> existing-issues <file|from-now>`. `from-now` files nothing and records the open issue numbers as the
baseline; a baseline issue is skipped on every later pass unless GitHub marks it reopened and a bead already
carries its reference. `file` baselines nothing, so the open issues are triaged as below in that same pass.
With no choice recorded, nothing is filed or recorded, and the pass says how to set one.

Each remaining issue is triaged in number order:

1. **Already tracked.** The store is asked for the beads carrying the issue's `github:` reference, one point
   lookup per reference, cached for the pass. If one carries the scope label, that bead gets a note saying the
   issue was seen again, and nothing is filed.
2. **Trusted author.** `author_has_access` admits an author whose `author_association` is `OWNER`, `MEMBER` or
   `COLLABORATOR`; or a login that `actor_has_access` confirms.
3. **Accepted by a trusted login.** If the issue carries the label `spira:accept`, the issue's events name who
   last applied it, and that login is checked with `actor_has_access`. The label alone admits nothing.
4. **Otherwise untrusted.** An untrusted record is created unless one exists.

`actor_has_access` asks the organisation-membership endpoint first (HTTP 204 is a member) and the
collaborator-permission endpoint second (`admin`, `maintain` or `write`). Any error or other answer is "no".
When the membership probe answers 404 for a login that might be a member, the login cannot be told apart from
a private member, and the operator gets one note per login per pass naming it as unverifiable.

A trusted issue becomes a work bead whose body is `work_body`: a request to draft builder items, the reference,
the author, a SHA-256 of the issue text, and the text itself fenced as untrusted data. If an untrusted record
for the same issue exists, it is closed through the lifecycle machine with a "Promoted" reason. New untrusted
records of one repository are listed in one operator note (`render_digest`).

When the issue has a GitHub sub-issue parent (its epic, `epic_of`), a work body also carries the epic's ref,
author, digest and text in a fence of its own; a reopen reads it again. The text is carried only when its author
passes the trust rule; otherwise the body names the epic and says it was left out. An epic that cannot be read
defers the issue to the next pass; `intake.gh` retries it as a failed read and, once the retries are spent,
keeps a condition naming the issue and the error. A trust probe with no usable answer is such a failure. The
epic's links are not the issue's artifacts.

A reopened issue whose reference already has beads is judged by `reopen_verdict`. While any bead is not in a
terminal lifecycle state, the issue stays tracked by it. Once all are terminal, the issue's last `reopened`
event is read; if it is newer than every bead's last write, the issue is new work. The reopen actor's access
then decides between a work bead (`reopen_body`: the earlier beads, the actor, the issue's body, and the comments since the
close) and an untrusted record.

After filing, the pass reads each new work bead back and refuses if any lacks the scope label, because no dwarf
could claim it. Before reading a repository, the pass also checks that the store still answers for the last
bead it filed there; a store that does not is the wrong store.

A rate-limit refusal (HTTP 429, or 403 naming a rate limit) stops the whole pass. One refusal is logged as a
deferral and exits 0. Only when no poll has succeeded for 3 hours (`RATE_LIMIT_ALARM_SECS`) does the pass fail.

### Backfill

`logic::backfill` takes one registered repository and judges every open issue by the trust rules above, as if
none were in a baseline. It skips the `existing_issues` choice, the recorded baseline and the `intake.gh`
carried state, and changes none of them. It prints one line per open issue, in number order, then the counts:

| Line | Meaning |
|---|---|
| `filed #<n> <id>` | A trusted or accepted issue became a work bead; its untrusted record, if any, is closed as promoted. |
| `tracked #<n> <id>` | A bead already carries `github:<slug>#<n>`, reopened or not. Nothing is noted or filed. |
| `untrusted #<n>` | Skipped: no untrusted record, digest or operator note is written. |

The store is asked for the reference again just before creating, so a filing `intake.gh` made meanwhile is
not repeated. A rate limit met by a trust check stops the run, so it is never reported as `untrusted`.

### Closeout

The lifecycle store records a pending closeout when a bead with a `github:` reference reaches `LANDED`,
`SUPERSEDED` or `DROPPED`. `closeout::drain` reads those rows once and settles each with point reads; it reads
no bead list. Each row ends in one of four verdicts:

| Verdict | Meaning | Recorded as |
|---|---|---|
| `Done` | The issue is settled for this bead. | `gh-closeout done <bead>` removes the row. |
| `Failed` | A call failed. | `gh-closeout failed <bead>` counts the attempt; the row stays. |
| `Wait` | Nothing to do until something else moves. | The row is untouched. |
| `Asked` | The operator was asked. | `gh-closeout asked <bead> <ask>` names the ask on the row. |

A landed bead is settled by `gh_issue_closeout`, with the merge commit from the bead's lifecycle row. Any other
row is traced with `lifecycle::provenance::trace` through supersedes to what settled it:

| Trail | Action |
|---|---|
| Still pending | Wait. |
| Settled by a landing | Close out with the commit of the last bead in the chain. |
| Settled with a named outcome | Comment the outcome: duplicate, already fixed by a commit, no longer applicable, or will not be fixed. |
| Broken (no named outcome) | Say nothing public; wait for siblings, or ask the operator. |

Several beads can share one issue: the drafting request and the items drafted from it. The beads on a
reference other than the request (the bead with the drafting label) are **siblings**. While a sibling is
unfinished, a settling bead comments its own result with a count ("1 of 2 items landed; this issue closes when
the rest land.") and writes its `gh-left-open` marker. The last item to settle posts one comment naming every
landed commit and closes the issue. An issue is closed only when some item's outcome means the reporter's
problem is gone: a landing, an already-fixed commit, or a moot component. A duplicate or a will-not-fix is
reported and the issue stays open.

Beads joined by supersedes on the same issue count as one item and post one comment between them. When
nothing closes the issue, the operator is asked once per issue what to say; the ask is a `question` mail tied
to the bead. A row with an ask is done when the issue is found closed (the ask is then closed too) or the ask
is answered. Until then, a blocking dependency from the bead to its ask is converted to a `relates` link.

An issue found already closed on GitHub is not closed or commented again: the row is done. Items that
settle in the same drain each see themselves as the last, and the first one to close the shared issue is
the only one that does. The ask is one per issue, not per bead: a row whose reference another pending row
already has an ask out for is finished without a second ask.

Reads of GitHub carry one credential and the caller cannot choose it. The `Http` port's `get` takes a URL
and a timeout and nothing through which a token could travel; the production adapter attaches the forge
App installation token from `broker token` and reads no personal token from the environment.

Every string sent to GitHub is a commit sha, a commit subject, a bead id in a duplicate notice, a close
reason's named evidence, or a fixed sentence. Bead bodies and notes are never sent.

## How it fails

| Trigger | What is printed or returned | What clears it |
|---|---|---|
| Explicit slug set, bead repo empty | `SPIRA_GH_INTAKE_BEAD_REPO is empty while SPIRA_GH_INTAKE_REPO names <slug>`, exit 1 | Set the key. |
| Bead repo has no checkout in the repo map | `repo:<name> does not resolve to a checkout`, exit 1 | Register the repository or name one that resolves. |
| No target at all | A log line saying there is nothing to ingest, exit 0 | Nothing to clear. |
| Store cannot answer a reference lookup | `could not look up <ref>: <store text>`, exit 1, nothing further filed | The store answering. |
| Store does not hold the last filed bead | `store does not hold <id> for <ref> — wrong or broken store`, exit 1 | Point at the right store, or remove the `last` file. |
| No App token | Every GET fails with `no App token: <why>`; the fetch is refused | A working `broker token`. |
| API answers a JSON object, or non-JSON | `the API refused: <message>` or a fixed "not JSON" refusal, exit 1 | Fix the slug or wait for the API. |
| More than 2000 open issues | `more than 2000 open issues — refusing to page further`, exit 1 | Fewer open issues. |
| Rate limit | `deferred: ...` and exit 0; after 3 hours without success, exit 1 naming the last success and reset time | GitHub's reset. |
| The epic above an issue cannot be read | `<ref> is deferred to the next pass: cannot read the epic above ...`; `backfill` exits 1 | The next pass. |
| Store refuses a create | `WARNING: could not create work bead for <ref>: <why>`; the pass continues | The next pass retries. |
| A filed work bead lacks the scope label | `ingest filed work that nothing will pick up`, listing the beads, exit 1 | Add the label. |
| Lifecycle or events lookup fails for a reopen | `could not judge the reopen of <ref>`, exit 1 | The next pass. |
| Closeout: comment or close fails on GitHub | `gh-closeout <id>: could not comment on <ref>` or `could not close <ref>`; verdict `Failed` | The next drain; the comment is not repeated. |
| Closeout: sibling lookup omits the bead itself | `siblings of <ref> unreadable`; nothing is posted or asked | The store answering. |
| Closeout: ask refused, or sent with no ask bead | `ask refused (<why>)` or `ask sent but named no ask bead`; verdict `Failed` | The next drain. |
| Closeout: malformed external reference | `malformed external_ref ... — dropped`; the row is removed | Nothing to clear. |

## How it is tested

Unit tests in `src/tests.rs` drive `logic::run` through a fake for every port and cover trust, promotion,
reopens, pagination, rate limits, dry runs and the store-lookup discipline. Unit tests in `src/closeout.rs`
drive `drain` over one fake that plays the store, the lifecycle machine and the pending rows, and cover
siblings, supersede chains in every drain order, retries and asks. Tests in `src/real.rs` exercise the adapters
with a scripted `LcClient` transport and a local TCP listener for the bearer header.

The one integration test, `tests/no_fork_edges.rs` (feature `integration`), scans the crate's source for
unmarked child processes of other harness programs. The `intake.gh` and `intake.gh_closeout` tasks have their
own tests in `spira-runtime`.

Not covered: a real GitHub API, the real `gh` CLI, `RealRepo::forge_slug` against a real checkout, and the
argument handling in `src/main.rs` (the binary target has tests disabled).
