# Sift records a failed git step on the item

The scheduler effect `sift.fetch_base` is gone and `sift.fault` replaces it: the scheduler and
`worker-git` must be upgraded together.

A git step that fails is written on each item it keeps waiting, tried once more, and then left
alone, with one message to the Concierge. The record is `<run>/sift/faults.json`. After fixing the
cause, remove that file and the items are screened again.

Sift's trial merge commits under `SPIRA_GIT_NAME` and `SPIRA_GIT_EMAIL`; a machine needs no git
identity of its own.
