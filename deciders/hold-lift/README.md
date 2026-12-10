# hold-lift

Lifts a `wait` hold whose recorded time has passed, unless the no-progress breaker has tripped
for its bead. It is woken by a change under `lifecycle/` and by the reconciler's backstop. A
sweep reads the live wait holds, then the history of one held bead each turn, and when the last is
read lifts the first elapsed one, once per sweep. A step is judged by whether the count of elapsed
waits shrank; steps that do not close the gap are handed to an incident as `reconciler:hold-lift`.
