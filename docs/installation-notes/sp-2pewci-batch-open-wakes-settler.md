# A forge batch's open wakes its settler

`batcher.forge` now emits `batch.settle_wanted` when its `batch_open` is answered, not only when it
adopts a batch it finds open, so `queue.step` looks at the new batch at once. `batcher.local` looks
once after a round it abandoned, and a cadence later after any other outcome that ended a round;
`batcher.forge` and `sift` look again a cadence later after a failed observe, assemble or open while
work waits. No key, verb, unit or stored format changes.
