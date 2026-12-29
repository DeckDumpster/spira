# sift

`sift` screens certified beads before a round takes them. A round is a batch of branches merged and tested
together, and it is expensive: one member that cannot merge, or that duplicates another, costs every member
a pass. The screen answers cheap questions first, per candidate, and sends back the ones that would fail for
a reason already knowable. It is a library with a small status program. [`batcher-cut`](../batcher-cut/README.md)
calls `screen` before every cut, and the `sift` task in [`spira-runtime`](../spira-runtime/README.md) runs
it between cuts; it reaches git and the lifecycle store only through traits. See [rounds and landing](../docs/components/rounds-and-landing.md).

## Interface

The library entry point is

```
screen(probe, store, acts, pool, open_round) -> Outcome
```

`probe` answers questions about git, `store` holds the verdict cache, `acts` performs effects, `pool` is the
certified candidates and `open_round` the members of a round already open. `Outcome` lists the ids in each
class: `pass`, `sifted`, `sent_back`, `superseded`, `capped`, `held`, and `errors`.

The program is `sift status [--json] [--run DIR] [<bead>]`, which prints the cached verdicts.

Two constants are part of the contract: `SEND_BACK_CAP = 3`, and `INFRA_FAULT = "infra: "`, the prefix of an
error that is the screen's own and not the candidate's.

A repository's identity terms are read from `<wiki>/<identity_projects>/<repo>/identity.md`, in the sections
"Identity terms", "Vendored paths" and "Allowed foreign terms".

## State it owns

All under `<run>/sift/`.

| Path | What it is |
|---|---|
| `verdicts/<id>-<tip>.json` | the verdict for one tip at one base: conflict files, patch id, what it is stacked on |
| `send-backs/<id>` | how many times the bead has been sent back |
| `faults.json` | the failed git step on record for each item, with its tries and whether it was told |
| `events/<id>.json` | the bead's screening events: screened, sent back (with count), capped, mending |

## How it works

A verdict is computed once per (bead, tip, base) and cached; a candidate whose triple is unchanged costs
nothing on later screens. The screen produces findings:

| Finding | Meaning |
|---|---|
| `suites-failed` | the bead is stacked on a bead that is itself in rework |
| `policy-violation` | the tip adds another repository's identity terms, or leaves a required target out |

Two candidates with the same patch id are the same change. One is kept: the one already in the open round,
otherwise the lowest id. The other is superseded.

A tip that does not merge onto the landing ref is not a finding: the verdict keeps the conflict and the bead
passes. The cut resolves a mechanical conflict into the round and sends back one the rules do not settle.

Sending back is an ordered effect: an evidence note on the bead first, then the gate-red event on the
lifecycle store, then the send-back fact, then the count. A bead that reaches `SEND_BACK_CAP` is reported as capped, once, and is no longer sent back
automatically.

The screen fails open. If the base cannot be read, the whole pool passes unfiltered and the outcome carries
an error. A single candidate that cannot be judged passes, but is not listed as `sifted`, so the caller can
tell a pass from a judgement. A failed git step is also listed in `faults`, with git's words.

Both callers record `faults` in one ledger (`Ledger`). The item gets a note at once, with no red and no
send-back counted. A second identical failure stops the item: neither caller tries it again, and the
scheduler's task sends the Concierge one message for all items stopped by that failure. Removing
`<run>/sift/faults.json` starts them again. A merge conflict is not a failed step.

## How it fails

| What the outcome shows | Cause | Effect |
|---|---|---|
| `faults` | a git step failed: the base, the trial merge, a diff, patch-id or log | noted on the item, tried once more, then stopped until the ledger is removed |
| an id in `pass` but not `sifted` | that candidate could not be judged | it gets no recorded pass, so no round takes it |
| an id in `capped` | sent back three times for the same class of finding | a person or the bead's dwarf must act; reported once |
| an id in `held` | the identity check could not run | it is retried next pass |
| an unreadable identity file | the repository has no identity terms | the policy check finds nothing |

`sift status` exits non-zero only when the run directory cannot be read.

## How it is tested

`src/tests.rs` drives `screen` with in-memory fakes for the three traits and asserts both the outcome and
the order of effects. The identity parser has unit tests on literal files. One test asserts the fork fence:
the library starts no process itself. The real git probe is run against a throwaway repository for the commit identity and for
a failing step.
