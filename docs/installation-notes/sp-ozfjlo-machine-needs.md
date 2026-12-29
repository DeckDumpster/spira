- **`world start` and the install refuse on a machine that lacks something.** A required setting with no
  value, a `gh` sign-in that may not open a pull request in a registered GitHub repository, a sandbox
  that does not start, a missing landing-test image, or a root off its declared disk.
  `doctor --needs` lists them, each with its command ([machine needs](../../doctor/README.md#machine-needs)).
  - Who: the installation's operator, before the next `world start`.
  - Do: run `doctor --needs` and clear each `FAIL`. Declare the disk of each root under `[disk]` in
    `spira.toml` (`spira-config set disk.<name> <mount point|memory> <file>`), and `"/tmp"` by its path.
  - Before rolling back to a release without this: remove the `[disk]` table. An older release refuses a
    `spira.toml` that holds it.
  - Check: `doctor --needs` ends `the harness is healthy`.
  - If not done: the next `world start` is refused while a `FAIL` stands. A running world is not
    stopped. A root with no declared disk only warns.
