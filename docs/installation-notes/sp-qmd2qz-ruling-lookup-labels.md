# Ask beads record their ruling lookup in labels

A question's ask bead now carries `ruling:<rank>:<slug>` for each ruling found, or
`ruling-lookup:none`, or `ruling-lookup:failed`. The ops pane and `/lifecycle` draw them as a
`law:` line under the question. Older releases ignore the labels. Nothing to do on upgrade.
