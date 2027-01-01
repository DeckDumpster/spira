# rebase-stale

`rebase-stale` brings one finished branch up to date with its landing ref when nobody is working on it. A
bead's branch is certified at one base; by the time a round would take it the base has often moved, and a
branch that no longer merges cannot join a round. Most such conflicts are mechanical: two branches each
appended a line to the same list. This program rebases the branch in a scratch worktree, resolves the
mechanical conflicts by rule, gates the result, and moves the branch only if the gate is green. It is called
by [`queue`](../queue/README.md) (`rebase-waiting`), [`batcher-cut`](../batcher-cut/README.md),
[`sift`](../sift/README.md) and shell shims; it calls git, `cargo`, `queue submit` and
[`hel`](../hel/README.md). See [rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The program is `rebase-stale`.

| Invocation | What it does |
|---|---|
| `rebase-stale <bead-id> [repo]` | rebase the bead's branch onto its landing ref and gate it |
| `rebase-stale rebase-branch <branch> <onto> <repo> <name> [<format-cmd>]` | rebase one branch with mechanical resolution, no gate |
| `rebase-stale recut-onto <branch> <onto> <repo> <name>` | replay a branch's own commits onto a new base |

| Exit of the main form | Meaning |
|---|---|
| 0 | the branch is current, or was rebased and gated green |
| 1 | a real conflict; the bead is reopened with the conflicting hunks quoted |
| 2 | the gate is red at the new tip; the branch is restored and the bead reopened with the gate's output |
| 3 | not attempted: a dirty or foreign worktree, no scratch tree, or the gate gave no verdict |
| 4 | not attempted, worth asking again: another run holds the lock, or the branch has a live holder |

`rebase-branch` exits 0, 1, 2 (usage) or 3 (no scratch worktree could be taken, so the branch was not judged)
and on failure prints three lines: the failure, the conflicting files and
the reason for a refusal. `recut-onto` prints the count of commits applied and the conflicts, or one of the
words `no-base`, `no-branch`, `no-worktree`, `no-merge-base`.

Config keys: `SPIRA_RUN`, `SPIRA_REBASE_STALE_LOG`, `SPIRA_REAPLOG`, `SPIRA_GIT_NAME`, `SPIRA_GIT_EMAIL`.
From the environment: `SPIRA_HOME` and `SPIRA_FORMAT_TIMEOUT` (300 seconds by default).

## State it owns

| Path | What it is |
|---|---|
| `<run>/rebase-stale.<tag>.lock` | one run of the main form per repository at a time |
| `<run>/worktree/.rebase-stale.<tag>` | the scratch worktree for the main form |
| `<run>/rebase.<repo>.lock` | one `rebase-branch` or `recut-onto` per repository at a time |
| `<run>/worktree/.rebase.<repo>` | the scratch worktree for `rebase-branch` and `recut-onto` |
| `<run>/rebase-stale.target` | the build target for files that are regenerated |
| the log named by `SPIRA_REBASE_STALE_LOG` | one line per run with its outcome |

## Resolving into a round

The library also serves a cut that must keep a conflicting member in its round. `merge_into::resolve_into`
merges the onto side into the member's certified tip in a scratch worktree, applies the same rules, refuses
a result that drops a line either side added, and commits one merge commit naming the bead; the tip stays an
ancestor of the result. `move_branch` then moves `spira/<id>` by compare-and-swap after the holder check.
`batcher-cut` and `queue` call it for local and forge rounds alike.

## How it works

The main form resolves the repository and its landing ref and takes the branch `spira/<id>`. If the branch
already contains the landing ref the outcome is `current` and nothing else happens. Otherwise it takes the
lock, waiting up to 60 seconds.

Before touching anything it classifies who holds the branch's worktree. The witnesses are pidfiles, leases,
the bead's lifecycle state. A hand session that must keep its worktree writes `<run>/hold-<id>.pid`.

| Holder | Meaning | Action |
|---|---|---|
| none | no worktree | proceed |
| leftover | a clean worktree under `<run>/worktree/` that nobody is in | proceed; after the branch moves the worktree is brought along with `git reset --hard`, never removed |
| live | a dwarf or process is working there | not attempted |
| dirty | a leftover with uncommitted or untracked changes, an unreadable status, or a rebase or merge in progress | not attempted |
| foreign | checked out outside `<run>/worktree/`, such as an operator's checkout | not attempted |

A worktree that a finished dwarf left checked out on the branch is a leftover, not a holder: "checked out
somewhere" is not read as "live". Any one of these witnesses makes the holder live:

| Witness | What says somebody is home |
|---|---|
| `<run>/hold-<id>.pid` | names a live process |
| `<run>/dwarf-*-<id>.pid` | names a dwarf whose identity lease is still running |
| the bead's lifecycle state | is a working state: the lease has not been released |
| the lifecycle store | did not answer, so absence of a claim proves nothing |

The witnesses are also asked about the worktree directory's own name when it differs from the bead id,
because a child bead's directory can hold its parent's branch. A registration that points at a directory
that no longer exists counts as no holder.

The main form never creates a worktree named after a bead, never removes any worktree but its own scratch and never checks out
`spira/<id>`. All of its work happens on a detached head in the scratch worktree, and the branch then moves
by a compare-and-swap `git update-ref` from the old tip to the new one. So no second worktree ever holds a
bead's branch, and a branch that moved during the rebase is left alone. The holder is classified a second
time immediately before the ref moves.

Each scratch worktree is rebuilt from nothing by the run that holds its lock, so a git lock file or a
half-finished rebase left by a run that died does not outlive it. When the rebuild itself fails, git's own
message is in the log line's `reason=` and on stderr. `rebase-branch` and `recut-onto` are different: a leftover worktree
on the branch is salvaged through `hel` and then hard-reset.

The rebase runs in the scratch worktree with `merge.conflictStyle=merge`. At each stop every unmerged path
is classified; if any one path is not mechanical the rebase is aborted and the whole stop is a real
conflict, so nothing is half-resolved. In a union, the lines of the side being rebased onto come first and
the replayed commit's new lines follow. `Rules::standard` tries a mechanical resolution per file:

| File | Rule |
|---|---|
| `.gitignore`, `spira/conf.key-history` | union of the lines of both sides |
| `spira/conf.sh` | union of the key list; the result must pass `bash -n` |
| `spira-config/schema/spira.schema.json` | regenerated by running the schema generator |
| `Cargo.lock` | taken from one side, then repaired by `cargo metadata`, offline first |
| any other file | resolved only when every conflicting line is a comment or a pure insertion on both sides |

The last rule has two forms. A file whose two sides are both pure insertions against the common base is
resolved by keeping both; in a `.rs` file each inserted block must be brace-balanced, counting braces
outside strings, characters and comments, or the file stays a real conflict. Otherwise every line of every
conflict region on both sides must be a comment or blank in that file's comment syntax (`//` for Rust, C,
Go, Java and JavaScript sources, `#` for shell, Python, TOML and YAML, `--` for SQL and Lua). Markdown and
unknown file types have no comment syntax: prose is content. Derived files are regenerated after every
other path is resolved, and never merged. `Cargo.lock` is repaired with `cargo metadata`, which adds only
missing entries, and not with a regeneration that would re-resolve every dependency.

