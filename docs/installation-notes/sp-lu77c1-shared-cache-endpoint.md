Project tiers, a foreign repository's CI entry and registered round checks are now handed the shared
compile cache's URL as `SHARED_SCCACHE_ENDPOINT`, from `SPIRA_SCCACHE_DAV_ADDR`; a project reads that
variable instead of naming an address. The executor `run` job carries two new fields, `sccache_endpoint`
and `check_sccache_endpoint`, so an executor host needs this release. On the Docker backend the name
`host.containers.internal`, which a container on this host is handed, may not resolve.
