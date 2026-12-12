# asks.verify

Closes an open ask whose own `VERIFY:` command now passes, and withdraws the ask hold from each
work bead it names. Each wake is given the open ask-labelled beads as a fact. Each ask that
carries a command is checked with one probe request, which runs the command and answers its exit
code and output unjournaled; a passing check asks the close, a close that ran asks one withdraw
for each work bead, and a check that fails or times out leaves the ask open and is asked again at the
next wake. An ask-labelled epic is a held condition. `src/lib.rs` is the decision; the
program's runners in `worker-host` run the command and call the store.
