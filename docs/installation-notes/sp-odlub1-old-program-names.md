# The `.sh` program names are retiring

- Call `world`, `dwarves`, `slay` and `mail`. `world.sh`, `dwarves.sh`, `slay.sh` and `mail.sh` still work in this release and are removed by a later one.
- On a Mac, `release build` or `spira/build-tarball.sh` makes `systemctl`, `systemd-run` and `systemd-notify`. The release program that builds this change must already know how: for the first upgrade across it, pack the release with the new tree's `spira/build-tarball.sh` and install it with `spira/deploy.sh --tarball`.
