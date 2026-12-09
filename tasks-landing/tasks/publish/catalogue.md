### `publish` (a)

**Trigger:** 1800 s; early wake on `batches/`, `lifecycle/`; `queue.step.publish_wanted`

**Reads:** Per `queue.local` repository that publishes: the publish record, the forge branch, the pull request and its checks

**Writes or publishes:** Pushes the publish branch, opens the publish pull request, starts or reruns CI, settles a green one by pushing the forge branch, closes or retires a stale one, cancels runs, writes the record, notifies by mail; publishes the retained topic `pr/<repo>/<n>` for a publish pull request right after reading it

**Library:** `queue`, `forge`

**On failure:** A busy queue lock, a pull request that is not open, or checks that are not green make the settle wait for the next tick. A non-fast-forward push refuses. A rerun is tried once.
