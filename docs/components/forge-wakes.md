# Forge reads and the events that announce them

An audit of every GitHub read made by the six forge-facing tasks (`intake.gh`, `batcher.forge`,
`queue.step`, `landing`, `hel.sweep`, `publish`) and by the programs they fork, set against the
webhook event and action that announces a change to what the read returns. It also lists every
time-driven look each task has. It is the input to removing a task's period under
`law-a-task-runs-on-a-cause-never-an-interval`: a period may go only where every read the task
makes has an event in the table, or where the table says what replaces the look.

It is read from the code, not from a design. Files and functions are named only as references to
where a read is made.

## An accepted delivery across a restart

A delivery the runtime answers OK is owed to every task that declares its kind until that task has
acted on it. The debt is in the task's saved wake row, committed in the delivery's own turn and so
before GitHub hears the answer: one entry for each kind and repository, however many deliveries
arrive.

A task has acted once the run that took the delivery has had its decision committed and none of
that run's memory-only requests, those asked while handling an earlier answer included, is
unanswered. A failed or timed-out answer is an answer. A journaled effect survives a restart by
itself and keeps no delivery open. A delivery heard after the run decided stays owed.

At start, each task with owed deliveries runs once for all of them, cause `forge`, handed the same
`forge:<kind>:<repository>` keys, waiting for no minimum gap or store change, and whether or not its
saved store revision can be trusted. `forge.delivery_to_act_ms` counts from the first journaling.
A run cut after asking for a journaled effect may ask for it again.

