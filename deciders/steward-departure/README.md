# steward-departure

Enters each departure the steward recorded on an item from a trusted GitHub issue under the product brief's
**Known departures**, by `steward depart <item>`, without asking anyone. Nothing waits on it: the item is never
held, and no landing path asks this row.

A woken turn asks the observe (`steward-departure.observe`, the row runner's store and git read) which
departures still owe an entry, each with its inputs: the landing ref's head and the state of the item carrying an
earlier attempt. An item whose inputs differ from those last tried gets one act (`steward-departure.act`). An act
that fails, or a carrier sent back, is one retained condition on `watch/steward-departure/<item>` naming the item
and the refusal; it stands until the entry is owed no longer or a later try succeeds.
