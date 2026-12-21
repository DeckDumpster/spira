# sp-zoeoya: the alert drill's stand-in is a static binary

- Building `gate` now needs the static C library (`libc.a`): `libc6-dev` on Debian and Ubuntu, `glibc-static` on Fedora. `gate/build.rs` links the drill's stand-in receiver with it.
- A rule whose post is lost on the way, on a rerun too, passes the drill when Grafana's log shows it sent its alerts, printed as `fired, its post was lost`. It was exit 75.