An issue entry also keeps, by number, the latest opened, closed, reopened, deleted or transferred
action, handed as `forge:issue:<repository>#<number>:<action>` beside the repository's key. Acting on
a delivery is not the end of it for `intake.gh`: what it was told stays in its carry until the list
of open issues agrees ([the decider](../../deciders/intake-gh/README.md#what-settles-an-issue-delivery)).

## How to read the tables

- **Where** is how the read leaves the process. *in process, http* is `ureq` in this process.
  *in process, forge verb* is `forge::client` called as a library, whose one child is `gh`.
  *child* is a program the task forks: a unit that runs `queue`, or `gh` run directly.
- **Event** is the webhook event and action GitHub delivers when the read's answer changes. *none*
  means no delivery announces it. A read that is *none* is a read a task cannot drop its period
  for, unless the task's decision does not depend on it, which the last column says.
- An *after* entry names a read whose answer is stable once an event has fired but which the event's
  payload does not carry: the delivery is the cause, the read still follows it.
- Events that need an organisation-level hook (`organization`, `membership`, `team`,
  `repository_ruleset`) reach a repository-level or app-level subscription only if the app holds the
  matching permission; otherwise they are *none* for that deployment.
- Writes are listed once at the end; they are not reads, but several forge verbs read before they
  write and those reads are rows below.

## Table 1: reads

### intake.gh

Made in `gh_intake::logic` over `gh_intake::real`'s http client, from the `intake.gh.observe` probe
(`probe`, `closed_answers`, `reopen_answers`, `trust_answers` in the task module).

| # | Read | Where | Event announcing a change | If none, what the decision depends on |
|---|---|---|---|---|
| I1 | `GET /repos/{slug}/issues?state=open&per_page=100&page=n`, ETag-conditional, up to 20 pages | in process, http | `issues`: opened, edited, closed, reopened, deleted, transferred, labeled, unlabeled | |
| I2 | `GET /rate_limit`, only after a rate-limited answer | in process, http | none | when the next read may be made, and whether the 3 h rate-limit alarm fires; see look L3 |
| I3 | `GET /repos/{slug}/issues/{n}/events`, for the actor who applied `spira:accept` | in process, http | `issues`: labeled (the delivery's `sender` is the actor) | |
| I4 | `GET /repos/{slug}/issues/{n}/events` paged, for the last reopen and its actor | in process, http | `issues`: reopened (`sender`); closed, for the close time | |
| I5 | `GET /repos/{slug}/issues/{n}/events` paged, for the commit that closed the issue | in process, http | `issues`: closed, *after*: the payload names no closing commit | |
| I6 | `GET /repos/{slug}/issues/{n}/comments` paged, for comments since the close | in process, http | `issue_comment`: created, edited, deleted | |
| I7 | `GET /orgs/{org}/members/{login}` | in process, http | `organization`: member_added, member_removed, member_invited (org hook) | A member who makes their membership public or private raises no event. The hidden-membership 404, and so the "unverifiable member" mail and the untrusted record it files, change with no delivery. |
| I8 | `GET /repos/{slug}/collaborators/{login}/permission` | in process, http | `member`: added, edited, removed (repo hook); `team`: added_to_repository, removed_from_repository, edited (org hook) | |
| I9 | `GET /repos/{slug}/issues/{n}`, for a carried-open number absent from I1 (closed, gone, transferred; at most 30 per probe) | in process, http | `issues`: closed, deleted, transferred | |
| I10 | `GET /repos/{slug}/commits/{sha}/pulls`, the merging PR of the closing commit | in process, http | `pull_request`: closed with `merged` true, *after*: its `merge_commit_sha` is the commit | |

The trust answers (I7, I8) are asked only for an issue not seen before, or recorded untrusted and
now labelled, or reopened with every bead terminal. The cause that makes them needed is the
issue's own delivery (I1, I3, I4); a membership or permission change alone is not a cause to ask.
Reads I3 to I10 are asked about numbers whose own event already arrived, so they follow I1's events.

### batcher.forge

The task's observe reads no GitHub: its probe is git and the store. Its forge calls are in
`batcher_forge::edge::arm`, through `batcher_cut::io::forge_arm_queue` (verb `pr-arm-queue`), run in
process.

| # | Read | Where | Event announcing a change | If none, what the decision depends on |
|---|---|---|---|---|
| B1 | `gh pr list --state open --json number,headRefName,autoMergeRequest` | in process, forge verb | `pull_request`: opened, closed, reopened, synchronize, auto_merge_enabled, auto_merge_disabled | |
| B2 | `gh pr view <n> --json baseRefName` (inside the arm of each unarmed PR) | in process, forge verb | `pull_request`: edited with a base change; otherwise fixed at `opened` | |
| B3 | `GET repos/{owner}/{repo}/branches/{base}/protection/required_status_checks` | in process, forge verb | `branch_protection_rule`: created, edited, deleted; `repository_ruleset`: created, edited, deleted | A rule set by an API path that raises neither event; the arm treats an unreadable answer as "no required check" and does not arm |
| B4 | `gh pr view <n> --json autoMergeRequest,state`, to confirm the arm | in process, forge verb | `pull_request`: auto_merge_enabled, auto_merge_disabled, closed | |

### queue.step

Made by `queue_step::edge::observe` through `forge_call` (verbs `pr-state` and `check-status`, in
process), and by the judgement unit (`queue verdict`, a child) through `queue::real`'s forge port.

| # | Read | Where | Event announcing a change | If none, what the decision depends on |
|---|---|---|---|---|
| Q1 | `gh pr view <pr> --json state` (`pr-state`), per open batch and for the publish record | in process, forge verb | `pull_request`: closed (`merged` tells merged from closed), reopened | |
| Q2 | `gh run list --branch <b> --workflow <w> --json ...` (`check-status`) | in process, forge verb | `workflow_run`: requested, in_progress, completed | |
| Q3 | `gh run list --branch <b> --json workflowName --limit 1`, then `gh workflow list --all --json name --limit 200`, to tell "no run yet" from "workflow missing" | in process, forge verb | `workflow_run`: requested (the run). The workflow list: `push` touching `.github/workflows/` is the nearest cause but names no change to the list | Whether a batch with no run is waiting for CI or has no CI to wait for |
| Q4 | `GET repos/{owner}/{repo}/actions/runs/{id}/jobs` (inside `check-status`, `batch-ci-status`, `run-metadata`) | in process / child, forge verb | `workflow_job`: queued, in_progress, completed | |
| Q5 | `GET .../actions/jobs/{id}/logs`, for the failure tail and the capacity and build-error markers | in process / child, forge verb | none; the log is final once `workflow_job` completed fires, *after* | |
| Q6 | `GET .../actions/variables/SPILL_MARKET` | in process, forge verb | none; GitHub raises no webhook when an Actions variable changes | The runner-market named in a rerun's cause line; a stale value changes a message, not a verdict |
| Q7 | `GET .../actions/runs/{id}/artifacts` and `.../artifacts/{id}/zip` (red-suites artifact) | in process / child, forge verb | `workflow_run`: completed, *after*; no event is raised for the artifact itself | |
| Q8 | `GET .../check-runs/{id}/annotations` (red-suites annotations) | in process / child, forge verb | `check_run`: completed | |
| Q9 | the judgement unit's reads: `pr-state`, `pr-checks` (`gh pr view --json statusCheckRollup`), `check-status`, `run-id`, `run-metadata` (`actions/runs/{id}`, `contents/{workflow}?ref={sha}`, jobs, logs), `fail-lines`, `pr-list-open` (`gh pr list --state open --json number,headRefName`), `pr-merge-commit` (Q11), and the refusal reads of `workflow-rerun` (`actions/runs/{id}`, jobs, `gh run view --json status`) | child (`queue verdict`), forge verb | `pull_request`: opened, closed, reopened, synchronize; `check_run`: completed, rerequested; `check_suite`: completed; `status`; `workflow_run`: requested, in_progress, completed; `workflow_job`: queued, in_progress, completed | |
| Q10 | `contents/{workflow}?ref={sha}` of Q9, the workflow file's declared timeout | child, forge verb | `push`, *after*: a workflow file at a commit never changes | |
| Q11 | `gh pr view <pr> --json mergeCommit -q .mergeCommit.oid` (`pr-merge-commit`), in the verdict pass's reconcile of a merged batch (`queue::ops::reconcile`; run by the judgement and `reconcile` units) | child (`queue verdict`), forge verb | `pull_request`: closed with `merged` true, *after*: the payload's `merge_commit_sha` carries it | |
| Q12 | the batch sweep's reads (`queue batch sweep`, run by `edge::sweep`; `queue::ops::batch`): `pr-state`, `pr-list-open`, and `pr-preflight` (`gh pr list --state open --author @me ...`, the guard before a batch PR is created) | child (`queue batch sweep`), forge verb | `pull_request`: opened, closed, reopened | |

`queue.step` also runs `run-id` and `workflow-rerun` (`edge::rerun`), `pr-close` (`edge::pr_close`)
and `cancel_branch_runs` (`runs-for-branch`, then `run-cancel` per run). `runs-for-branch` is a read
announced by `workflow_run`: requested, in_progress, completed.

### landing

Made by `landing::observe`, in process, through `forge::client::call`, once per `spira/*` branch of
each pr-mode repo, and by `landing::pr_create`. `pr-mergeability` and `pr-red` are not called by the
task; only the standalone `landing-pass` program calls them (see the last table).

| # | Read | Where | Event announcing a change | If none, what the decision depends on |
|---|---|---|---|---|
| G1 | `gh pr view <branch> --json state -q .state` (`pr-state`), for every branch | in process, forge verb | `pull_request`: opened, closed (`merged` set), reopened | |
| G2 | `gh pr list --state open --author @me --json number,headRefName` (`pr-list-mine`), once per repo | in process, forge verb | `pull_request`: opened, closed, reopened. `--author @me` selects the installation's own PRs: the delivery's `pull_request.user` | |
| G3 | `gh pr view <branch> --json number` (`pr-number`), for an open or merged branch | in process, forge verb | `pull_request`: opened | |
| G4 | `gh pr view <n> --json statusCheckRollup` (`pr-checks`), for an open PR | in process, forge verb | `check_run`: created, completed, rerequested; `check_suite`: completed; `status`; `workflow_run`: completed; `pull_request`: synchronize | |
| G5 | `gh pr list --state open --json number,headRefName` (`pr-list-open`), as the guard of `pr_create` | in process, forge verb | `pull_request`: opened, closed, reopened | |
| G6 | `pr-create` then `gh pr view <branch> --json number`; `pr-automerge` and its reads (rows B2 to B4) | in process, forge verb | as B2 to B4 | |

Landing's other inputs are git refs and the store, which wake it on their own: its registration
declares the store prefixes `lifecycle/` and `planning/` and the `spira/*` branch refs. A pr-state
that changes with no change to either (a merge made on the forge) is announced only by G1's event.

### hel.sweep

One read, in `hel::real::Real::pr_merged_tip_via`, called from `hel::sweep` only when a bead is
submitted and no local rule has settled the branch ("the network call, reached only here").

| # | Read | Where | Event announcing a change | If none, what the decision depends on |
|---|---|---|---|---|
| H1 | `gh pr view <branch> --json state,headRefOid -q 'select(.state=="MERGED") \| .headRefOid'` | in process (`hel` library), `gh` child via `SPIRA_GH`; also the `hel.sweep.pr_tip` effect | `pull_request`: closed with `merged` true (`pull_request.head.sha` is the head); `synchronize`, for a head that moves before the merge | whether a squash-merged branch is reaped as `ReapSquashMerged` or kept as unlanded. The answer is kept per branch and tip, "no PR" and "no merged PR" included, and asked again only after a `pull_request` delivery or a moved tip; a read that did not answer is kept with gh's exit code and stderr, judged as "no merged PR", and not asked again on the same two inputs. The kept answers live in the process: a restart asks each unsettled branch once. A delivery names a number, not a branch, so one makes every kept answer stale |

### publish

Made by `publish::edge::observe` through `forge_call` (in process), and by its effects. The observe
makes P1 to P3 and P7 only on a forge cause: a `pull_request` or `push` delivery,
`queue.step.publish_wanted`, a moved land ref, a due the task armed (L14 to L16), a process that has
not read the repository yet, or the lifting of a stop under which it was last read (such a read skips
P3). Every other wake decides from the last read, held in the process, and not at all once that read
has been acted on or the publish record has changed under it. No `check` delivery wakes `publish`
itself: `queue.step`, which declares the kind, sends `publish_wanted` while the publish check is green
and once when it turns red or untested.

| # | Read | Where | Event announcing a change | If none, what the decision depends on |
|---|---|---|---|---|
| P1 | `gh pr view <n> --json state` (`pr-state`), for the publish record | in process, forge verb | `pull_request`: closed, reopened | |
| P2 | `check-status <n> <branch>` (rows Q2 to Q8) | in process, forge verb | `workflow_run`: requested, in_progress, completed; and as Q3 to Q8 | the `no_run` verdict: a PR whose workflow never started has no event at all; see look L15 |
| P3 | `gh pr list --state open --json number,headRefName` (`pr-list-open`), filtered to `spira/publish/` branches | in process, forge verb | `pull_request`: opened, closed, reopened | |
| P4 | `pr-preflight` (`gh pr list --state open --author @me ...`, the one-open-PR guard of `pr-create`) | in process, forge verb | `pull_request`: opened, closed, reopened | |
| P5 | `run-id`, `check-status` and `workflow-rerun`'s refusal reads, in `publish::edge::rerun` | in process, forge verb | `workflow_run`: requested, in_progress, completed; and as Q9 | |
| P6 | `settle`: `pr-state` and `check-status` again, before the forge branch is fast-forwarded | in process, forge verb | as P1 and P2 | |
| P7 | `git fetch <remote> <branch>` of the forge branch, when the land ref is not at its remote-tracking ref; an adoption fetches it and the PR's branch (`publish::edge::record`) | child (`git`) | `push` to the publish branch, and publish's own pushes (`push_forge`, `settle`), which move the remote-tracking ref themselves | |

## Table 2: time-driven looks

Classes: **re-look** is a look with nothing failed, which the design removes; **deadline** is armed
when something started (a judgement cap, a staleness moment) and stays as a cause; **retry** is
armed by a failed call.

| # | Task | Look | Class | What replaces it |
|---|---|---|---|---|
| L1 | `intake.gh` | `period` (removed by sp-pbl1dx): the whole probe, I1 on every pass | re-look, removed | the `issues` event (I1), and the events of I3 to I10 for the reads that follow it. Reads I7 and the hidden-membership 404 have no event, and no cause covers them: an issue answered "unverifiable" is asked again only when its own issue delivers again or at a restart. Of the store's changes only `github-refs/` (a write to an item's GitHub reference, or to the labels or settling of an item carrying one) and `gh-closeout/` wake the task; so do `world/state`, the repository map, the config files, the observe's program starting, and a newly held filing refusal. None is a cause for a GitHub read: the run re-decides from the store and the held page, and reads GitHub only for a reopened issue whose beads have just all settled (I4 and the reads after it, once for each time they settle), or for a read the observe owes. GitHub is otherwise read, for the repository the delivery names alone, on an issue delivery, and for every target on a due of L2 or L3, and on the first ask after the observe's process starts, for the targets it has not read since. |
| L2 | `intake.gh` | a failed read, or a carried-open number no closed answer settled | retry, carried by L1 | a due 60, 120, 240, 480 and 960 s after each successive failure, then none: the read waits for a delivery and a condition names it. A failed store write (note, close, filing) arms no due and owes no read |
| L3 | `intake.gh` | a rate-limited read: "the next run after [the reset] does the intake", and the alarm after `RATE_LIMIT_ALARM_SECS` (3 h) without a good read; both were decided on the next period tick | deadline, today carried by L1 | a due at the reset the answer names, and a due at last-good plus 3 h until the alarm is raised; an answer naming no reset still ahead is a failed read (L2). Until a delivery or a due reads it, the observe makes no first read on its own |
| L4 | `intake.gh` | the 45 s budget on one probe's closed-issue lookups, 30 lookups at most | not a look: a bound inside one probe | none |
| L5 | `batcher.forge` | none of its own: `period` is none, and `due` returns none | | its row declares the `pull_request` kind of `forge.changed`, which settles a batch PR closed or merged |
| L6 | `batcher.forge` | `CADENCE_MS` (30 s) after a failed effect, `kit::Retrying` | retry | stays |
| L7 | `queue.step` | `CADENCE_MS` (120 s) after a judgement leg started on a red batch that is still waiting (`next_due`, `too_soon`): the batch is driven again no sooner | re-look, removed: `next_due` no longer arms it | the `check` and `pull_request` kinds of `forge.changed`, which the row declares, wake the batch. `too_soon` stays as a guard inside the handler (a wake does not start a second leg inside the spacing); only the due it arms goes. |
| L7b | `queue.step` | `CADENCE_MS` after a harness fault on the batch (`fault_at_ms`), the spacing of the re-run | retry | stays |
| L8 | `queue.step` | the judgement cap, `JUDGEMENT_CAP_MS` (600 s) past a leg's start | deadline | stays |
| L9 | `queue.step` | `CADENCE_MS` after a failed effect, `kit::Retrying` | retry | stays |
| L10 | `landing` | none: `period` is none and no due is armed; it declares the `pull_request` kind of `forge.changed` | | a merged or closed pull request is announced by its delivery (G1 to G5 all have events) |
| L11 | `landing` | `CADENCE_MS` (90 s) after a failed effect, `kit::Retrying` | retry | stays |
| L12 | `hel.sweep` | none: no calendar or jitter; it declares the `pull_request` kind of `forge.changed`, the store prefixes and the files it reads, and arms a due at the end of a pass's budget and when a pass stops at it | | `pull_request` closed (merged) for H1, the only wake that makes a forge read; a file or store wake reads git and the store and answers H1 from the kept result |
| L13 | `hel.sweep` | no retry timer: a failed send or archive is recorded against the branch and asked again by the next wake that finds its tip, row state or base moved. An H1 read that did not answer is asked again only when a `pull_request` delivery arrives or the tip moves | retry, carried by the next wake | |
| L14 | `publish` | `look_in_s`: a deferral behind a round on the hypervisor was counted at most once per `CADENCE_MS / 2000` (900 s), until `SPIRA_PUBLISH_SETTLE_DEFER_MAX` was spent | re-look, removed: the deferral is one deadline armed at the first deferral for `SPIRA_PUBLISH_SETTLE_DEFER_MAX` x 900 s, the give-up moment as before | the round's release is a change under `batches/`, which wakes the task; the deadline is the only clock |
| L15 | `publish` | `look_in_s`: `SPIRA_PUBLISH_NO_RUN_SECS` past the PR's open or CI start, while the PR's CI is `no_run` | deadline: a staleness moment; no event exists for a workflow that never started (P2) | stays; it is the only cause for that case |
| L16 | `publish` | `CADENCE_MS` (30 min) after a failed effect (`kit::Retrying`), or after a read whose fetch failed or whose `pr-state` did not answer; `MIN_GAP_MS` (30 s) after a `settle` that found the queue lock busy | retry | stays |
| L16b | `publish` | `MIN_GAP_MS` (30 s), the least gap between two runs of the task, whatever woke it. Behind wakes that are no forge cause (the store prefixes, the run directory) it paced the whole probe, P1 to P3 and P7, into a poll | not a look: a bound between runs. A run it paces reads the forge only on a forge cause | stays |

### Other task rows that call GitHub on a period

Rows outside the six that make a GitHub read from the clock. `reconciler` declares
`Duty::Poll` and its `why` is quoted from the `Period` of its row. `watch.skew` and
`intake.gh_closeout` declare no `Period`; they are listed because they read GitHub on a cadence
(`cadence_ms`) and have none declared (`why`: none). The sentinel's repairs make no GitHub call.

| Task | Period | `why` | GitHub reads | Event |
|---|---|---|---|---|
| `reconciler` | `SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS` (default 300 s), `Duty::Backstop`; its event wakes stand | "finds what a lost or unpublished event hid, including free disk" | `stranded_runners`: `actions/runs?per_page=50`, `actions/runs/{id}/jobs`, `actions/runners` for the repo and the org | runs and jobs: `workflow_run`, `workflow_job` (queued). Runner online/offline: none, and a stranded job is by definition one no event follows. |
| `watch.skew` | none declared; `CADENCE_MS` (1 h) | none (it has no `Period`) | `gh release list` through `skew::real` | `release`: published, created, deleted, edited |
| `intake.gh_closeout` | none declared; cadence `SPIRA_RUNTIME_GH_CLOSEOUT_SECS`; it also wakes on `gh-closeout/` | none | `gh issue view <n> --json state`, then `gh issue comment` and `gh issue close` | `issues`: closed, reopened |

`reconciler` keeps GitHub reads on a clock after the six lose theirs.

`deploy.verdict` is outside the six but reads GitHub from no clock. It is woken by the `push` and `check` kinds of `forge.changed` and by the one time it arms for a queued commit's `SPIRA_PR_DEPLOY_GIVEUP`. A check delivery is a `check_suite` completed delivery, and GitHub Actions opens one check suite per workflow run, so it announces both a `deploy.yml` run and the scheduled acceptance run finishing. Its calls are counted under `deploy.verdict` by the forge spend report. A forge read it makes is `actions/workflows/deploy.yml/runs?head_sha=`, `actions/workflows/acceptance-daily.yml/runs?branch=main&status=completed&per_page=1`, and `actions/runs/{id}/jobs` and `check-runs/{id}/annotations` for failure lines.

## The reads of a finished run

A `workflow_run` completed delivery, whatever started the run, wakes no task. The `forge.changed`
source reads `GET /repos/{slug}/actions/runs/{id}`, then the run's tier times: the `tiers.jsonl` of
its `ci-timings` artifact (`actions/runs/{id}/artifacts`, `actions/artifacts/{id}/zip`), pushed to
the metrics store as `spira_ci_tier_seconds{repo,workflow,tier,outcome}` at the run's finish time.
A run whose attempt has no artifact, or none with a readable tier line, is pushed as `spira_ci_timings_missing` when its
workflow file (`contents/{path}?ref={sha}`) has a `name: ci-timings` line, and as nothing
otherwise. An upload made only by a composite or reusable workflow is not seen by that line. A dispatched run's
answer is retained on `run/<repo>/<workflow>`, for whoever subscribes (`spira-sub add 'run/<repo>/+'`).

A run that is a release run is also retained, with what went wrong, on `release-run/<repo>/<workflow>`,
which the Concierge holds a standing subscription to. A release run is:

- a run started by pushing a tag (`git/ref/tags/<head_branch>` answers), whose version is that tag;
- a dispatched run whose jobs carry a `notice` annotation titled `spira-release`. Its message is a JSON
  object the workflow states: `version`, `kind`, `done` (what a green run did, such as "drafted"), and
  `idle` (why a green run did no work, and so is no pass). Any repository's workflow states it the same
  way; a later annotation's keys replace an earlier one's.

A branch push, a pull request, a scheduled run and a dispatched run with no such annotation publish
nothing there. The event carries the version (null when the run ended before it had one) and the
conclusion; for any run that did not succeed it adds the first job and step that did not succeed and the
job's last `failure` annotation but the runner's exit line, or else, read from the job's log, the last
line printed before the runner's exit line or the post steps (the job's last line when neither is
there). Of that text the event carries its `FAIL` lines, or its first line when it has none. A
read the forge does not answer is named in `unread`; the event still goes out.

A run that cannot be read or published stays owed and is tried again on the next delivery, a Funnel
return or a start; each failure counts as `run_unread`. The App must subscribe to the **Workflow run**
event.

## Reads of the forge crate no task of the six calls

The `forge` crate offers further verbs: `pr-mergeability`, `pr-red`, `pr-merge-commit`,
`pr-list-queue`, `runs-queue-branches`, `batch-ci-status`, `queued-since`, `runs-active`,
`stranded-runners`, `branch-protection-status`. Of these the six tasks reach only `pr-merge-commit`
and `batch-ci-status`'s reads (rows Q4, Q5, Q7) through the judgement unit's `queue::real`
port. `pr-mergeability` (`gh pr view --json mergeable,mergeStateStatus`) and `pr-red` are called by
the standalone `landing-pass` program; `mergeable` is computed lazily by GitHub after the base moves
and no `pull_request` event announces its change (`push` to the base is the cause), so a task that
came to read it would have a *none* row.

## Where the seconds of a delivery go

`forge.delivery_to_act_ms` is the delivery's wait before the run, the time its work was in flight
and the run itself; the metric the alarm reads is that without the in-flight time. The run is nearly all of it, so the table below is the run, measured on a busy
host (load average 40 to 70 on 32 cores) from the journaled records of the task's own turns.

| Task | One delivery | Run | Where it goes |
|---|---|---|---|
| `intake.gh` | one issue, before this change | 5.7 to 10.3 s over 22 deliveries (median 7.2 s), one at 16 s; then 0.5 to 1.4 s for the filing, which the alarm does not count | the observe: one conditional `GET` of the open-issue page for each of the 16 registered repositories, in turn, each on a connection of its own |
| `intake.gh` | one issue, now | not yet measured on the host: the live check is `spira_runtime_forge_delivery_to_act_seconds{task="intake.gh"}` staying at or under 10 s | the observe reads the repository the delivery names, one `GET` where there were 16; the other targets are read from their held pages, as an offline ask reads them |
| `hel.sweep` | one `pull_request` | 13.1 s on the busy host, 2.9 to 3.1 s with the host at load 16 | one pass over every branch and worktree of the home repository: 181 process starts (143 `git`, 12 `gh` each under its own `timeout`), about 11 for each of 16 branches, most of them `merge-tree`, `show-ref`, `rev-parse` and `rev-list` |

What was timed on its own, with the host at load 16 to 45:

- A `GET` to the forge on a fresh TLS connection: 86 ms in a debug build, without a valid token. The
  observe's floor of 5.6 s over 16 targets is 0.35 s each, which this does not reproduce; the
  program's own time for one `GET` was not taken, so that the 16 reads are the run is inferred
  from the floor and from the run having nothing else of that size; the test shows the reads gone,
  and the live metric after landing shows the seconds gone.
- The parts before and in flight: `before` is the delivery's made-to-journaled time, split at the
  engine's boot (`restart` is the part before it), and is not in the alarm's total. `in_flight` is the
  time from hearing the delivery until the in-flight effect of the same task that held its run back
  ended. The alarm leaves it out too: a delivery serialised behind its own task's effect is being
  served, and the page is for one that waits with nothing of its task running. A page still names
  `in_flight` among the parts.
- The program's start before it serves a request: 0.09 s idle, 0.15 to 1.2 s under load, nearly all of it
  waiting for the CPU; reading the config index is 60 ms of it. A program the host already holds is not
  started again for the next request.
- The broker's token: 0.01 s. A store read of a bead by its reference (`content ref`, an exact
  match that reads no item text): 0.01 s.
