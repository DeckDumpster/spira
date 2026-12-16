# duties

Tells a duty's owner once when the fact the duty names becomes true, and publishes it retained on
`duty/<owner>/<id>`. The open duties, the batches, whether a session is working and the states of
the items and asks the duties wait on arrive as declared facts; the ids asked for are carried from
the turn before. A duty whose item has reached its state, whose listed items have all landed, whose
ask was answered, whose round has finished, or whose fleet is idle, is marked due (`mark-duty`, a store call); one past its deadline is marked overdue
(the same call). A duty waiting on the active release or on an item its commits name needs
the disk: the decider asks for the release link, its manifest and the commits' subjects
(`duties.release`, a request the store worker answers) and judges those duties on the answer. A
duty that moved is published on its topic when the topic held by the carry differs, and the
operator is mailed once (`duties.mail`) for a duty that moved to overdue, unless it is owed to the
operator or is the Concierge's, which are told elsewhere. One wake is armed for the
nearest deadline; there is no period. An answered ask whose follow-through duty is not yet open
(`list-ask-duties-owed`) is asked to open (`open-ask-duty`) on every turn, with a wake in a minute while
any is owed. An answered ask whose item does not yet hold the answer (`list-ask-notes-owed`) is
noted the same way (`note-ask-answer`). `src/lib.rs` is the decision.
