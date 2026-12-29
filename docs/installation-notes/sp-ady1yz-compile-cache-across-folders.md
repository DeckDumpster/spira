The compile cache now answers across folders. It needs sccache 0.21.0 or later, which the current
`flake.lock` already provides; `spira-install` fetches that release where the one on `PATH` is older. A
`spira-sccache-server` unit still running an older sccache needs one `systemctl --user restart`. Every
cache key changes once, so the first builds after this lands compile from cold.
