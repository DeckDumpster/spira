# statute-check

A *statute* is a standing rule of the harness, one short paragraph under a slug such as `law-<name>`, that
every session is bound by. `statute-check` answers one question: which statutes in force govern this piece
of text? It exists because an agent session cannot keep hundreds of rules in mind, so the rules that matter
are put in front of it at the moment it is about to decide something. The crate is a ranking library, a
program that prints the governing statutes for a description or command, and a hook that runs before a
session's shell commands. It also counts, after the fact, a reply that puts a decision to the operator in chat. It reads the statute shelf that [`rule`](../rule/README.md) maintains and is
started by the Concierge's and the dwarves' session settings.

## Interface

**Program `statute-check`.**

| Form | Purpose |
|---|---|
| `statute-check [opts] <description…>` | rank the statutes against free text |
| `statute-check [opts] --command <cmdline> [--context <text>]` | rank against a command and its context |
| `statute-check hook [opts]` | the hook: a tool-use payload on standard input, a decision on standard output |
| `statute-check hook --compacted [opts]` | a PostCompact payload on standard input: forget what that session was shown |
| `statute-check hook --stop [opts]` | a Stop payload on standard input: count a reply that puts a decision to him with no filed question |

Options: `--dir <shelf>`, `--vocab <file>`, `--max <n>` (default 5), and for the hook `--state <dir>`,
`--log <file>`, `--doors <file>`, `--doors-log <file>`.

| Exit | Meaning |
|---|---|
| 0 | statutes printed, each as its slug then its full text |
| 1 | no statute governs the text |
| 2 | usage error, or the shelf cannot be read |

The hook always exits 0; its answer is the JSON it prints.

**The shelf.** One `law-<slug>.txt` per statute. A `ruling-law-<slug>.txt` beside it holds the ruling's
record: its `answers` sentences and stored `cases` are ranked with the text and never shown, and a record with `at` and no
statute is a ruling entered by pointer, shown as his words and where it was ruled.

**Library.** `ruling::{Ruling, Case}`, `finds`, `load_shelf`, `Vocab`, `rank`, `render`; `hook::{find, decide, response, Inputs,
Outcome, compacted}`; `chat::{hook, stop, put_to_him, count_since}`; `doors::{Registry, Resource, parse, glob}`.

**Config keys.** `SPIRA_STATUTE_DIR` (the shelf) and `SPIRA_RUN`. Environment: `STATUTE_CHECK_CONSIDERED`
(the override reason) and `SPIRA_RUNE` (the persona, for the log).

**Files it reads.** `spira/statute-vocab` (synonym sets) and `spira/doors.toml` (the doors registry).

**Hook.** `spira/hooks/statute-check-hook.sh` finds the program in the release and runs `statute-check
hook`. The Concierge's launcher and the dwarf's session settings register it before every shell command, and
with `--compacted` after every compaction. The Concierge's launcher also registers it with `--stop`.

## State it owns

| What | Format |
|---|---|
| `<run>/statute-check/<session>/<door class>` | the time a door's tool was last shown |
| `<run>/statute-check/<session>/statutes/<reader>/<slug>` | the statute text shown to the session, or to one of its subagents |
| `<run>/statute-check/overrides.log` | tab-separated: time, session, classes, reason, command |
| `<run>/statute-check/chat-decisions/<session>.<reply>` | one counted reply: time, session, the words that counted it, tab-separated |
| `<run>/doors.log` | tab-separated: time, persona, resource, tool, event (`blocked`, `retried`, `override`, `used-door`), reason |

## How it works

**The shelf.** `load_shelf` reads every `law-*.txt` file in the shelf directory; the file name is the slug
and the content is the text. No statute is named in the code. An empty or unreadable shelf is an error.

**Ranking.** The query and each statute are split into words of three or more letters, common words are
dropped, and simple suffixes are stripped. Each query word has weight 1. The vocabulary file lists sets of
synonyms, one set per line; a word related to a query word through a set adds 0.6, capped at 2. A statute's
score sums, over the weighted words, an inverse-document-frequency term times the logarithm of how often the
word occurs in its text, plus three times that term when the word is in its slug. Statutes scoring under 40%
of the best are dropped, and at most `--max` are returned, best first.

