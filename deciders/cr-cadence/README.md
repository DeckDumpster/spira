# cr-cadence

Keeps exactly one scheduled code review in a non-closed state. A wake asks for an observe of the
review records and the epoch the next scheduled review is due (`cr-cadence.observe`, a request the
row's runner answers: the records are files, and the program converts the zone itself from the
system's zone data). From the answer
and its carried state it decides whether to stage the next review (`cr-cadence.open`, run by `cr
open --scheduled`, once per due epoch), which live reviews are stale (`watch/cr-cadence/cr-<n>`),
and its next wake: the due epoch or the moment a live review goes stale. A staged review is
reported once on `watch/cr-cadence/event`; a failed open is held on `watch/cr-cadence/all` while the
review is still owed, and is asked again a few times, the wait doubling.

A move of a landing ref (`ref/@land`) while a review is open asks `cr-cadence.republish` (`cr
republish`), which moves each open review whose unit changed to the new commit, or closes one whose
unit is gone. A failed republish is held on `watch/cr-cadence/all` and left to the next landing.
