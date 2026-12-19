# edda

`edda` answers "what happened?": it puts together, when asked, what each writer in Spira keeps about the
time between two points, in the order those records give. It writes nothing, and nothing in Spira decides by
what it prints.

## Interface

| Command | Purpose |
|---|---|
| `edda <from> <to>` | Everything between the two points; what nothing orders is shown side by side. |
| `edda <from> <to> --about <id>` | What concerns one item, session, round, commit or pull request. |
| `edda --why <entry>` | The causes behind one entry, as far back as the records go, and where they stop. |

`--json` gives any of them to a program: the entries, each with `id`, `class`, `because`, `seen`, `at`, `who`,
`about` and `what`, listed in one line that respects the order, plus the threads that stood side by side, the
links between entries, what contradicts itself, the sources and the counts.

A point is a store change number, or a time (`2030-01-02 09:00`, `09:00` for today, or with an offset), which
stands for the first lifecycle change at or after it.

Exit 0 when the edda was printed; 2 when the arguments are wrong or the store cannot be read. A source other
than the store that cannot be read is named as such under the edda.

## The order

One entry comes before another when it is the same writer's with a lower number, when the other names it in
`because`, or when it is the store's and the other had seen its number. No clock orders anything; clocks are
shown, and bound how much of each source is read.

An entry is left out when that order puts it before the first point or after the second. The scheduler, sagas
and git are also bounded by clock: they are read for the span the two points cover, since most of what they
hold is ordered against neither point. Causes and answers outside the span are followed.

What was live at the start is taken from the day of store changes before the first point, so something that
has not changed for longer is not listed.

## Sources

| Source | Read through | What orders its entries |
|---|---|---|
| Store | `spira-lc audits`: one entry per change that made a lifecycle event | the change number |
| Scheduler | the event history in VictoriaLogs (`SPIRA_VICTORIALOGS_URL`) | the writer's numbers (one writer per start of the scheduler), and the cause each event names; its ancestors are fetched |
| Sagas | `<SPIRA_RUN>/<item>.saga`, attempts split on `SPIRA_TRACE_MARK` | the line order within an attempt |
| Askers | `<SPIRA_RUN>/*.asks`: what each asker kept of its store calls (`work:<request>` asked and answered entries; the scheduler's answered effects), the first entry of each program run (`run:<program>:<pid>-<ms>`: program, commit, configuration) and each GitHub delivery that came in (`gh:<delivery>`) | the asker's own numbers, then the store numbers its answer names; a run by the id that started it |
| Git | `git log --all` in each registered repository | a commit's parents |

A scheduler start's first entry names its program, its commit and its configuration. Each scheduler entry says whether its turn was committed, not committed, or is memory only, or unknown when its writer has no commit record in the read (named under the edda); a writer whose numbers skip is named under the edda with how many entries it lost. History written before writers were numbered reads as it did: each entry on its own, ordered by its cause. `SPIRA_RUNTIME_EDDA_CHAIN=0` turns the writing off.

A store change carries the `because` its call named, and edda reads it as the change's cause. Writing it is
switched off by `SPIRA_LC_ASKERS`; changes already written stay readable.

A unit the scheduler starts is handed the id of the step that asked for it. The queue, the gate, a round's cut and its pass, the release, the claim and a session name it as the cause of their first entry, and their store calls and a session's `work` calls follow from that entry. A program started by hand or a timer has no cause named, and keeps its first entry only with the first store call that is kept (a read is not), so a run that makes none leaves no entry. A `forge.changed` event comes of the delivery it was submitted under. Writing all of this is switched off by `SPIRA_STARTS_NAMED`; what was written stays readable.

A task's saved state (`*.state`), and a map keyed by item, concern no single item: `--about` does not take an
entry for them. Commands, notes and mail pass through the session transcript's redaction.

## The counts

- **Causes that lead to no entry:** causes named by a shown entry, or by anything that caused it, that no
  source holds.
- **Things asked with no answer.**
- **Changes with no asker:** store changes and commits that name nothing that asked for them.

Under them, the commit ids the store names are compared with what the repositories hold now. GitHub and the
titles and notes store are not read, so not compared.
