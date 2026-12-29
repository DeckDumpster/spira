- **A Mac can run landing rounds.** A `queue.local` repository's rounds run in a Linux virtual machine on the Mac.
  Until it is set up, such a repository's work does not land there. Linux installations are unaffected.
  - Who: the operator of an installation on a Mac. It takes 100 GiB of disk at most and 16 GiB of memory while a
    round runs.
  - Do: `round-lima setup --tree <a checkout of Spira>`, then for each `queue.local` repository
    `spira-config set repo.<name>.round_executor <releases>/current/bin/round-lima "$SPIRA_TOML"`. Run `setup` again
    after each release.
  - Check: `round-vm image-check --repo <name> --tree <checkout> --rev <landing ref>` prints `present`.
  - If not done: rounds of those repositories end refused, and nothing lands.
