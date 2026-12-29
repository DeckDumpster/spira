# GitHub intake reads a given-up repository again

`intake.gh` now reads a repository whose retries are spent after a scheduler restart and on
`world scheduler-look`. A departed issue whose closing cannot be settled is carried in `failing`
as `<slug>#<number>` and told by number on `watch/intake.gh/<bead repo>`, with GitHub's error.

Nobody has to act. A repository already given up on is read by the restart that installs this.
