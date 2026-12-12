### `publish` (a)

**Trigger:** 1800 s; early wake on `batches/`, `lifecycle/`; `queue.step.publish_wanted`

**Reads:** The open rounds (a look at `deliveries/`, which the store joins into each round and which wakes nothing) and the effects in flight, as the store's facts; per `queue.local` repository that publishes, in the observe: the publish record, the forge branch, the pull request and its checks

**Writes or publishes:** Pushes the publish branch, opens the publish pull request, starts or reruns CI, settles a green one by looking at its record, state and checks under the queue lock and then, if the decider says so, pushing the forge branch, closes or retires a stale one, cancels runs, writes the record, notifies by mail and archives the notes of a fetch failure that has ended; publishes the retained topic `pr/<repo>/<n>` for a publish pull request right after reading it

**Library:** `queue`, `forge`

**On failure:** A busy queue lock, a pull request that is not open, or checks that are not green make the settle wait for the next wake. A non-fast-forward push refuses. A rerun is tried once.
