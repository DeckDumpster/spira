# sp-cvqfj7: forge-hook's came_in lines carry the event and repository

Each `came_in` line forge-hook appends to `run/forge-hook.asks` gains `event` (the `X-GitHub-Event`) and
`repository` (the lowercase full name). Lines written before this release are not rewritten; `edda` shows
them with both as null.
