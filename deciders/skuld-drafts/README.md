# skuld-drafts

Holds one condition on `watch/skuld-drafts/<request>` for each Skuld request that is DONE and
holds a draft neither filed nor declined, until none is unfiled, and files what the source check
allows. It is woken by a change under
`lifecycle/` or `planning/`, at most once a minute.

A look is made of rounds. It is given the keys that moved in the store since the revision it
carried (the first look takes the head as its baseline and holds nothing), adds the requests it
already holds, and reads their states a hundred at a time.

The first look also fixes a cutoff, kept in the carry and never moved. A request that was DONE
before it is never read, held, filed or given a source-check pass, whatever later moves on it, and
a line already standing for one is cleared. A request made DONE after it, including again after
being reopened, is held like any other. For each one that is DONE it asks for the
content of the request (`content show`), which carries its labels, notes and metadata; the answers
decide what is held, from `drafts` for what became of each draft.

A request that cannot be read does not stop the others. If it was held it stays held; if it was
not, the revision does not move past it, and the look is made again after a minute. A look whose
slice was read in full is followed by another without waiting for a change.

A look journals its carry only when it changed what is held, or makes a call: any other write would move the head the
next look reads, and the look would never end. Everything between the rounds of a look, and a
revision that moved alone, is kept in memory, and a restart resumes from the last journaled carry.

Where the check has no objection the look files the unfiled drafts and applies the replacements,
one call at a time, through `work skuld-file` and `work skuld-amend`, which run `bead.sh file
--drafted-by` and `bead.sh amend --replace --drafted-by` as the Concierge does, so every refusal of
a hand filing is a refusal here. Drafts are filed in note order, each after those its `Depends:`
names; an express request's items are filed express; a replacement is applied only while its item is
READY or REWORK. Each look that files or applies anything publishes one line on
`watch/skuld-drafts/event`. A refused draft keeps the request held, its line naming the refusal and
what is held back behind it, and is tried again only once the request's notes or draft records
change. Drafts whose `Depends:` lines lead back to each other are named there and not tried. A call
is journaled before it is made, and one that was not answered is made again after a minute until it
is, so what it filed is announced; a draft the request records as filed is never filed again.

A source-check pass filed for a request labelled `repo-contract-fix` carries that label. Each
filing is journaled until the pass is recorded on the request, and has the deadline of its own
call: the decider wakes then and files the pass again, or only records it where it is already
filed. A refused filing is not made again until the
drafts owed or the request's labels change, and the request's line names the refusal.

The line also says where the source check stands for the request: not in force where `source-check`
is not rostered; awaited, and OVERDUE once `SPIRA_SOURCE_CHECK_DEADLINE_SECS` has passed since the
pass was called; `gaps` with the failing rows of the ledger; or clear. A chain's third round with `gaps` raises one ask, to the operator
or, for an issue-sourced request, the Concierge; the line names it. The chain is read from the origins the redrafts name, listed only while
a request holds `gaps` and something unknown to the last listing moved.

A `Depends:` line may name another issue's or request's work (`drafts::depends`). Before filing, the
look asks `spira-lc skuld-depends <request>` what each matched request's lines name. A draft with a
reference not yet resolved is not filed and costs no redraft, pass or ask; its request's line names
the reference and what it still lacks, or why it can never resolve. The change that resolves it
moves the store, which wakes the look that files the draft, with one edge to each item.

Where `source-check` is rostered and finds `gaps` before the chain's third round, the look files the
redraft through `work skuld-redraft`: `bead.sh file --for skuld --redraft-of`, with the request's
title, repository, priority and express mark, its brief followed by every failing row of the ledger.
Each redraft names, under `## Drafts to redraft`, the drafts it redrafts, and records the request
it was made from. A draft neither filed nor declined is declined, through `work skuld-decline`,
only against a redraft made from its request that names it; another redraft is filed for the drafts
none names. The request is released once each is named, and both are said on
`watch/skuld-drafts/event`. Redrafts made from one request are one round of the chain. A redraft records who filed it, and one the Concierge files with `--redraft-of` keeps the chain's origin, source and issue and starts its own count at round 1; the ask for a count's third round and the line name only the requests of that count. A redraft filed before the record counts as one Spira filed. A
refused redraft keeps the request held, its line naming the refusal, and is tried again only once
the request's notes or records change. A refused decline is said once on the event topic and stays owed
the same way, until the draft is filed. Both calls are journaled before they are made, so a look
that stops among them is finished by a later one.

A request whose source is a GitHub issue the intake trusted (a `github:` ref on it or on its
redraft origin, never `github-untrusted:`) is checked, held, redrafted and declined like any
other. The one difference: the third round of its chain asks the
Concierge, naming the request, the issue and the failing rows, and no step of the chain asks the
operator.

Where `source-check` is rostered, a review that would replace a follow-up's body and an amendment
are not applied at `work done`: the request records each under `skuld_held.*` and the follow-up is
held. The line names what is held until a `match` over it, or the operator's `steward overrule`,
applies it (`spira-lc skuld-apply <request>` applies what the check already allows).

A draft, replacement or review may name a step owed before filing: `Before filing: <what is owed>;
by <who>`, above any `Open:` line. While no record on the request says those lines are done
(`bead.sh owed-done`, kept under `skuld_owed.*`), nothing files or applies the text: not this look,
a hand filing, `work done` or `skuld-apply`, whatever a match, an overrule, an express mark or an
absent source check would allow. A follow-up under such a review is held. The line names each held
draft, each step and who owes it, what waits behind it and the command that records it; the other
drafts are filed as usual. The record holds while the draft is resent with the same lines. Once it
is written, the look files or applies what the check allows, a held review through
`work skuld-held`.
