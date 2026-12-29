# Disk cleanup removes only volumes labelled `spira.throwaway=1`

`host.disk.prune` now runs `volume prune -f --filter label=spira.throwaway=1`; an unlabelled volume is never removed, whatever its name.

testenv creates the cargo registry, cargo git, unit target and state volumes with that label. Volumes made before this change carry no label and are no longer swept: remove those once by hand, from a list of name shapes you have read and confirmed (`podman volume ls`), for example `*-cargo-reg`, `*-cargo-git`, `spira-unit-cargo-target-*`.
