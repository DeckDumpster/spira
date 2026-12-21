`batcher.forge` has a new effect, `batcher.forge.condition`, run by `worker-git`. A forge batch that
fails to open raises the condition `batcher/<repository>` on the control store, shown on the ops pane
as BATCHER STUCK until the batcher opens a batch. The failed round is no longer cut again: only the
open is retried.
