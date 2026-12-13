# supersede-duty

Adjudicates each standing supersede request: an item held `manual` with the cause
`supersede-request`, naming its successor. A successor LANDED supersedes the item; any other
successor state, no row, or the item naming itself lifts the hold. An item also holding an ask is not
superseded until the ask is answered: the machine refuses it, so its request stays standing. Each standing request is held
on `watch/supersede-duty/<id>`, and how each was adjudicated is reported once it is written.

It is woken by a change under `lifecycle/` or `readiness/`, looks at most every
`SPIRA_RUNTIME_SUPERSEDE_DUTY_SECS` seconds, and decides from two store reads: the live manual
holds, and the states of the ids it carried from its last turn. A request whose successor it has
not read yet is held at once and adjudicated on the turn after, which it asks for immediately.
The writes (`supersede` or `unhold`, then `bd-supersede` and `bd-note`) are store calls, each
answered back before the next.
