# A boxed session's checks read the host's kept `deps-lint` answers

Nothing to do. `work checks` and `work submit` for a session in a box now mount
`~/.cache/spira-lint/deps-lint` (or `$XDG_CACHE_HOME`'s) read-only into the check container. With no
kept answer for the branch's inputs the output says `deps-lint: not run here, left to the gate`, and
the gate judges it. An answer is kept whenever the host lints a tree, so a host that gates branches
has them.

To check: `dwarf box-drill --sign-in <tool>:<dir>` reads `ran` on every line.
