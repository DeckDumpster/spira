# sp-u5jfr3: the land record covers the seeded runs

The land effect now writes its `land` record (same format) from the start of the effect, with
step `seeding` while the round's seeded runs play, every ten seconds; it marks `ended` if they
turn the round red. Before, the record began only when `queue round land` started, so a round in
its seeded runs (up to `SPIRA_SIM_WALL_SECS`) paged "no land effect is running". No key, verb or
unit changes; the batcher is restarted by the activation.
