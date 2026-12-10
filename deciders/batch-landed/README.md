# batch-landed

Lands a green batch whose head is already on its repository's landing ref. It reads the green batches from the store and asks `source-reconciler` whether each head is an ancestor of the landing ref; each such batch is a gap, and one is landed per turn through `spira-lc land --expect GREEN` with actor `reconciler`. A gap its steps do not close is handed to an incident as `reconciler:batch-landed`.
