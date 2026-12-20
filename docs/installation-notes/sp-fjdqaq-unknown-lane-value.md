# sp-fjdqaq: an unknown lane value no longer empties the repo map

`bead file` drops a lane value its release does not know from that repository's row (warning on stderr,
`repo.<name>.lanes[i]: unknown value "x" …`) and files for every repository the map names.

Activation (`spira-install`) now prints each `[repo.<name>]` row of the config `SPIRA_TOML` names that
still lists a lane value the release does not know, such as a retired `groom`. It changes nothing: edit the
row yourself when convenient. The activation is not stopped by it.
