# cr

`cr` draws one related unit of the harness's own code for the operator to review, and carries that review
from the draw to its recorded findings. Reviewing a diff shows only what changed; `cr` instead picks standing
code, weighted towards what is unreviewed, heavily depended on and frequently changed, rotates through
different kinds of unit, and makes each draw reproducible from a seed. The review itself is read in the
Margin reader, an external web application for commenting on documents. `cr` is run by hand by the
operator's session, and by `cr-cadence` to stage and republish reviews. It calls git on the home repository, the Margin
reader through `margin-client`, the lifecycle store's content verbs, and the test registry.

## Interface

One program. Arguments are named; a bare positional is refused.

| Verb | Effect |
|---|---|
| `cr pick [--aim <X>] [--seed <n>] [--json]` | Draw one unit and print it with its weight; changes nothing |
| `cr count --regex <re> [--path <glob>]... [--limit <n>] [--json]` | Count matching code lines at the landing ref, with a bounded list of sites |
| `cr open [--count <N>] [--aim <X>] [--seed <n>] [--scheduled]` | Stage N units as numbered reviews; makes no reader call |
| `cr seal --review <NNN>` | Read the session's own review as JSON on standard input, post the collection to the reader, print its URL |
| `cr republish` | Move each open review whose unit changed at the landing ref to that commit; close one whose unit is no longer drawn |
| `cr unseal --review <NNN>` | Record the review as published once the reader shows the operator's Publish |
| `cr close --review <NNN>` | Close the collection, append the ledger's close row, mark the review closed |
| `cr thread --review <NNN> --thread <id>` | Print a thread's file, line range, surrounding source and comments |
| `cr reply --review <NNN> --thread <id>` | Post standard input as a reply in that thread |
| `cr finding --review <NNN>` | Record one verdict of a review from JSON on standard input; print its id |
| `cr findings --review <NNN> [--post]` | Regenerate the review's page and the pattern catalogue, commit them, print the closeout comment |
| `cr status [--json]` | Print open reviews, coverage at the landing ref, and each review's scores |

