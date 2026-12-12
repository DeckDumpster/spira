# queue-mergeable

Ejects a certified branch that no longer merges onto its base. It reads the certified items from the store and asks `source-reconciler` which of their branches merge; each that does not is a gap, and one is ejected per turn through `queue eject --conflict`, run by `source-reconciler`; the item returns to rework as `batch-conflict`, its send-back naming the base and the conflicting paths. A gap its steps do not close is handed to an incident as `reconciler:queue-mergeable`.
