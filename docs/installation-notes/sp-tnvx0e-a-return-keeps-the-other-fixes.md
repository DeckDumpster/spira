`work mender outcome <spec> return` now also takes the fixes on member branches that stay in the
round: it needs the same green checks as `mended`, on a tree without the returned members, and is
refused whole otherwise. `--alone` returns the members without them. `spira-lc mending mend` takes
`--returns <bead,...> --diagnosis <text>` for that answer.
