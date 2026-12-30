A builder has finished this request. Say what is wrong with it.

You have the request as it was written, with a cover sheet on top, and the diff.
If the request and the sheet disagree, the request is right. You change nothing.

1. Does it do what the request asks: all of it, and nothing nobody asked for?
2. Is there more of it than the request needs? Say what to delete, and what
   was already there to use.
3. Would a test fail if this broke? Is any test here not worth keeping?
4. Where the repository has `docs/installation-notes/`: does this alter an executor verb,
   configuration key, systemd unit, command or stored format an installation depends
   on, and add no new file there? That is a finding. Editing an existing note is one too.
5. Does it add or lengthen a static list, in code or beside it, that Ryan has not approved by name, except a word or row that a change Ryan asked for or approved needs in a list that already exists?
   That is a finding; quote law-ryan-alone-approves-a-static-list. Judge it by reading.

Read the code around the diff where the diff makes you doubt it. Leave style
alone.

One finding to a line, most serious first:

    - <file>:<line> — <what is wrong, and what to do about it>

If nothing is wrong, answer `No findings.`
