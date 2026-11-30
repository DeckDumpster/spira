# gh-intake — GitHub issue triage gate

Replaces `spira/gh-intake.sh` (385 lines, deleted, sp-8fsql). One binary, `gh-intake`, the
same argv shape (`gh-intake [--dry-run]`) and the same environment variables. Written from
the script's intent and its one real caller (`systemd/spira-gh-intake.service`), not ported
line by line (law-rust-rewrites-start-from-intent).

Bidirectional since sp-j3fim ("wave 4.31"): §§1-6 below are the one-way ingest gate as
originally written; §7 is the write-back half — `gh-intake closeout` and
`closeout-pending`.

## 1. Intent

A public GitHub tracker feeds Spira's work queue without ever giving Spira write access to
GitHub or letting an untrusted stranger's issue text execute as an instruction. Every open
issue is triaged by GitHub's own access control — `author_association` — into a work bead
(trusted) or an untrusted record plus a digest (everyone else), with one escape hatch:
a trusted collaborator can apply the `spira:accept` label, checked again at promotion time
rather than trusted as a label alone (law-a-pattern-match-is-not-an-identity-check).

Re-running never double-files: the external ref (`github:<repo>#<n>` /
`github-untrusted:<repo>#<n>`) is the join key, exactly as gh-intake.sh keyed it.

## 2. What is deliberately NOT touched

- **No caller-chosen credential.** `Http::get` (`ports.rs`) has no parameter through which a
  token could travel; `real.rs`'s `RealHttp` attaches the forge GitHub App installation token
  (`broker token`, minted once per run, never logged) to every request, and never reads
  `GITHUB_TOKEN` or any personal token. Unauthenticated calls share GitHub's 60/h per-IP
  budget with everything on the host. `spira/test-gh-intake.sh` case 3 checks it
  behaviourally: a stub HTTP server records every header a real run sends.
