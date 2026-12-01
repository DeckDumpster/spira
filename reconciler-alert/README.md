# reconciler-alert

`reconciler-alert` is a small program that turns one verdict into at most one mail. It exists so a caller
outside the reconciler's process can use the same alert rules: one evidence-carrying wake to the Concierge
per gap streak, and an escalation path to the operator that accepts only three classes of question. The
rules are `reconciler_engine::alert`; this crate adds argument parsing, the dedup file and the mail send.
Nothing in the harness's own code invokes it; it is listed among the release's programs in `spira/deps.toml`.

## Interface

Program `reconciler-alert`:

| Verb | Arguments |
|---|---|
| `gap` | `--invariant <key> --now <secs> --state <path> --status satisfied\|gap\|unobservable` and, as the status needs, `--desired <s> --observed <s>` or `--reason <s>`; optional `--since <secs>`, `--is-gap`, `--remedy-failed`, `--last-remedy <s>`, `--from <sender>`. |
| `escalate` | `--class <c> --subject <s> [--default <d>] [--from <sender>]`, body on stdin. |

Success prints `reconciler-alert: <outcome>` and exits 0. Any error prints `reconciler-alert: <error>` on
stderr and exits 1.

Config keys: `SPIRA_METRICS_ENDPOINT` (invocation metrics), plus whatever the mail library resolves.

It runs one outside program, `tmux has-session -t =concierge`, to say whether the Concierge is present.

## State it owns

The file named by `--state`: a JSON map from invariant key to the `since` of the streak last alerted. The
format is shared with the reconciler's `reconciler-alerted.json`.

## How it works

`gap` rebuilds a `Verdict` from its flags, loads the state file and asks `should_alert` whether this streak
has already been alerted. It saves the updated map before sending anything. When an alert is due it composes
the evidence body (invariant, desired against observed, how long, last remedy) and mails it to the
`concierge` mailbox with kind `alert`. The outcome line says `sent to concierge` when a tmux session named
`concierge` exists and `concierge not running, queued in its mailbox` when it does not; the mail is
delivered either way.

`escalate` reads the body from stdin and classifies `--class`. For `permissions`, `policy` or `destructive`
it requires `--default` and mails the `operator` mailbox a `question` with sections for the question, the
default and the class basis. For any other class it does not reach the operator: it mails the Concierge an
`alert` whose subject begins `escalation refused`, with the original body attached.

## How it fails

| Trigger | Message |
|---|---|
| No verb or an unknown one | `usage: reconciler-alert gap\|escalate ...` |
| Missing `--invariant`, `--now`, `--state`, `--status`, `--class` or `--subject` | `missing --<name>` |
| `--now` or `--since` not an integer | `--now must be an integer` |
| `--status gap` without `--desired` or `--observed`; `unobservable` without `--reason` | names the missing flag |
| Unknown `--status` | `unknown --status <x> (want satisfied\|gap\|unobservable)` |
| State file cannot be written | `could not persist <path>: <error>`; no mail is sent |
| Operator-class escalation without `--default` | `escalating to the operator requires --default ...` |
| Mail library refuses the send | the library's error |

A streak already recorded prints `<invariant> — no alert (deduped or not a gap)` and exits 0.

## How it is tested

Unit tests in `src/main.rs` drive `run_gap` and `run_escalate` through an in-memory `Wake` implementation
that records mail and answers whether the Concierge is running, with state files in a `testkit` temp
directory. `tests/no_fork_edges.rs` (feature `integration`) checks that the only launch of another program
is the marked `tmux` call. Real mail delivery is not covered.
