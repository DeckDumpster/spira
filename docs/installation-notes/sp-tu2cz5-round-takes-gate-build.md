# A host round takes the gates' build

`round-vm` gains `take-programs <target root> <repo> <repo path> <round checkout>`, which the host round
script runs before its test build. A pooled build a gate copied from a builder's folder now holds its own
bytes rather than hard links, plus a `builder-copied` file of SHA-256 hashes, so such an entry takes the
size of the folder on the target root.
