# sp-x44jlz: an open host round holds back only its own repository's gates

The host round slot file (`host-round.lock` in the round state directory) now reads `pid <n> repo <name>`
when the round was started with `--round-repo`; a round that names none still reads `pid <n>` and holds
back every repository's gates, as before. The gate worker claims a gate of any other repository whenever
measured headroom allows, and cancels only the running gates of the round's own repository when it takes
the host. A cancelled gate still files nothing and keeps its priority.
