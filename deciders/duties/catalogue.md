### `duties` (f)

**Trigger:** A change under `lifecycle/`, `duties/`, `batches/` or `asks/`, delivered with the keys that moved; one timer for the nearest deadline among the open duties; the first run after a start and a run delivered no key judge every WAITING duty once

**Reads:** Every open duty, the open batches, whether a session is working and the states of the items and asks the duties wait on, as the scheduler fetches them before each turn; the release link, its manifest and the commits' subjects only when a duty waits on them

**Writes or publishes:** `open-ask-duty` through `spira-lc` for each answered ask still owed its follow-through duty; `note-ask-answer` for each answered ask still owed its note on its item; `mark-duty` through `spira-lc` (DUE when the duty's condition holds, the overdue mark at the deadline), `duty/<owner>/<id>` retained with state, item, deadline and text and cleared when the duty is DONE or WITHDRAWN, one operator mail per overdue duty that is neither owed to the operator (`spira-owed-duty-overdue` reports it) nor owned by `concierge` (its `duty/concierge/#` subscription tells it) (`duties.mail`, its own effect, so a refused mail leaves the OVERDUE topic standing)

**Library:** `spira-lc`, `mail`; the decision is the `duties` decider, which reads the open duties, the batches, whether a session is working and the item and ask states as declared facts, and asks for the release link and the commits' subjects (`duties.release`) when a duty waits on them

**On failure:** A refused mark (the duty moved first) changes and publishes nothing.
