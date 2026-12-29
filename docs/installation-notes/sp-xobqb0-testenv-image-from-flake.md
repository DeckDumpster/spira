# The testenv image takes its tools from the flake

The image's third-party tools are `flake.nix`'s `spira-env` and `spira-dev-env`, and its tag hashes
`flake.nix` and `flake.lock` in place of `spira/deps.toml`, so every flake upgrade gives a new image.
A round never builds its image: put the new one in the store the round uses (`round-vm template` for a
round VM). The image is larger than before.
