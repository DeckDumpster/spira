# doomed-stop

Asks a builder to stop when it works stacked on a prerequisite at a tip a round or gate found red:
it would be sent back with the prerequisite. It reads the live lifecycle rows, and for each
(bead, prerequisite, tip) requests `sentinel-pass.stop_doomed`, whose runner re-reads both rows
and leaves a stop already pending. Woken by a change under `lifecycle/`, at most every two
minutes.
