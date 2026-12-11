# untagged-images

The positive control on testenv's image cleanup: the declared container backend's store holding more dangling images than `SPIRA_UNTAGGED_IMAGES_MAX` is a gap. It declares no step: a gap that stands past the grace is handed to an incident as `reconciler:untagged-images`. No backend store is no check.
