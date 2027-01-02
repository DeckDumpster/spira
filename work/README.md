# work

`work` is the one program a dwarf's model session can run to act on its bead. A session's `PATH` holds
`work` and the toolchain and nothing else that reaches the stores, so reading the bead, leaving a note,
asking a question, filing a follow-up and handing the work on all go through this client. It exists to keep
the session bound to exactly one bead and to keep every write behind the lifecycle service's broker. The
`dwarf` runner puts it on the session's path and sets `SPIRA_WORK_BEAD_ID`; `work` shapes each verb into a
request and sends it over the `spira-lc` socket, where the broker decides whether the session's persona may
run it. It holds no database connection code.

## Interface

One program, `work <verb> [args…]`. `--help` or `-h` anywhere prints the verb's manual entry and does
nothing else.

Verbs handled locally, with no socket:

| Verb | What it does |
|---|---|
| `prime` | Prints the whole manual, generated from `help.rs`, plus a warning for each program `review` or `checks` would not find. |
| `help <verb>` | Prints one verb's entry: what it does, arguments, checks, and each refusal with its fix. |
| `law [<part> \| <part>.<n> \| §<part>.<n> \| <slug>]` | Prints the statute book from the wiki checkout; follows superseded numbers and retired slugs. |
| `statute-check "<plan>" \| -` | Checks a plan against the statute registry; records the plan and matching slugs as a note on the bead. |
| `crates [<base>]` | Prints `-p <crate>` words for the crates the diff touches plus their direct dependents. In a box, `crates --add` gets a crate (see [A boxed session's crates](#a-boxed-sessions-crates)). |
| `checks [--list]` | (In a box, see [A boxed session's checks](#a-boxed-sessions-checks).) Runs the repository's `[[check]]` rows from `.spira/checks.toml`, plus one `fence-<name>` row per fence in `gate.steps`. |
| `review [--timeout S] [--base REF] [--input]` | Runs one read-only reviewer session over the bead text and the branch diff; prints findings. In a box the session's own tool reviews, run by the host (`dwarf/README.md`, "A session in a box"); `--input` prints what it is given and starts nobody. |
| `test [-p <crate>]… [args]` | Runs tests with `cargo nextest` under the test sandbox; with no target flag, the unit tier. Where the worktree has no sandbox it runs the repository's suite with `testenv` (see [Tests](#tests)). |

Verbs bound to the session's own bead (refused without `SPIRA_WORK_BEAD_ID`):

| Verb | What it does |
|---|---|
| `show` | Prints the bead: cover sheet, description, labels, notes, children, last red. |
| `issue #n \| <owner>/<repo>#n \| <address>` | Prints a GitHub issue and its comments, for a repository of the same owner as the item's. |
| `sheet - \| --body-file <file>` | Hands in the cover sheet (Skuld). |
| `stack-on <sibling-id>` | Merges an unlanded sibling's tip into the branch and records the stack. |
| `logs [<entry> <file>]` | Lists or prints the kept output of the steps that sent the bead back. |
| `note <text> \| -` | Adds a note. |
| `cite-check -` | Judges a commit message on stdin: refuses one citing a bead id the store does not hold. |
| `blocked "<question>" --default … [--class … --class-basis …] [--to concierge]` | Holds the bead and files an ask. |
| `ack <amendment-id> --accept \| --decline` | Answers a live amendment. |
| `file-followup "<title>" --repo <name> --body-file - [--priority N] [--blocks …] [--defect …]` | Files a child bead for work that cannot ride this branch. |
| `split "<title>" --repo <name> --body-file - [--prerequisite]` | Files a piece of this bead's scope as a child or as a prerequisite. |
| `submit [--met … \| --contradicted … \| --short … --follow-on <id>] [--unit-red-on-base <bead>]` | Moves the bead to SUBMITTED after the local fences pass. |
| `done --delivers "<what>"` | Closes a bead whose deliverable is not a commit. |
| `superseded-by <successor-id>` | Requests retirement because another bead landed the work. |

Lane verbs are forwarded unbound and are run by the broker only when the persona's allow row names them:
`ask`, `read`, `list`, `search`, `open-items`, `note-on`, `file`, `sop`, `mender`.

Exit codes: 0 answered; 2 "cannot tell" (nothing was sent or no answer came; a retry is safe); 3 refused;
`review` uses 124 for a timeout and 3 when it cannot run. Any other code is the broker's own.

Environment and config: `SPIRA_WORK_BEAD_ID` (the binding), `SPIRA_RUNE` or `SPIRA_WORK_ACTOR` (the actor,
default `dwarf`), `SPIRA_LC_SOCKET`, `SPIRA_ID_PREFIX`, `SPIRA_AGENT` and `SPIRA_RUN` (for `review`), `SPIRA_WIKI` and
`SPIRA_LAW_BOOK` (for `law`), `SPIRA_STATUTE_GUARDS` and `SPIRA_STATUTE_DIR` (for `statute-check`),
`CARGO_TARGET_DIR`, `SPIRA_METRICS_ENDPOINT`. Callers: the model session, and the `commit-msg` hook, which
runs `work cite-check -` inside a dwarf session.

## Tests

A worktree that holds `tools/test-sandbox/runner` has its Rust tests run with `cargo nextest` under it.

Any other repository has its declared suite run as `testenv <commit> <repo>` with no `--suites`: the check
policy's gate checks if it has one, else the default tiers of `.spira/testenv.toml` (testenv/README.md). The
verdict is testenv's and only green exits 0. testenv tests the branch's last commit, so uncommitted and
untracked files are named as not tested. A repository that declares no suite (`reason=no-test-entry`) is told
so, which is not a pass. The suite is run whole, so any argument is refused. A session's wall-clock cap stands
still while testenv runs.

In a box the host makes this run, through the session door, on the box's commit. A repository with no check
policy has its tiers run as the commit declares them, in containers that are not cut off from the network.

## A boxed session's crates

A box has no network. `work crates --add <name>@<version> [--features a,b]` asks the host, through the
door's `test` answer, to put that crate of crates.io and what it needs into the host's crate cache,
which the box and its checks mount read-only (`dwarf/README.md`, "A session in a box"); `cargo add`
and the build then work offline. `work crates --add` takes only crates of crates.io. Before a box
starts, the host also supplies the crates of the branch's `Cargo.lock` files: crates of crates.io, and
any git dependency pinned to a commit in the `Cargo.lock` of the landing ref or where the branch
forked from it, fetching only that pinned commit into the host's git cache. A check policy's own image
does not mount that cache; it holds its own crates. Any crate that cannot be supplied — unknown, a
wrong checksum, a git dependency added or changed by the branch or not pinned to a commit, a pinned
commit the host cannot fetch, or another registry's crate that the host lacks — is refused by name
with the reason, and the session is told to `work blocked` rather than work around it.

## A boxed session's checks

A box's `work checks` is run by the host, through the session door, and never on the host's own
programs: each row, the `cargo metadata` behind `{affected}` and `repo-contract check` run in an
offline container (testenv/README.md, "A repository with a check policy") on a checkout of the branch's
tip, holding its history and the base ref. Uncommitted changes are not checked. A row that applies
fixes comes back as a commit, made with no hook or filter defined, which the box then takes up.

The image is that of the first check of the repository's registered `isolation = "offline"` policy. It
holds `sh`, `git` and whatever the rows run; the release's `bin/` and `spira/` are mounted read-only
ahead of its `PATH`. Refused by name, before any row runs: no such policy, an image not on the host,
a row declaring `needs = ["network"]` (or any other need), or a dev shell the host cannot enter.

Where a row runs `npm` or `npx`, the host first fetches what every `package-lock.json` locks, as the
lock files stand where the branch forked from the landing ref: `npm ci --ignore-scripts` with the dev
shell's `npm` (else the host's) in a copy of the manifests alone, with nothing else of the host's
environment. Each row gets a private copy of that cache, from a read-only mount, and `npm` is offline,
so install scripts run in the container. Refused before any row runs, by name: a branch that changes a
`package-lock.json`, a lock naming a package that is not a registry's, and a fetch that fails. The
cache is kept in the worktree's git directory. Nothing else a check downloads is fetched.

Where the flake on the repository's landing ref declares a dev shell, the host evaluates it (cached as
for an unboxed run) and each row gets its variables, with its `PATH` ahead of the release's and the
image's; the store is mounted read-only. The branch's own `flake.nix` is never evaluated, so a change to
the dev shell takes effect for a box once it lands.

The container's config is the host's `[spira]` table whole, since a program there refuses any key left
undeclared, with this repository's registry entry alone. Two keys differ: `spira.path` also carries the
toolbox's `PATH`, and `spira.test_registry_path` names a copy of the host's test registry taken for the run.

The host's kept `deps-lint` answers are mounted read-only, and `WORK_KEPT_LINT_ANSWERS` names them: the
rule judges from those alone, and with none for the branch's own inputs it is printed as not run here
and left to the gate.

A check's container can start no container of its own, and is given no engine or socket for one. It is
told so (`WORK_NO_CONTAINERS`), and a fence that asks `spira/container-client.sh` for its backend, or finds
the backend unreachable for the testenv image, is printed as not run here and left to the gate: the
failure would be the runner's, not the branch's, and the gate runs the fence before the branch lands.
Every other result stands, a fence's own `could not run` for another cause included.

## State it owns

| Path | Format |
|---|---|
| `<gitdir>/spira-checks.pass` | A key (tip, base, and the checks file) recorded when `work checks` passes on a clean tree. |
| `<gitdir>/spira-check-record.json` | The unit-test record of a check row, read back for red test names. |
| `<run>/checks.log` | One line per check row run: what it cost, what it decided and what it compiled. |
| `<run>/<bead>.review-<n>.jsonl`, `.saga` | A review's raw output, and the saga read from it. |
| `<run>/review-summary.jsonl` | One line per review: tool calls, statute lookups and findings. |
| `<CARGO_TARGET_DIR>/spira-linted-<row>` | The crates the last run of a `--fix` clippy row selected. |
| `<CARGO_TARGET_DIR>/fence-tree/` | The kept fence checkouts. |
| `<CARGO_TARGET_DIR>/spira-row-units` | The running row's cargo artifact lines. |

Everything else it changes is changed by the broker on its behalf.

## How it works

**The manual is the code.** `help.rs` holds one `Entry` per verb and one `R` variant per refusal. Code
refuses by naming an `R`, so every refusal `work` can print has an entry with a fix line, and `work prime`
prints exactly what the code does.

**Request shaping.** `lib.rs` is pure. `build_request_in` turns the typed verb into the argv the broker
expects: it inserts the bound bead (or `-` for an unbound lane verb), appends `--actor <persona>`, and
moves a body into the request's stdin. A caller may not pass `--actor`, `--stdin` or the internal
`--unit-red-tests`. At most one body is allowed per request (`--body-file`, `--reason-file`, `--why`, or a
lone `-`). A bound verb may name no bead other than its own; the exceptions are the successor of
`superseded-by` and the `--follow-on` or `--escalation` value of `submit` and `done`. Ids are recognised by
the installation's prefix, `SPIRA_ID_PREFIX`; a lane verb never reads the prefix.

**Transport.** `send` connects to the Unix socket named by `SPIRA_LC_SOCKET`, retrying for up to 30 seconds
while no store answers. It writes one JSON line (the argv array) and reads one header line
`{exit_code, len}` followed by `len` bytes of output. A request is never resent once written; only the
read is retried, in 2-second slices, until the deadline (30 seconds, or 310 seconds for verbs that run a
harness tool or file a bead). If the reply is a queue receipt, `answered` polls `work-request show <id>`
until the recorded request has an answer.

**Submit.** `submit` never accepts a tip from the caller: it reads `refs/heads/spira/<bead>` (falling back
to `HEAD`). Before anything is sent, these local fences run in order and any failure exits 3:

1. The repository's checks, unless `work checks` already passed at this exact tip on a clean tree. A row
   with the word `--fix` runs first and `apply.rs` commits what it changed, so the tip sent includes it.
   `--unit-red-on-base <bead>` waives a failing unit-tests row that is also red on the base and sends the
   failing test names with the request.
2. The scratch fence (`scratch.rs`): the branch must not add any path under `.runtime/session-tmp-*`.
3. The contract fence (`contract.rs`): outside the home repository, a branch that edits `flake.nix`,
   `flake.lock` or a `.spira/` contract file must leave the repository contract met.
4. The reads fence (`reads.rs`): in the home repository, a branch may not delete something the active
   release still reads.

The request then carries the tip and, when the session owns one, its build directory. The broker applies
the lifecycle transition and its own rules (verdict flags for a bead with a `Target:` line, the rune's
`RUNE_WORKING_EXITS`).

**Checks.** Each row has a name, a command, a budget and optionally `build` (a package of the repository
whose binary is the program) and `deferred_to`. Programs resolve from the release's `bin/`, never the
session's `PATH`, except in a tree whose flake declares a dev shell, where rows run in that shell's
environment (`trusted.rs`). `{affected}` expands to `-p` words for the crates the diff touches and their
dependents, or `--workspace` when a workspace-wide input changed; `{branch}` to the current branch. A row
cut at its budget fails, unless it declares a later stage, in which case it is reported as deferred and no
pass is recorded. Every row runs; the exit is non-zero if any failed.

Each `fence-<name>` row runs the release's `gate fence-run <name> ... --left-to-gate` and builds nothing; the
fence's own programs (`lifecycle-guard`, `gate`) are the release's too. The `gate` row runs `fixture-config` and not
`spawn-tally`, which compiles: it prints that spawn-tally was not run here and that the gate judges it, as the gate and
the round do, and its rule is in the builder's prompt. A finding from a check whose own source
the branch changes (`lifecycle-guard/src/`, `gate/src/fixture.rs`, `spira-config/src/`) is printed with the
changed file and passes: the gate judges it with the branch's own program. A step calling a `gate` subcommand the
release does not list passes the same way, without the release's `gate` being started with it. A program the
release lacks fails the row, naming it. `ran=` in `checks.log` and the `check_seconds` metric run from the moment
`work` turns to the row, so crate selection and a declared `build` are in them.

**Reuse.** A repeat run compiles only what changed, and what cargo holds of the rest is replayed, findings
included. `cargo clippy --fix` rebuilds everything it is given, so a `--fix` clippy row runs as declared only
the first time in a build directory. After that `reuse.rs` runs it without `--fix` for the verdict, reads the
suggestions from a second, fully fresh run, applies the machine-applicable ones and judges again, undoing
fixes that stop the tree compiling. A crate that run first saw selected is built again
(`gate::units::forget_unlinted`): clippy lints nothing it built only as a dependency. Fence checkouts are kept
under `CARGO_TARGET_DIR`. For each row `work` makes `spira-row-units` in the build directory, each compiling
step appends cargo's artifact lines to it, and `checks.log` names the workspace crates from it as `compiled=`
and `fresh=`.

**Review.** `review.rs` reads the bead through `work show` and the diff from git, and launches the agent (the
persona's `agent`, else `SPIRA_AGENT`) with the reviewer prompt compiled into the binary and the persona's
configured model. When the session ends it reads the agent's output through
[`saga-claude`](../saga-claude/README.md) into a saga and prints the last `turn_ended` entry's final words.
It has findings only when the agent exited 0 and those words are not empty.

With `spira.home_repo_ships_release` `false`, a submit to the Home repository is not judged against the active release's commit, so a release that is not a commit of the repository does not refuse it; the submit's other checks are unchanged.

## How it fails

| Trigger | Printed | Exit | Clears with |
|---|---|---|---|
| No verb | usage with the verb lists | 2 | Name a verb. |
| Bound verb with no binding | `cannot tell: SPIRA_WORK_BEAD_ID is not set` | 2 | Run inside the bead's session. |
| `SPIRA_ID_PREFIX` empty or unreadable | `cannot tell: spira.id_prefix … cannot be used` | 2 | Set the prefix. |
| No store answers the socket within the wait | `store not running: nothing was sent; waited Ns` | 2 | Retry. |
| Socket fault or no reply in time | `cannot tell: <error>` | 2 | Retry; nothing is assumed recorded. |
| Unknown verb, reserved flag, foreign bead, two bodies, unreadable body | the entry's refusal text and fix | 3 | Follow the fix line. |
| `submit` with failing checks | `refused: the repository's done checks failed` | 3 | Fix, commit, submit again. |
| `submit` adding session scratch | names up to five paths | 3 | `git rm -r --cached .runtime`, commit. |
| `submit` leaving a contract clause unmet | names the clause line | 3 | Fix the contract files. |
| `submit` deleting something the active release reads | names it and the release | 3 | Land the change that stops the read first. |
| `checks` outside a worktree or with unreadable `.spira/checks.toml` | refusal naming the cause | 3 | Run in the worktree; fix the file. |
| `review` past its timeout | `timed out after Ns` | 124 | Longer `--timeout`, or submit without a review. |
| Broker refusal (verb not in the persona's allow row, lifecycle rule) | the broker's text | broker's | As the text says. |

## How it is tested

The unit tests and the old `tests/` programs were deleted to be rewritten under the new test-structure rules.
What remains is `tests/cli.rs`, which runs the built binary and links only `testkit`. The broker side of every
verb is tested in `spira-lc`, not here.

See also [the group document](../docs/components/dwarves-and-work.md).