- **`repo_root`**, unported: `spira/lib.sh` is last in the rewrite order (the inventory,
  group 4 — "leave lib.sh alone" is still Ryan's standing instruction). `RealRepo` shells
  out to `bash -c '. lib.sh; repo_root "$1"'`, the identical boundary gate-check's Rust port
  already draws around this same function.
- **`mail`**, a subprocess call (operator surface). Called by bare name, stdin piped, the
  same boundary the bash script used against `mail.sh` before it was rewritten and retired
  by sp-ooh1k (a `mail.sh` compat symlink remains for callers outside this tree, but this
  crate's default already points at the real binary).

## 3. Contract

### 3.1 Invocation

`gh-intake [--dry-run]`. `-h`/`--help` prints usage and exits 0. Any other argument is a
refusal, exit 2 — unchanged from the bash.

### 3.2 Environment

| var | default | meaning |
|---|---|---|
| `SPIRA_DB` | *(required)* | the beads store; missing is a refusal, exit 1 |
| `SPIRA_MAIL_BIN` | `mail` | the digest mailer |
| `SPIRA_HOME` | `.` | where `lib.sh` lives, for `repo_root` |
| `SPIRA_GH_INTAKE_REPO` | *(empty)* | `owner/repo` to ingest in addition to every registered repo with a GitHub remote; empty with none registered is a real no-op, exit 0 |
| `SPIRA_GH_INTAKE_BEAD_REPO` | *(empty)* | the `repo:` label and repo-map lookup; required whenever `SPIRA_GH_INTAKE_REPO` is set, an empty value is refused |
| `SPIRA_SCOPE_LABEL` | `spira` | the label a rune's predicate reads |
| `SPIRA_SKULD_LABEL` | `draft` | the Skuld partition label a work filing carries |
| `SPIRA_GH_INTAKE_PRIORITY` | `1` | must be `0`-`4`, checked before anything else runs |
| `SPIRA_GH_INTAKE_API` | `https://api.github.com` | the API base, for a fixture server |

### 3.3 Flow

1. Targets are `SPIRA_GH_INTAKE_REPO` (filed against `SPIRA_GH_INTAKE_BEAD_REPO`) plus every
   repo-map entry whose checkout has a GitHub remote (`origin`, else the first), filed against
   that entry. No target → log and exit 0. Steps 3–7 run per target; a refusal on one does
   not skip the rest, a rate-limit deferral ends the pass. A repo is read for the first time
   when it has no `Seen` file and no bead carries its ref prefix: its open issues are written
   to `$SPIRA_RUN/gh-intake.seen/` and nothing is filed; later passes skip those numbers.
2. With `SPIRA_GH_INTAKE_REPO` set, an empty `bead_repo` is refused by key before anything is
   resolved or fetched. Otherwise `repo_root(bead_repo)` must resolve AND hold a `.git` — otherwise refuse (exit 1) with the
   same remediation text the bash gave (add to the repo-map, or set the bead-repo override).
3. `bd list --all --json`: total beads must be `> 0` (a positive control — a store that
   reports zero is refused as *broken*, never read as *empty*,
   law-absence-needs-a-positive-control) and the `github`-prefixed subset splits into
   known work (has the scope label) and known untrusted records.
4. Page `GET /repos/:r/issues?state=open&per_page=100` up to 20 pages (2000 issues); a page
   that parses as a JSON object is GitHub's own error shape and is a refusal carrying that
   message; a page that is not JSON at all is a refusal with a fixed message. Pull requests
   (any object carrying a `pull_request` key) are dropped.
5. Each issue, in ascending number order:
   - Reopened (`state_reason`) with any bead carrying its ref, baseline numbers included →
     `reopen_verdict` over each bead's lifecycle row. While one is not terminal, or no reopen is
     newer than every one's last write, it is tracked (the note below). Otherwise it is new work:
     the reopen's actor stands in for the author (`actor_has_access` only), a trusted one files a
     request naming the earlier beads with the comments since the close fenced as data, and
     anyone else gets the untrusted record and the digest. A lifecycle or GitHub read that fails
     is a refusal, never an answer. A baseline number with no bead stays unfiled.
   - Already a known work bead (by ref) → note the re-ingest on the existing bead (or, under
     `--dry-run`, print what would be noted) and move on. No second bead, ever.
   - `author_association` in `OWNER`/`MEMBER`/`COLLABORATOR` → trusted outright.
   - Otherwise an author whose current access is admin/maintain/write (`actor_has_access`) is
     trusted too: a private org member reads as `CONTRIBUTOR` even to the App.
   - Otherwise, carrying the exact label `spira:accept` → resolve the actor who most
     recently applied it (the issue's events timeline) and check that actor's CURRENT access
     (org membership, then collaborator permission — `admin`/`maintain`/`write` only) before
     trusting it. The label's presence is never sufficient by itself.
   - Trusted → close any existing untrusted record for this issue (best-effort), then file a
     work bead: `--external-ref github:<repo>#<n> --labels <scope>,<skuld_label>,repo:<bead_repo>
     -t bug -p <priority>`, body = a first line asking Skuld to draft the builder item(s), then
     the issue text quoted between `[UNTRUSTED TEXT]` markers with its author and a SHA-256 of
     the body recorded above the quote. That "work bead" is a Skuld request: a builder item
     filed `--drafted-by` it carries the same `github:` ref, and landing that item closes the
     issue out. A refused create is warned with the store's own words.
   - Not trusted, and not already recorded → file an untrusted record: label
     `gh-untrusted` alone, priority 4, same quoting convention. Collected for the digest.
6. A non-empty batch of NEW untrusted records (real run only) → one digest mail to
   `operator`, `--kind note`, listing each with a 3-line body preview.
7. **The post-check** (real run only): re-read the store; any `github:`-prefixed bead now
   missing the scope label is a refusal (exit 1) naming every offending id — filed work that
   no rune can claim is treated as not having been filed correctly at all.

### 3.4 Ports (`ports.rs`)

`Http`, `Bd`, `Lifecycle`, `Repo`, `Mail` — five traits, no credential anywhere in any of their
signatures. `logic::run()` takes `&dyn` references to all five plus a `Config`, and is
otherwise pure: every test in `tests.rs` drives it through fakes, replacing the bash's
`GH_INTAKE_LIB=1` source-and-call-directly seam (dispatch.md, "GitHub triage/dedup") with
ordinary dependency injection — the actual boundary law-prefer-the-real-dependency asks for,
rather than an env var that turns half the script into a library.

## 4. Parity — named differences from the bash

- **A page whose body is not a JSON array or object** (extremely unlikely from GitHub, never
  observed) is refused here; the bash's python would call `len()` on whatever it decoded
  (a string's character count, say) and could misjudge whether to keep paging. Fail-closed
  is the documented replacement.
- **An issue object missing a `number` field** is skipped, not fatal; the bash's python
  would raise an uncaught `KeyError` inside the page's `for` loop, losing every issue on that
  page silently (mapfile then sees truncated or no output). GitHub has never been observed
  to omit `number`; this only matters against a hostile or badly broken fixture server.
- **`bd list --all --json` failing to invoke at all** is reported as "could not read the
  store" here, distinct from "the store reports zero beads." The bash conflated both into
  the zero-beads message (its python printed `0` on any parse exception). Both are still
  refusals with exit 1; only the wording differs, and the more specific wording is the
  positive-control discipline this codebase already asks of every other fail-closed check.

No other behavioural difference is intended. Everything else — argv, every environment
variable and its default, the triage decision tree, the external-ref join keys, the label
sets, the priority bands, the digest shape, the post-check — is load-bearing and preserved.

## 5. Tests

`cargo test -p gh-intake`: 18 tests over `logic::run` and the pure `model.rs` predicates —
trusted creation, idempotent re-run (note not a duplicate), untrusted recording plus digest,
PR exclusion, `spira:accept` promotion both ways (access granted / denied), `--dry-run`
makes no store writes, pagination across a full page, an unresolvable repo-map entry, a
zero-bead store, an API refusal surfaced rather than swallowed, and the post-check catching
a store-side labelling defect. No network, no real `bd`, no real `mail.sh`. §7.7 below
covers the closeout half's own 20.

## 6. Callers repointed

- `systemd/spira-gh-intake.service`: `ExecStart=@SPIRA_PROD@/gh-intake.sh` →
  `ExecStart=@SPIRA_PROD_ROOT@/bin/gh-intake` (sp-gypjk's own convention — the same one
  `sentinel`/`queue`/`dwarf`/... already use). `gh-intake` is a workspace `[[bin]]` target,
  so `build-tarball.sh --workspace`/`--bin-dir` ships it with no new flag.
- `spira/test-gh-intake.sh` is rewritten as a thin T1 wiring smoke test of the real binary
  (§5 lists what it and the cargo suite each cover) rather than sourcing the deleted
  script's functions under `GH_INTAKE_LIB=1`.
- `spira/config-fence-allow`'s `spira/gh-intake.sh` entry is removed along with the file it
  named; `spira/test-gh-intake.sh`'s entry stays — that file still exists.
- `spira-lint`'s `gh-intake-lint` rule is retired (deleted from `all_rules()`, its module and
  source file removed) along with every caller that named it by string: `gate.steps`'s
  comment, `.github/workflows/gate.yml`'s `spira-lint --only gh-intake-lint` Lints step,
  and `spira/repo-map.example`'s illustrative gate-string comment.

## 7. The closeout half

The write-back complement to §§1-6's one-way ingest. Intake holds no credential; this half
runs only from the credentialed side, and sends GitHub nothing but a commit sha/subject
(already public) or a fixed sentence (law-beads-is-never-public).

The lifecycle store records a pending closeout (`gh-closeout/<bead>`) in the transaction that
moves a bead whose external reference starts with `github:` to LANDED, SUPERSEDED or DROPPED.
Nothing here finds work by listing beads: the drain reads the pending rows, then each bead by
id.

### 7.1 Invocation

```
gh-intake closeout <bead-id> <sha> <repo-path>   one issue, by hand
gh-intake closeout-pending                       one drain of the pending rows
```

The `intake.gh_closeout` runtime task runs the drain when `spira-lc gh-closeout pending` is
not empty.

### 7.2 The drain (`closeout::drain`)

Per row: LANDED comments on the issue with the delivery's sha, and closes it unless another
item on the same reference is in flight (§7.2.1). SUPERSEDED and
DROPPED follow `provenance::trace` over point reads: a settled non-landing outcome is
reported on the issue; a landed successor closes it with the successor's sha; a successor
still in flight leaves the row untouched; anything else asks the operator once (unless §7.2.1
says the issue waits or closes), and the ask's id is recorded on the row (`gh-closeout asked`), which is what stops a second ask. A row with
an ask is done once its issue is closed on GitHub (the ask is closed by id) or the ask is
answered. A failed GitHub call leaves the row and bumps `attempts` (`gh-closeout failed`); the
next drain retries it. The comment is posted once however often the close is retried
(`$SPIRA_RUN/gh-reported/<id>`); `gh-closed/<id>` marks a settled issue.

#### 7.2.1 One issue, several items

One intake request may be drafted into several items, each carrying the request's `github:`
reference. Before any settlement is told to the issue (a landing through `gh_issue_closeout`,
so both the drain and the hand run; a settled non-landing outcome; a broken trail),
`Bd::by_ref` reads every bead on the reference; the siblings are all of them but the settling
bead and the one labelled `SPIRA_SKULD_LABEL`. An item superseded by another on the
reference is not counted beside it, and a supersede group posts once: a settled non-landing
outcome is not commented when a supersede partner (any item joined to it on the reference by
supersedes, through any chain) has already posted. A chain that passes through items off the
reference joins its two ends on it; a bead off the reference is never a partner. The silent
row is marked as having posted and still does its own close-or-leave-open step. A lookup that fails, or does not list the
settling bead, says nothing, closes nothing, asks nothing and counts an attempt.

While any sibling's trail is pending, the issue stays open, nobody is asked, and
`$SPIRA_RUN/gh-left-open/<id>` finishes the row. A landing comments its commit and how many
items have landed; a settled outcome comments itself and how many items have settled; a
broken trail posts nothing.

The last settlement closes the issue if any item on it landed or has an outcome that closes
an issue (`ExternalOutcome::closes_issue`):

- A landing comments every landed commit and closes; for a bead with no sibling that is its
  own commit alone.
- A settled outcome comments itself followed by every landed commit. When no item closes the
  issue, it comments itself and leaves the issue open.
- A broken trail comments every landed commit (nothing, when no item landed) and closes,
  with no ask. When no item closes the issue, it asks the operator, once for the issue: a
  row on a reference that another pending row already has an ask out for is finished.

Items settling in one drain are each "last". One that finds a shared issue already CLOSED
does not close it again; a settled outcome then comments only itself, and a landing or a
broken trail comments nothing.

### 7.3 Ports

`Closeouts` (pending, done, asked, failed), `Lifecycle` (`bead` by id only), `Bd`
(`by_ref`, `show_json` by id, `close`, `dep_remove`/`dep_relate`), `Gh`, `Git`, `Repo`, `Mail`.
`Mail::send_question` returns the ask bead's id. `$SPIRA_RUN`'s markers are plain `std::fs`.

### 7.4 Tests

`closeout::tests`: a drain over a LANDED, a won't-fix DROPPED and a SUPERSEDED-then-LANDED row
records only `pending`, `bead`, `show_json`, `by_ref` and `done`, comments once per issue, and a second
drain does nothing; a failed close keeps the row with `attempts` bumped and the next drain
closes once; a successor in flight leaves the row; an unnamed drop asks once; an ask whose
issue closed on GitHub is closed by id. With two drafted items the first landing comments and
leaves the issue open and the second closes it naming both commits; an unreadable sibling
lookup closes nothing. A moot item beside one in flight leaves the issue open; a last
won't-fix or unnamed drop closes it naming the earlier landing, with no ask; an unnamed drop
that settles first is silent and the later landing closes; a last unnamed drop beside only a
moot item closes with no empty comment; an unreadable lookup on a moot or unnamed-drop row
says and asks nothing; items settling in one drain close once; a superseded pair is counted
once and posts one comment, in flight, when last, and when the supersede follows its
successor's settlement, which still closes the issue; a supersede chain or fan-in of three
posts one comment in every drain order; a supersede through an item off the issue posts one
comment in either drain order; drops no supersede joins post one each; a failed close of a
last unnamed drop is retried without a second comment; unnamed
drops that nothing closes ask once. All against fakes.
