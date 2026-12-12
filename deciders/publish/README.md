# publish

Whether each `queue.local` repository's landed head is on the forge, and what becomes of its
publish pull request. A wake, a `queue.step.publish_wanted` hand-off or a pull-request or push
delivery asks the observe for what the registry, files, git and forge say of every repository
that publishes; the forge half is read only on a hand-off, a delivery or a due this task armed.
The open rounds and the requests in flight arrive as facts. From those it decides, per
repository, to push the head to a fresh branch and open a pull request, push the forge branch
directly, adopt or close publish pull requests, rerun or start CI, supersede a red one, retire a
gone one, page, or settle a green one. A settle is two requests under one name: the look reads
the record, the pull request's state and its checks under the queue lock, and the decider's
verdict on what it saw asks for the merge. A deferral behind a round on the hypervisor, a failed
fetch and a CI run that never came are armed as dues in the carry. The fetch that ends a failure
episode asks for the notes it mailed to the session mailbox to be archived, and each later read asks again until that succeeds. `src/lib.rs` is the decision.

## Direct publication

A repository whose publish mode is `push` is published by a plan: the repository, remote and branch, the
remote revision the plan was decided from (`base`) and the landed head. `publish.push_forge` carries all
of them and applies the plan through queue's direct publication, under the queue lock, which writes the
remote only while the plan is still the authorized one; the runner keeps no update or checks of its own.
Its answer says what became of the plan:

| Answer | What the task does |
|---|---|
| `settled` | the remote holds the head and the publication is recorded: idle |
| `dropped` | the landed head, the destination or the remote revision moved: nothing is mailed, and the repository is read again at once and planned from what is there now. A remote that diverged is refused and mailed once per head, as before |
| `held` | something holds the publication (unpublished, a stopped lane, an open record, a red head with a live fix-forward): nothing is mailed, and the next look plans it again |
| `missing` | no landed bead, or the head lacks its evidence: mailed once per head, with the command that produces the evidence; asked again at the next wake, and published once the evidence is recorded |
| `busy` | the queue lock is held: asked again after the minimum gap, no mail |

A request whose outcome is not known (a timeout, a lost reply, a restart) keeps its plan in the carry. The
next ask for it reads the plan's remote branch first: the head there settles the publication with no
second update; the expected revision there validates the plan again and applies it; anything else drops
it. A timed-out update is asked again under a reconcile key before anything is mailed; only a failure,
or a second timeout of the reconcile, is.
