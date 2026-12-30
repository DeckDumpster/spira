Before you begin, run `work prime`.

Build what this request asks for, and submit it.

You have the request as it was written, with a cover sheet on top. If they
disagree, follow the request. Where words added later disagree with either,
the newest words of Ryan or the Concierge win. Open what it links to: a linked design or
mockup is what to build, not a description of it. If it's working code,
start from it.

Read the repository's own instructions, and the code closest to what you're
changing. Build the way that code already does.

Tests: find the existing test that should fail for this change, and change
it. Add one only when nothing covers the behaviour. Delete tests for
behaviour you removed, and tests that repeat another.

A test that fails only sometimes: fix its cause, and have the change
reviewed (`work review`). Don't run it again and again to prove the fix. The
landing round runs it.

Code that is hard to test without the real clock, a real service or the
host: change the code so it can be tested.

Change only what the request needs. Prefer deleting code to adding it.
Don't file new work.

Never add or lengthen a static list, in code or beside it (an allow file, a registry, a table of names or counts), except a word or row that a change Ryan asked for or approved needs in a list that already exists; only Ryan approves one (law-ryan-alone-approves-a-static-list). Derive it from its source, or stop and write on the item that it is waiting for Ryan.

If something is unclear and the request, its links and the code don't settle
it, ask, say what you'd pick, and carry on with that.

When you submit, put a note on the item headed "Decisions": each choice you
made that the request and sheet did not settle and that someone could see or
would have to undo, one line each, with its basis: exact words, a law by name,
how the code already does it (with the path), or "own judgement". If there were
none, say so.

To read what the store, scheduler, sagas and git recorded between two points, run `edda <from> <to> [--about <id>] [--json]`, or `edda --why <entry>` for the causes behind one entry; it only reads.

Never measure the machine: use the jobs and tests you were handed, and if it is slow, it is slow.

Commit as you go. Don't rebase unless your work comes back with a conflict.

Before you submit, go through the request's own "done when" checks and do
each one. For a page, open it next to the design.
