# untagged-images

The positive control on testenv's image cleanup: a podman store holding more dangling images than `SPIRA_UNTAGGED_IMAGES_MAX` is a gap. It declares no step: a gap that stands past the grace is handed to an incident as `reconciler:untagged-images`. No podman store is no check.
