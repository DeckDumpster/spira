# reclaim

`reclaim` is the library that finds host disk space which is safe to take back without breaking anything
that is running. It covers what grows without bound on a long-lived host: abandoned directories under the
temp root, a build cache with no size limit, log files that units append to forever, and git object stores
awaiting maintenance. Apart from capping a log, it only selects: it returns candidates and verdicts, and the
caller does the removing. Its one caller is the scheduler's `sweep.reclaim` task
(`spira-runtime/src/tasks/c/sweep_reclaim.rs`), which runs hourly and also while the world is halted, since
freeing disk needs no work loop.

## Interface

| Function | Purpose |
|---|---|
| `usage(path) -> Usage` | Allocated bytes under a path (blocks times 512) and the newest modification time found. |
| `held_paths(proc_root) -> Vec<PathBuf>` | Every path a live process holds: its working directory, its open files, and any `CARGO_TARGET_DIR=` in its environment. |
| `judge(path, now, idle_secs, held) -> Candidate` | Path, bytes, age and a `Verdict` of `Reclaim` or `Skip(reason)` for one directory. |
| `own_uid() -> u32` | The uid the caller runs as, read from the owner of its own `/proc` entry. |
| `tmp_plan(root, uid, now, idle_secs, held) -> Vec<Candidate>` | The top-level directories and symlinks under a temp root owned by `uid`, most idle first, each judged. |
| `cache_files(root, now)` | Every regular file under a cache root as `(mtime, bytes, path)`, oldest first. |
| `trim_selection(files, cap_bytes)` | The oldest files to remove so the total is at or under the cap. Pure. |
| `unit_log_targets(unit_dir, run_dir)` | Files directly in the run directory that `*.service` units append to. |
| `cap_log(path, cap_bytes, keep) -> Result<CapOutcome, String>` | Cap one append-only log, keeping the newest whole lines. |
| `git_backlog(checkout) -> Result<Backlog, String>` | Loose objects, and packs newer than the multi-pack index, read from the object directory without starting `git`. |

Config keys, read by the task and passed in: `SPIRA_RECLAIM_TMP_IDLE_HOURS`, `SPIRA_TMP_PROBE_PATH`,
`SPIRA_RECLAIM_CACHE_DIR`, `SPIRA_RECLAIM_CACHE_CAP_GIB`, `SPIRA_SCCACHE_DAV_ROOT`,
`SPIRA_RECLAIM_LOG_CAP_MB`, `SPIRA_RECLAIM_LOG_KEEP`, `SPIRA_RUN`, and the cadence key
`SPIRA_RUNTIME_SWEEP_RECLAIM_SECS`.

## State it owns

None of its own. `cap_log` rewrites other components' log files and produces `<log>.1` through
`<log>.<keep>` beside each, using `<log>.1.tmp` while it writes.

## How it works

`judge` gives a directory the verdict `Reclaim` only when three things hold, checked in this order: it is
not a symlink (`Skip("symlink")`); no path in `held_paths` lies inside it
(`Skip("held by a live process")`); and nothing in it was modified within `idle_secs`
(`Skip("touched <n>s ago")`). `tmp_plan` then overrides a `Reclaim` or a `touched` verdict with
`Skip("holds a socket or fifo")` when the tree contains one, because a process listening on a unix socket
cannot be found through `/proc/<pid>/fd`. A subdirectory that cannot be listed gets the same verdict: what
cannot be inspected is kept.

`cache_files` lists regular files and leaves out a `.tmp` file younger than an hour, which is a write in
progress. `trim_selection` walks that list oldest first and selects files until the remaining total is at
or under the cap.

Capping a log must not disturb its writers, which hold the file open in append mode. `cap_log` never
renames or unlinks the live file. A file at or under the cap returns `Within`. Otherwise, when `keep` is
above zero, it reads the last `cap_bytes` of the file, drops the partial first line, writes the rest to
`<log>.1.tmp`, shifts each existing `<log>.<n>` to `<log>.<n+1>` (the copy at `keep` is overwritten), and
renames the temp file to `<log>.1`. It then truncates the live file to zero length in place and returns
`Capped { kept, dropped }`. The new copy is written before any older one moves, so a full disk costs no
history. With `keep` of zero the file is only truncated.

`unit_log_targets` reads `StandardOutput=append:` and `StandardError=append:` lines out of the unit files,
so the set of logs to cap follows what is installed and is not a second list to keep in step. The task
refuses to cap a path that is not in this set.

`git_backlog` resolves the checkout's object directory, following a linked worktree's `.git` file to the
common directory, and counts entries in the 256 loose-object directories and the `.pack` files written
since the `multi-pack-index` (all of them when there is no index).

## How it fails

The selecting functions do not return errors; an unreadable input shrinks the answer instead:

- `usage`, `cache_files`: an entry whose metadata or listing cannot be read is skipped.
- `held_paths`: an unreadable `/proc` root yields no held paths; a process whose `cwd`, `fd` or `environ`
  cannot be read contributes nothing for that part.
- `tmp_plan`, `unit_log_targets`: an unreadable root or unit directory yields an empty list.
- `judge`: a path whose metadata cannot be read is treated as a symlink and skipped.
- `own_uid`: when `/proc/self` cannot be read it returns `u32::MAX`, which owns nothing, so `tmp_plan`
  lists nothing.

Two functions return `Err(String)`, always beginning with the path:

- `cap_log`: `<path>: not a regular file` for a symlink or directory, with the target left untouched;
  `<path>.1.tmp: <error>` when the copy cannot be written, after removing the partial temp file and before
  anything else changed; `<path>: <error>` for any other failed step.
- `git_backlog`: `<path>: names no git directory`, or the path of the pack or object directory that could
  not be read.

Because the plan is made before the task acts, the task judges each directory again at act time and refuses
with `not reclaimable at act time (<why>)` if the verdict changed.

## How it is tested

`src/tests.rs` builds real trees in `testkit` temp directories and sets modification times by hand. It
covers: cache selection oldest first to the cap with a fresh `.tmp` never a candidate; `tmp_plan`
reclaiming an idle unheld directory and skipping a held one, a young one, one holding a socket and a
symlink; a directory owned by another uid left out; an unreadable subdirectory keeping its directory;
`git_backlog` on a plain checkout, a bare one and a linked worktree, and the path named in each error;
`cap_log` keeping the newest whole lines and emptying the live file, a writer that held the log open
appending afterwards with no hole, older copies shifting with none kept past `keep`, a log within its cap
left alone, and a symlink refused with its target whole; and `unit_log_targets`. `held_paths` has no test
of its own here; the tests pass held paths in directly. The task is tested in
`spira-runtime/tests/it/task_c_sweep_reclaim.rs`.
