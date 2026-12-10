# open-children

Keeps the open-children label on the beads that have children still open. A claimable bead in
scope with an open child of its own, and no work of its own, would only wait for its children, so
it is labelled and the claim passes it by; the label comes off when its children close. It asks the
content door for each add and remove through `sentinel-pass.content_label`. A child that waits for
its parent (the split label) does not count. An empty label turns it off.
