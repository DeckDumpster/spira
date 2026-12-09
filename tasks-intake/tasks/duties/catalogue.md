### `duties` (f)

**Trigger:** A change under `lifecycle/` or `duties/`, delivered with the keys that moved; one timer for the nearest deadline among the open duties; the first run after a start and a run delivered no key read every WAITING `item-state` duty once

**Reads:** Only the duties the moved item or duty concerns, and the item's lifecycle row; the deadlines for the timer

**Writes or publishes:** `mark-duty` through `spira-lc` (DUE when `item-state=<S>` holds, the overdue mark at the deadline), `duty/<owner>/<id>` retained with state, item, deadline and text and cleared when the duty is DONE or WITHDRAWN, one operator mail per overdue duty (`duties.mail`, its own effect, so a refused mail leaves the OVERDUE topic standing)

**Library:** `spira-lc`, `mail`

**On failure:** A refused mark (the duty moved first) changes and publishes nothing. Each run records `duties.evaluated` and `duties.pairs`.
