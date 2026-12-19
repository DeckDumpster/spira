# sp-qozzkm: a raw log's non-JSON lines are dropped, not refused

`dwarf ship-files` and `dwarf ship-pass` drop lines that are not JSON from `<job>.log` and
`<job>.review-N.jsonl` instead of refusing the file. Both report the count (`N lines that are not
JSON dropped from raw logs`). A saga with such a line is still refused. Raw logs already withheld as
"refused" ship on the next pass.
