# sp-ul56v6: a round's seeded runs play beside its suites

The corpus effect starts the round's seeded runs in a unit of its own (`batcher seeds`, a new batcher verb) that writes
`<run>/rounds/<round>.seeds`; the certify effect starts at once and its unit waits for the file (at most `SPIRA_SIM_WALL_SECS` + 60 s)
before it runs `queue round certify`; the effect itself never waits. A seed failure the round caused now ends the certify leg
(red, nothing filed) instead of refusing the land. The land effect plays no seeds and writes no
`seeding` step. New: the `batcher seeds` verb, a unit `<corpus unit>.seeds`, and the file `<run>/rounds/<round>.seeds`. A certify leg with no verdict for its tree ends with the lost-VM code (no verdict). No key changes; the batcher is restarted by the activation.

Green-to-landed of one round, before: spira-20261219T010620Z, green 17:28:49 PT, landed 17:35:24 PT
(6 m 35 s; its seed ledgers advanced at 17:32:12 and 17:32:21, inside that wait). After: not yet measured;
the land effect has no seeds step, so the land begins on green. The first round after this lands is the measurement.
