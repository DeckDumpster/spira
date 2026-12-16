# steward-upkeep

Checks a product's brief against the landing ref after a landing. A Surfaces path the landing made untrue is
corrected and landed with no ask; what else has drifted goes to the operator as amendment asks. It is woken by the `LANDED` transition of an item (the store change under `lifecycle/`), whatever
the land mode, and is never asked by a landing path: a landing is complete before upkeep starts, and a failed
upkeep holds nothing.

A woken turn reads the head of the event log, the keys that moved since the revision it read through, and the
states of the ids that moved. The rows that are `LANDED` are put to the observe (`steward-upkeep.observe`, the row
runner's git read: the item's repository, the landing ref's head, the brief, `steward brief-check`'s pointers, the
surfaces the landing added, the departures its items fixed, the rulings it touched, and the amendments still open).
Landings that arrive while an observe is out wait in the carry and go out as one observe over the newest head.

From the answer it asks for (`steward-upkeep.act`): the Surfaces correction when renames alone decide it
(`steward surfaces`), one ask for each amendment that carries proposed text and is not
open already, one steward session when something is left to judge, and the pass's settle, which keeps the surfaces
open amendments name for the change pass and pushes the open, age and broken-pointer gauges. A pass that found no
candidate asks for the settle alone.