- The filing, once the observe has answered: a lookup by reference, the create, which the store
  parks until its contract check is done, and the wait for that check. 0.5 to 1.4 s, all of it in the
  store and after the act is asked for, so none of it is in the alarm's measure.

An issue delivery asks the store for the two references of each open issue it has not settled, makes
the three filing calls above, and starts one program: the broker's token for the observe. `one_issue_delivery_asks_github_about_its_repository_alone`
holds those numbers. `hel.sweep`'s pass is measured here and not shortened.

## Writes

Not reads; listed so every call site is accounted for.

- `intake.gh`: none to GitHub.
- `batcher.forge`: `gh pr merge --auto` (via `pr-automerge`), `gh pr comment`.
- `queue.step`: `pr-close`, `run-cancel`, `workflow-rerun`, `dispatch`, `variable-set`,
  `branch-protect`, `pr-comment`, `pr-create`, `pr-automerge` (judgement unit).
- `landing`: `pr-create` (`gh pr create`), `pr-automerge`.
- `hel.sweep`: none.
- `publish`: `pr-create`, `pr-close`, `workflow-rerun`, `dispatch`, `run-cancel`.

## Rows marked none and looks classed as re-looks

- Reads with no event: I2, I7's hidden-membership answer, Q5 (the log text, final after
  `workflow_job` completed), Q6, the `no_run` case of P2, runner status in `reconciler`, and
  `mergeable` for `pr-mergeability`.
- Re-looks: L1 (`intake.gh` period; L10 and L12 are gone),
  and L7 (the spacing between legs on a still-red batch).
- Replacements a period removal must add first: L2 and L3 (a retry due and a rate-limit reset due for
  `intake.gh`), and a cause for I7's hidden-membership answer.