A file no rule resolves makes the conflict real: the requeue count is bumped and the bead is reopened with
cause `rebase-conflict`, its note quoting the conflict regions of each such file (at most 60 lines a file)
with the reason it was not mechanical. A rebase that ends without the landing ref as an ancestor of the
result is treated the same way.

Otherwise the branch ref is moved to the rebased tip and the tip is gated with `queue submit`, which on a
green gate records the certification itself. A green gate leaves the branch at the new tip and notes on the
bead that no dwarf session was used. A red gate moves the ref back and reopens the bead with cause
`rebase-gate-red`. A gate with no verdict, or a base that is itself red, moves the ref back and neither
reopens the bead nor charges an attempt. Whenever the ref moves, a leftover worktree follows it.

Each run appends exactly one line to the log,
`REBASE_STALE <UTC timestamp> id=<id> repo=<name> outcome=<word> reason=<text>`, where the outcome is
`current`, `busy`, `error`, `conflict`, `gate-red`, `clean` (rebased with no conflict) or `mechanical`
(rebased with rule-resolved conflicts). A call that fails before the repository resolves writes no line.
On exit 0 stdout carries one line, either `... already contains <landing ref> — nothing to do` or
`... rebased (<clean|mechanical>) and certified at <sha>`; on exits 1 to 4 stderr carries a one-line reason.

## How it fails

| Exit | What you see | What clears it |
|---|---|---|
| 1 | the bead is reopened; its note quotes the hunks | the dwarf resolves the conflict |
| 2 | the bead is reopened with the gate's output; the branch is at its old tip | the dwarf fixes the red |
| 4 | `busy`: the lock stayed held, or a holder was live | the holder ends; a later call retries |
| 3 | `busy` in the log: a holder was dirty or foreign | clear the worktree |
| 3 | the gate gave no verdict or the base is red | a later call retries once the base is green |
| 3 | no such repository, branch or landing ref, or the scratch worktree could not be prepared | fix what the message names; no log line is written for the first three |
| 3 | "moved while it was being rebased" | somebody pushed the branch meanwhile; a later call starts from the new tip |

A caller reads exits 3 and 4, and any exit outside 0 to 4, as "not attempted" and applies its own fallback.
| 1 from `rebase-branch` | three lines naming the failure, the files and the refusal | the caller decides |
| 3 from `rebase-branch` | `no-worktree`; stderr says why | a later call retries |

A regenerated file that fails to generate, or a `conf.sh` that fails `bash -n`, falls back to a real
conflict rather than a guess.

## How it is tested

Unit tests cover each resolution rule on literal conflict text, the holder classification from fabricated
witnesses, and the outcome mapping. Tests of the engine run real git in temporary repositories with a fake
gate. The regeneration rules that need `cargo` are covered only where a workspace is present.
