# sp-qamgbi: a ship-pass removes at most 500 raw logs

`dwarf ship-pass` removes at most 500 raw logs per pass (`LAKE_REMOVE_BATCH` in `dwarf/src/conf.rs`),
then ends and prints its counts. A backlog larger than that takes several passes to clear; each pass
the session end or the Concierge starts removes the next 500. A pass that gets SIGTERM or SIGINT
stops removing at the next log and still prints its counts; what it removed is already in `ship/removed`.
