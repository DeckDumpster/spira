# sp-fcrffo: edda says when its count of missing causes is not whole

When following causes stops at its round bound with causes still unfollowed, `edda` marks the
"causes that lead to no entry" line as not a whole count and names the bound. `edda --json` carries the
same text under a new top-level key, `counts_stopped` (null when the count is whole).