`seal`, `unseal` and `close` say `opened` (surface `margin`, the collection's URL and the ask), `published`
and `closed` on the retained topic `review/<NNN>`. A broker that does not take one is a warning on standard
error; the verb still succeeds.

`--aim` narrows the draw. It is resolved in order as a path, a workspace crate, a `struct`, `enum`, `trait`
or `type` name, and finally as words that must all appear in a unit's paths or module documentation.

Exit codes: 0 on success (including a count of zero); 1 when the tree, ledger, configuration or reader could
not be used, or no unit is drawable; 2 for a usage error, an invalid regex, an aim that matched nothing, or a
review in the wrong state for the verb.

Configuration keys:

| Key | Meaning |
|---|---|
| `SPIRA_CR_FINDINGS_DIR` | A git repository where `cr` keeps the ledger, review pages and the pattern catalogue |
| `SPIRA_CR_EXCLUDE` | Comma-separated path globs that weigh zero and are never counted |
| `SPIRA_CR_SIZE_UNIT_LINES` | The line count at which a unit's size term reaches 1 |
| `SPIRA_CR_CHURN_DAYS`, `SPIRA_CR_REWRITE_DAYS` | Windows for counting commits and for the history facts in the cover note |
| `SPIRA_CR_COUNT_LIMIT`, `SPIRA_CR_STATUS_LIMIT` | How many sites `count` lists and how long `status` lists run |
| `SPIRA_SEED` | The default seed; without it the clock's milliseconds are used. The seed is always printed |
| `SPIRA_PUBLISH_REMOTE` | The git remote whose URL becomes the source link on a collection |
| `SPIRA_INCIDENT_LABEL` | The label that marks a bead as an incident, for the cover note |
| `SPIRA_MARGIN_URL`, `SPIRA_MARGIN_TOKEN_FILE` | The reader, read by `margin-client` |

## State it owns

| Path | Format |
|---|---|
| `<run>/cr/<NNN>/review.json` | The review's record: number, kind (scheduled or on-demand), state, unit, source commit (and the one it opened at, once moved), collection, and why `cr` closed it |
| `<run>/cr/<NNN>/sealed.json`, `cover.json` | The sealed review's two halves and its cover prose, stored with their hashes |
| `<run>/cr/<NNN>/progress.json` | Which posts to the reader have already succeeded, so a rerun of `seal` resumes |
| `<run>/cr/<NNN>/findings.jsonl` | One recorded verdict per line |
| `<findings dir>/ledger.jsonl` | The coverage ledger: append-only rows, one when a review opens and one when it closes |
| `<findings dir>/cr-<NNN>.md`, `patterns.md` | The generated review page and pattern catalogue |

Review numbers are three digits and are claimed by exclusive directory creation, so two concurrent opens
never share one. `cr` commits the files it writes in the findings directory.

## How it works

### Units

`cr` reads the home repository at its landing ref into an `Index`: the files, the workspace crates and their
path dependencies, and which files name which identifiers and `a::b` paths. Rust is read at line level
(`rustsrc`), with comments and literals blanked, not parsed. From the index it derives five kinds of unit:

| Kind | A unit is |
|---|---|
| `module` | One source file with its test sibling and the integration tests that name it |
| `trait` | A public trait's defining file with its implementors and the files that use it as a trait object |
| `boundary` | One file in a crate together with the module of a dependency it names |
| `script` | A shell script together with the main file of a harness program it runs |
| `persona` | The hook scripts sharing a name prefix in a `hooks` directory, with the prompt file of the same name |

### The draw

Each unit is scored (`pick::score_all`). A unit is dropped if its primary file is in a review still in
flight, or was published at the blob it has today. The weight is the product of six terms:

| Term | Value |
|---|---|
| Review | 4 if never reviewed; otherwise 1 plus one per 30 days since its last published review, capped at 4 |
| Attention | 1 plus the share of the operator's past comments that fell in the unit's area (first path component) |
| Changed | 1 plus the fraction of the unit's lines changed since review, capped at 2 |
| Churn | 1 plus the commits touching the unit within `SPIRA_CR_CHURN_DAYS` |
| Dependents | 1 plus the natural log of 1 plus the number of files that name the unit |
| Size | Lines divided by `SPIRA_CR_SIZE_UNIT_LINES`, capped at 3 |

A unit with any file matching `SPIRA_CR_EXCLUDE` weighs zero. The draw is stratified by kind: kinds are
tried in order of least recently sent (never sent first), and within the first kind that has a drawable
unit, one is chosen at random in proportion to weight using the seeded generator. So the same commit,
ledger and seed give the same unit.

### A review's life

A review moves through four states: `staged`, `open`, `published`, `closed`.

1. `open` stages N reviews. With `--scheduled` it refuses while another scheduled review is not closed.
2. `seal` takes the session's own reading of the unit as one JSON object
   `{does, look_first, lens: [...], fresh: [...]}`, where each comment is `{path, line, body}`. It checks the
   comments against the unit's files at the source commit, stores both halves hashed, builds the cover
   note, and posts a collection to the reader: the cover, the unit's files whole, and both halves as held
   comments, which the operator does not see until publishing. The review becomes `open`. The cover note
   must have text under seven headings: what it does, what to look at first, files, who calls it, how often
   it changed, incidents that touched it, and tests that exercise it. `cr` writes all but the first two from
   the index, git history, bead types and the test registry.
3. The operator reads, comments, and publishes in the reader. `unseal` then records the review as
   `published`. It posts nothing, and exits 2 while the reader does not yet show the publish.
4. `thread` and `reply` read and answer the operator's threads.
5. `finding` records each verdict: its kind (`question`, `fix`, `refactor`, `condemn`, `replicate`, `style`,
   `other`), the rule, its scope, an exemplar location and what it became. `findings` regenerates the review
   page and the catalogue from those records and commits them.
6. `close` closes the collection and appends the ledger's close row once, as published or unpublished.

A sealed review is never replaced: a second `seal` with different comments or cover is refused, while one
with the same input resumes from `progress.json`.

A landing that changes a file of an open review's unit moves the review (`cr republish`, run by
`cr-cadence` when a landing ref moves). The reader takes a new version of each changed file, and the
cover note is rebuilt under a note naming the commits that touched the unit's files since the review
opened. The reader carries every thread, held ones included, onto the new version; one whose line
changed or went is kept and marked, and a sealed note so marked is listed and left out of the score.
`sealed.json` is not rewritten. A removed file is posted empty; a file that joins the unit is named in
the note but not shown, since the reader's collections take no new documents. A unit no longer drawn
closes its review, with the reason on the collection. Staged, published and closed reviews do not move.

