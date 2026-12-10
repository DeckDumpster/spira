# reflect-judge

Asks for a judgement of a stuck plan. When the claim view calls no plan bead claimable, none is
being worked and some plan bead still owes builder work that is not deliberately parked, it requests
`sentinel-pass.reflect` with the stuck bead ids (at most 25), then holds off for
`SPIRA_INFERENCE_EVERY` seconds: it wakes again one cooldown after a judgement and judges only if
the plan is still stuck. A reclaim or a close shows as changed rows on the next wake, which recounts
the plan. `SPIRA_SKIP_RECLAIM=1` turns it off. A read that could not be made judges nothing.
