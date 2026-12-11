#### `watch.refusals` (d)

**Trigger:** a change under `refusals/`; the end of a filed class's repeat window; an hour after an unreadable answer

**Reads:** Refused lifecycle events over a trailing window, grouped into classes

**Writes or publishes:** Files one incident per class past its baseline, at most once per repeat window

**Library:** the `watch.refusals` decider, `incident`

**On failure:** A failed filing is heard and the class is deferred to the next tick.
