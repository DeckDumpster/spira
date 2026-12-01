# skew

`skew` answers whether the harness that is running is the harness that should be running. Three things can
drift apart: the activated release and the latest published one, the installed unit files and what the
templates render, and the harness's own repository and a copy of it vendored into another repository. Each
drift lets work pass a gate and never take effect. The scheduler's skew task links the library; the gate
calls `skew foreign`; the landing pass calls `skew refresh`; the deploy script calls `skew check`. `skew`
itself calls `git`, `release`, `units-install`, the forge's command-line client, the overrides script and
the `mail` crate.

## Interface

One program, `skew`. With no argument it runs `check`.

| Verb | What it does |
|---|---|
| `check [--escalate]` | Is the activated release the latest published one, and does its `MANIFEST` match? |
| `units` | Do installed unit files match what `units-install --diff` renders? |
| `refresh [repo] [--no-fetch]` | Bring a checkout, or the running release, up to its landing ref. |
| `gap [repo]` | How many commits is the checkout behind its landing ref? |
| `copies` | List every registered repository that carries a copy of the harness. |
| `foreign <repo> <base> <ref>` | Refuse a branch that changes a vendored copy of the harness. |

Exit codes of `check`, `units`, `gap` and `copies`:

| Code | Meaning |
|---|---|
| 0 | No finding. |
| 1 | A finding. |
| 2 | Unknown verb. |
| 3 | Could not check. Never to be read as "no finding". |

`refresh` returns 0, 1 (it declined, failed, or found `LOCAL-SKEW`) or 3 (it could not check). `foreign`
returns only 0 or 1: 1 means refused. Before any verb runs, an unresolvable configuration or a missing harness home exits 3.

Findings go to stdout; the reason a check could not complete goes to stderr. Callers capture stdout only.
`refresh` prints its progress and findings on stdout; why it could not check goes to stderr.

Keys read through `spira-config`: `SPIRA_RELEASES`, `SPIRA_RELEASE_REPO`, `SPIRA_GH_INTAKE_REPO`,
`SPIRA_GH`, `SPIRA_RUN`, `SPIRA_QUEUE_DIR`, `SPIRA_OVERRIDES`, plus the repository registry. Read from the
environment: `SPIRA_REPO`, `SPIRA_ALLOW_FOREIGN_HARNESS` (any non-empty value turns the `foreign` fence
off) and `SPIRA_INSTALL_SH` (a substitute for `units-install`).

## State it owns

All of it is plain files directly in the run directory `<run>`. `<digest>` is an FNV-1a hash, of the
condition key for the first row and of the checkout path for the others.

| File | Content | Written when |
|---|---|---|
| `<run>/skew.escalated-<digest>` | The condition key that was mailed. | An escalation is sent. Never removed by `skew`; a different condition has a different digest. |
| `<run>/skew.refresh-declined-<digest>` | A count of consecutive declined refreshes of one checkout. | Incremented on each decline; set to `0` when a refresh finds nothing to do or succeeds. |
| `<run>/skew.lock-clear-failed-<digest>` | `1` while a stale `index.lock` could not be removed, else `0`. | On the failure, and again when it clears. |
| `<run>/skew-refresh.log` | One appended line per alarm. | The third consecutive decline and every 180th after it; the first failure to remove a stale lock. |

An escalation also files a question to the operator's mailbox through the `mail` crate, which records its
own send attempt under the run directory. During a refresh `skew` writes temporary files
`<file>.spira-new.<pid>` inside the checkout and renames them into place, and may add a stash entry tagged
`skew-refresh-<timestamp>`.

## How it works

### `check`

The mode depends on what is installed.

**Checkout mode.** When `<releases>/current` is not a symlink the harness runs from a checkout, and `check`
prints the `gap` line for `SPIRA_REPO`. With `--escalate`, being behind escalates under the key
`v2:BEHIND=1`.

**Published-release mode.** `check` reads the commit from the activated release's `MANIFEST`, then finds the
release's tag: from the sidecar file `<releases>/.tags/<name>`, else by matching tags to the commit. The set
of release tags comes from the checkout's own git tags; when there are none, from the source
`SPIRA_RELEASE_REPO` names (falling back to `SPIRA_GH_INTAKE_REPO`): a local directory of tarballs with
`.tag` sidecar files, or a forge repository whose release list is read with drafts excluded.

| Finding | Meaning | Result |
|---|---|---|
| `NOT-LATEST` | The activated release's tag is not the newest. | Exit 1. |
| `MANIFEST-MISMATCH` | The tag points at a different commit than `MANIFEST` records. | Exit 1. |
| `CANNOT-VERIFY` | No tag found for the activated release. | Exit 3 if it is the only finding. |

A release-only install with no sidecar and no checkout cannot be asked the question; `check` says "not
applicable" and exits 0. This is not `CANNOT-VERIFY`: comparing a tag with its commit needs a checkout of the
harness, which such an install never has, so no later run could answer either, and exit 3 would fail the
unit on every run.

**Local-release mode.** When the home repository lands through `queue.local`, releases are built on the
machine and there are no tags. `check` runs `release verify <name> --no-pre-activate` and compares the
`MANIFEST` commit with the tip of the landing ref.

| Finding | Meaning | Result |
|---|---|---|
| `LOCAL-TAMPERED` | The release fails verification. | Exit 1. |
| `LOCAL-BEHIND` | The `MANIFEST` commit is an ancestor of the tip and not equal to it. | Exit 1. |
| `CANNOT-VERIFY` | The commit is neither the tip, an ancestor of it, nor a recorded hotfix. | Exit 3 if it is the only finding. |

A commit that `release status` reports as the standing hotfix is in effect, not a finding.

### Escalation

