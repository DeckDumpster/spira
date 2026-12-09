#### `watch.tower` (d)

**Trigger:** 1800 s; `gate/#` jobs; gate yields, no-verdicts, `throttle/queue` and lapsed claims

**Reads:** The pipeline's vital signs in one long probe (deadline 330 s)

**Writes or publishes:** Says the sweep retained on `persona/ops/pass` (wanted with its prompt, or nominal), raises one deduplicated alarm per escalation on `alarm/<reference>`, clears ended ones, runs the drain check while draining, appends its log

**Library:** `watchtower`, `incident`

**On failure:** A halted world says no sweep and raises nothing. An alarm whose cause the control plane suspends is refused. Only a positive reading clears an alarm.
