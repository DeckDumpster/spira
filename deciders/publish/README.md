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
fetch and a CI run that never came are armed as dues in the carry. `src/lib.rs` is the decision.