With `--escalate`, a finding is sent to the operator as a question, once per distinct condition. The
condition is a short key such as `v2:NOT-LATEST=1 MANIFEST-MISMATCH=0`. If the stamp file for that key
exists, `skew` prints `condition already reported` and sends nothing. Otherwise it sends the question with a
default action chosen from the key (activate the latest release, rebuild a tampered one, land forward, and
so on) and writes the stamp only if the send succeeded.

### `refresh`

`refresh` picks the checkout (the argument, else the home repository's root, else `SPIRA_REPO`) and then
one of three behaviours.

**A `queue.local` repository: check only.** Landing itself deploys such a repository, so refresh never
moves it. It compares what is running (the `MANIFEST` commit, or `HEAD` in checkout mode) with the landing
ref. Equal, a recorded hotfix, or a held queue lock (`<queue dir>/<repo>/lock`, meaning a landing is in
flight) all return 0. Anything else prints `LOCAL-SKEW`, escalates under `v1:LOCAL-SKEW=1`, and returns 1.

**Release mode** (`current` is a symlink and the checkout is the home repository). Fetch the landing ref's
remote unless `--no-fetch`; if `HEAD` is behind, fast-forward the checkout and run
`release build <sha>`, `release verify <sha>` and `release activate <sha> --landed-ref <base>` in turn. The
first failing step's first output line is reported. On success the overrides script is applied.

**Checkout mode: stage and swap.** The aim is to advance a working tree that running scripts are reading,
without any of them seeing a half-written file.

1. Fetch, and count commits `HEAD..<base>`. Zero clears the decline counter and returns 0.
2. Remove a stale `index.lock`: one older than 600 seconds with no git process running in the checkout.
3. If every modified tracked file is a deletion, restore them with `git checkout -- .`. If tracked files are
   still modified, stash them under the tag `skew-refresh-<timestamp>` and print the list.
4. Decline unless the checkout is on the landing ref's branch.
5. For each path that differs between `HEAD` and the base: for a modified or added file, read the new
   content from the base with `git show`, write it to `<file>.spira-new.<pid>`, set mode 0755 or 0644 to
   match the base, and rename it over the file; for a deleted file, remove it. Each file therefore changes
   in one atomic step.
6. Run `git reset --mixed <base>` so the branch and index name the base; the working tree already matches.
7. Clear the decline counter and apply the overrides script.

A decline at step 3 or 4 increments the per-checkout counter. The third consecutive decline, and every
180th after it, appends a line to `skew-refresh.log`.

### `foreign`

This is the gate's fence. It returns 0 when the override is set, when `<repo>` is the harness's own
checkout or the home repository, or when the ref holds no copy of the harness. A copy is found by passing
the ref's file list through `exclude.sh harness-in`. Otherwise it lists the files changed in
`<base>...<ref>` that lie inside a copy, prints them on stdout, and refuses on stderr with an explanation:
such work would pass its gate and never run. Any error while resolving its own inputs is also a refusal.

### `gap`, `units` and `copies`

`gap` fetches and prints one line: `HEAD (<sha>) is at <base> — 0 commits behind` (exit 0) or
`is <n> commit(s) behind` (exit 1). `units` runs `units-install --diff`; empty output means the units match
and anything else is printed. `copies` prints one line per copy: repository name, path, directory, and
`self` or `second`.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| Harness home not found, no `lib.sh` in it, or config does not resolve | The reason; exit 3 | Set `SPIRA_HOME` or `SPIRA_RELEASE`, fix `SPIRA_TOML`. |
| `SPIRA_RELEASES` unset | `cannot check release currency`; exit 3 | Declare the key. |
| `MANIFEST` missing or without a valid commit | A line naming the file; exit 3 | Rebuild or reinstall the release. |
| No release source | `no release source — set SPIRA_RELEASE_REPO ...`; exit 3 | Set the key to a forge repository or a tarball directory. |
| Forge release list fails | `could not list the releases of <repo> with gh ...`; exit 3 | Make a forge credential visible to user units. |
| `units-install` not found | `unit staleness has no answer`; exit 3 | Run from a release. |
| No repository carries a harness (`copies`) | `the map or the matcher is wrong`; exit 3 | Fix the repository registry. |
| Refresh cannot check: unreadable environment key, unresolvable landing ref, not a git checkout, or `queue.local` `MANIFEST` missing | The cause, on stderr; exit 3 | Fix what the line names. |
| Refresh declined: wrong branch | `refresh declined — checkout is on <x>, not <branch>` | Switch branch. |
| Refresh declined: dirty and stash failed | `refresh declined — tracked files are modified and stash failed`, the files, and a `STALE-INDEX-LOCK` note when one exists | Clean the checkout; remove the lock by hand once confirmed. |
| A staged write fails | `stage-and-swap failed for <n> file(s)`; the branch is not moved | Fix permissions or disk space; run again. |
| Release step fails during refresh | `release build/verify/activate of <sha> failed: <reason>` | See the `release` output. |
| `queue.local` mismatch | `LOCAL-SKEW running <sha> does not match <base>` | Land again, or roll the landing back. |
| Escalation cannot be sent | `skew: escalation failed: <reason>`; no stamp is written, so the next pass retries | Restore the mail path. |
| Branch touches a vendored copy | `REFUSED by skew — this branch changes a COPY of the harness.` | Move the change to the home repository, or set the override. |

## How it is tested

About sixty unit tests in `src/tests.rs` run every verb against a fake `World` (`ports.rs`) that supplies
files, git answers, the repository registry, stamps and a clock. `tests/no_fork_edges.rs` scans the source
and fails if the crate starts another harness program anywhere except at a site marked `FORK-EDGE:`.

Nothing here runs a real `release`, a real forge client or a real `git fetch`; the `real.rs` adapters are
covered only through the scheduler task and the deploy script that use them.