**The hook's decision classes.** The hook looks only at shell commands. It splits the command line into
segments at `;`, `|`, `&` and newlines, strips leading variable assignments and wrappers such as `env` or
`sudo`, and looks inside `bash -c`. A segment belongs to a *decision class* when it is one of the verbs that
change the course of work:

| Class | Matches |
|---|---|
| `queue rework`, `queue resubmit`, `queue absolve` | those queue verbs |
| `queue round-<verb>` | `queue round open`, `certify`, `land`, `eject`, `abandon` |
| `spira-lc close`, `hold`, `unhold`, `reply` | lifecycle writes |
| `bead file`, `bead amend` | filing or amending a bead |
| `dwarf direct`, `mail send`, `spira-config set`, `batcher cut` | as named |
| `systemctl restart`, `stop`, `start` | with `--user` |
| `reply`, `resolve` | the cockpit's answer tools |
| `pause file` | writing a round pause file by redirection, `sed -i` or a file-writing tool |

**Doors.** `doors.toml` lists resources that have a sanctioned tool, called the resource's *door*: for
example the landing branch, whose door is the queue's hand-landing verb. Each entry says how a command is
recognised as touching the resource (command words, path globs, git refs, systemd units, raw client
programs, or a tracer attached to a named program) and whether only writes count. A segment that touches a
resource without using its door gets the class `door:<name>`. A segment that uses the door passes silently.

**Show once, then name.** A statute's text is shown to a session once; a subagent has its own context and
is shown it separately. An amended statute counts as not shown, and so does every statute after the session's
context is compacted.

- A statute not yet shown: the command is blocked. The reply holds the text of the statutes not yet shown,
  from the up to four that rank highest against the command and its description, and the names of the rest.
- All of them already shown: the command passes, with their names and the command that prints one in full (`work law <slug>` for a
  dwarf, `rule.sh show <slug>` for the Concierge).
- No statute ranks and no door is touched: the command passes untouched.

A door's pointer to its tool and usage is shown by a block too, and again once 600 seconds have passed.
The retry of the same command goes through. The hook is a prompt to read, not a lock. What a caller that names
no session was shown lapses after 600 seconds.

**Override.** A reason given as `STATUTE_CHECK_CONSIDERED="<slugs read, and why this complies>"`, either as
a prefix on the command or in the environment, passes the command at once and is written to the overrides
log, and to the doors log for a door class.

**Decisions put to him in chat.** At `--stop` the hook reads the session's last reply from its transcript,
leaving out what it quotes as code. A phrase that asks him to decide, asks for his yes, or hands him a
command to run is counted and the session is told to file the question, unless this turn filed one to him or
the reply names the id of one still open. The reply that answers the hook is never judged, nor is a dwarf's or
another persona's. Nothing is held: the reply has already reached him. `spira-lc serve` publishes the last
seven days as `spira_ask_week{figure="decisions_in_chat"}`; no record reads 0, an unreadable one publishes
nothing. A phrase check misses decisions worded another way and can count a report that uses these words.

## How it fails

| Trigger | What is seen | What clears it |
|---|---|---|
| shelf missing or empty, command is a decision verb | block: the law cannot be shown, so the decision is not made unread | restore the shelf, or override with a reason |
| shelf missing, command only touches a door | the door pointer is still shown | — |
| `SPIRA_RUN` unresolvable | block: what a session was shown cannot be kept | fix the configuration |
| vocabulary unreadable | a note on standard error; ranking proceeds without synonyms | restore the file |
| doors registry unreadable | a note on standard error; resources are not matched | restore the file |
| payload is not JSON or not a shell command | pass, silently | — |
| `--stop` cannot read its payload, transcript or `SPIRA_RUN` | a notice that the reply was not checked; the turn ends | — |
| program absent from the release | the wrapper script prints that decisions are not being checked and exits 0 | install the release's programs |

## How it is tested

Unit tests cover command splitting and classification, show-once, the override and the doors registry
(`doors/tests.rs`), including that each door's usage text appears verbatim in the file `usage_in` names.
`tests/cli.rs` (feature `integration`) runs the built program against the shipped shelf and vocabulary:
ranking of a known case, the empty-shelf refusal, block then pass for a decision verb, and a hand move of
the landing branch being stopped once and logged. Ranking quality beyond those cases is not measured.