Only a review closed as published counts a file as reviewed. `status` reports coverage (the share of files a
published review has reached, by area and by kind, the oldest never-reviewed files and the files changed
since review) and scores each review: the lens half by how many of the operator's comments it predicted, the
fresh half by how many of its points the operator endorsed. Coverage is reported, not targeted.

## How it fails

Every refusal is one line on standard error beginning `cr: `; `pick` and `count` print one JSON object
instead when `--json` was given. The text after the prefix:

| Trigger | Message | Exit | What clears it |
|---|---|---|---|
| Unknown verb | ``unknown command `<x>`; the commands are <list> (see -h)`` | 2 | A listed verb |
| Unknown flag | ``unknown flag `<flag>` for `cr <verb>` (see -h)`` | 2 | A flag the verb takes |
| A bare positional | ``positional argument `<arg>` is not accepted; name it: `<flag> <arg>` `` | 2 | Naming it |
| `count` without `--regex` | `count needs --regex <re>` | 2 | Giving it |
| `count` with a bad pattern | `--regex "<re>" is not a valid regular expression: <error>` | 2 | A valid pattern |
| `--aim` matched nothing | `--aim "<x>" matched nothing at commit <sha>`, then one `  tried <resolution>` line each | 2 | An aim that names a path, crate, type or words present at that commit |
| `pick`: nothing drawable | `no unit is drawable: all are excluded or reviewed at their current blobs or in flight`, or with an aim `every unit the aim matched is excluded or reviewed at its current blob or in flight` | 1 | A unit changing, or a review in flight closing |
| `open --count 0` | `--count must be at least 1` | 2 | A positive count |
| `open --scheduled` while a scheduled review is not closed | `scheduled review <NNN> is <state>; it must close first (cr close --review <NNN>)` | 1 | `cr close --review <NNN>` |
| `open`: fewer drawable units than asked | `only <k> of <n> units are drawable: the rest are excluded, in flight, or reviewed at their current blobs` | 1 | A smaller `--count` |
| `--review` is not three digits | `review number "<x>" is not three digits, as in 001` | 2 | A number such as `001` |
| `seal` on a review whose state is not `staged` | `review <NNN> is <state>, not staged; only a staged review can be sealed` | 2 | Sealing a staged review |
| `seal`: the unit no longer exists at the recorded commit | `review <NNN>'s unit <id> is not drawn at <sha>; close it (cr close --review <NNN>) and stage it again (cr open)` | 2 | Close and restage, as the message says |
| `seal` with empty standard input | `stdin is empty; stdin is one JSON object {"does": "<sentences>", "look_first": "<sentences>", "lens": [{path, line, body}, ...], "fresh": [{path, line, body}, ...]}` | 2 | The object on standard input |
| `seal`: `does` or `look_first` missing | `` `<key>` is missing or blank; `` followed by the same shape sentence | 2 | Supplying the key |
| `seal`: a cover field contains a heading line | `` `<key>` has a line starting `## `, which would be read as a section heading of the cover note `` | 2 | Removing the heading |
| `seal`: `lens` or `fresh` malformed | `` `<key>` is missing or not a JSON array of {path, line, body}: <error> `` | 2 | A well-formed array |
| `seal`: a half has no comments | `` the `<half>` half of the sealed review is empty: each half needs at least one comment `` | 2 | At least one comment in each half |
| `seal`: a comment names a file outside the unit | `comment path "<path>" is outside the unit`; on a resumed seal the same close-and-restage advice is appended | 2 | A path among the unit's files; on a resume, close and restage |
| `seal` again with different content | `review <NNN> is already sealed with different comments; a sealed review is not replaced` (or `… with a different cover; …`) | 2 | The original input, or a new review |
| `seal` resumed without a stored cover | `review <NNN> has no cover.json; supply the cover again.` followed by the shape sentence | 2 | The cover on standard input |
| The stored sealed file changed | `<path> no longer hashes to the sealed review recorded for review <NNN>` | 1 | Restoring the file; `cr` will not post altered content |
| A cover section has no text | `the cover note has no text under "<heading>"; nothing is sent to the reader` | 2 | Text under that heading |
| `unseal` on a review that is not open | `review <NNN> is <state>; only an open review can be unsealed` | 2 | An open review |
| `unseal`, `thread`, `reply`, `findings --post` before `seal` | `review <NNN> has no collection; seal it first` (`… no collection to post on; …` for `findings`) | 2 | `cr seal` |
| `unseal` before the operator published | `review <NNN> is not published in the reader; it waits on his Publish` | 2 | The operator publishing in the reader |
| `thread` or `reply` with a thread of another collection | `thread <id> is not on a document of review <NNN>` | 2 | A thread of this review |
| `reply` with blank standard input | `the reply is empty; give its text on stdin` | 2 | Reply text |
| `finding`: input is not a finding | `stdin is not a finding {id?, words, comment_id?, exemplar: {path, line}, kind, rule, scope, became, generalised_by?, endorses?}: <error>` | 2 | A well-formed object |
| `finding`: exemplar outside the unit or past the end of the file | `exemplar path "<path>" is outside the unit of review <NNN>`, or `exemplar line <n> is past the end of <path> at <sha> (<total> lines)` | 2 | A location inside the unit |
| `finding`: an id that does not exist | `finding <id> does not exist in review <NNN>; omit id to record a new one` | 2 | Omitting the id |
| `findings` with the findings directory unset | `SPIRA_CR_FINDINGS_DIR is empty; name the findings directory in the config, it has no default` | 2 | Setting the key |
| The repo map lacks the home repository | `the repo map has no path for the home repository "<repo>"`, or `the repo map names no base for the home repository "<repo>"` | 1 | A complete repo map row |
| The publish remote has no URL | `remote "<remote>" (SPIRA_PUBLISH_REMOTE) has no URL in <root>: <git error>` | 1 | A configured remote |
| The reader is unconfigured, refuses or does not answer | The `margin-client` message, unchanged | 1 | See [margin-client](../margin-client/README.md) |

`finding` has three further shape refusals (a `fix` finding scoped beyond the unit, a malformed
`generalised_by`, and an `other` finding naming a statute without it), each exit 2 with a sentence stating
the rule. A `seal` that failed after some posts succeeded is cleared by running `seal` again with the same
input: `progress.json` records which posts already landed.

## How it is tested

Unit tests (`src/tests.rs` and `src/tests/`) run every verb through `cli::run` over ports that replace the
outside world: an in-memory `FixtureTree`, `FakeMargin` from `margin-client`, fixture bead and registry
ports, a virtual clock and a committer that commits nothing. Not covered: a live Margin reader, which
`margin-client` covers by a recorded session.

See the group document: [Cockpit](../docs/components/cockpit.md).
