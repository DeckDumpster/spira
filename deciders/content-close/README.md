# content.close

Closes the content bead of every item the control store has finished. Each wake reads the store's
event head (a declared read); while it stands at the carried sequence nothing is asked. A moved
head asks the observe for the store's dry run from the carried sequence, naming each bead still
owed a close; with no sequence carried, the observe starts the cursor at the head. The observe
answers nothing while the world is halted. What the scan lists waits on one skew check, and a
green check asks one close per bead. A failed or lost close is owed to the next scan. `src/lib.rs`
is the decision; `worker-host` reads the halt stamp and the store's dry run and makes each close, and the
scheduler runs the skew check as a store call.
