# sp-ul56v6: a round's seeded runs play beside its suites

The corpus effect starts the round's seeded runs in a unit of its own (`batcher seeds`, a new batcher verb) that writes
`<run>/rounds/<round>.seeds`; the certify effect starts at once and its unit waits for the file (at most `SPIRA_SIM_WALL_SECS` + 60 s)
before it runs `queue round certify`; the effect itself never waits. A seed failure the round caused now ends the certify leg
(red, nothing filed) instead of refusing the land. The land effect plays no seeds and writes no
`seeding` step. No key, verb or unit changes; the batcher is restarted by the activation.

Green-to-landed of one round, before: spira-20261219T010620Z, green 17:28:49 PT, landed 17:35:24 PT
(6 m 35 s, of which about 5 m 22 s was the seeded runs). After: the land begins at once on green.
