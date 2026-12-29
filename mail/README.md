# mail

`mail` is how components and sessions send a person-readable message to a named recipient: the operator, the
Concierge (the operator-facing agent session) or a dwarf working a bead. Messages are files in maildir
mailboxes on the local disk, so any mail client can read them and nothing depends on a network. The crate
exists because a message to the operator is expensive: it enforces what such a message must contain, turns a
question into a tracked *ask* (a bead that stays open until answered), and carries the answer back to the
work that was waiting. It is a library used by most components that report something, and a program used by
scripts, hooks and sessions. It calls the lifecycle store for bead reads and writes, `bead::statute` for the
statute check on outgoing text, and `tsd` to record alarm attempts.

## Interface

**Program `mail`.** Failures print `mail: …` and exit 1 unless noted.

| Verb | Purpose |
|---|---|
| `send <mailbox> --from <who> --subject <text> [flags] < body` | deliver one message; flags below |
| `list <mailbox> [--unread]` | one line per message |
| `read <mailbox> [<message>]` | print a message (the oldest unread if none is named) and mark it seen |
| `count <mailbox>` | number of unread messages |
| `done <mailbox> <message> [<note>]` | mark seen and replied, appending the note |
| `archive <mailbox> <message> --why <text>` | move a message to the archive |
| `sendmail [--to <mailbox>] [--from <address>] [--in-reply-to <msgid>] [--check]` | deliver an RFC 5322 message, or a bare body, from standard input, routed by its headers |
| `ensure <mailbox>` | create a mailbox; exit 2 on an invalid name |

`send` flags: `--kind <kind>`, `--urgent`, `--default <text>`, `--class <permissions|policy|destructive|design>`,
`--bead <id>`, `--requested-by <who>`, `--digest`, `--condition <key>`, `--dry-run`. On success it prints
`mail send: sent <msgid> to <mailbox>`, followed by `; ask <id>` when an ask was filed and by
`(rerouted from operator: <why>)` when the message was redirected.

**Library.** `cmds::send_with` and `send_recorded` (the send path), `sendmail::{deliver, find_message_by_id}`,
`reconcile::{pending, mark, inbox_row}`, `tidy`, `maildir` (mailbox primitives, `mark_seen_by_id`,
`reader_mailboxes`), `message` and `rfc822` (parsing), `lint`, `kinds`, `env::Env`.

**Config keys.** `SPIRA_MAIL` (mailbox root), `SPIRA_MAIL_KINDS`, `SPIRA_MAIL_INDEX`, `SPIRA_MAIL_MUTE`,
`SPIRA_MAIL_READERS`, `SPIRA_MAIL_REPEAT_WINDOW`, `SPIRA_MAIL_TIDY_FRESH`, `SPIRA_LOOM_BUDGET_MS` (how long
to wait for a body on standard input), `SPIRA_ID_PREFIX`, `SPIRA_ASK_LABEL`, `SPIRA_DB`,
`SPIRA_OPERATOR_ACTOR`, `SPIRA_RUN`, `SPIRA_STATUTE_GUARDS`. Environment only: `SPIRA_MAIL_FROM`, `BEAD_ID`,
`SPIRA_MAIL_LOCK_TIMEOUT_MS`, `SPIRA_BDQ_CONN_RETRIES`, `SPIRA_MAIL_ALLOW_BLOCKING`, and the override
variables `SPIRA_MAIL_LINT_CONSIDERED`, `SPIRA_MAIL_REPEAT_CONSIDERED`, `SPIRA_MAIL_OPERATOR_CONSIDERED`.

**Hook.** `spira/hooks/dwarf-mail-deliver.sh` is a tool-use hook in a dwarf's session. After each tool call
it moves anything in `<mail>/dwarf-<bead>/new/` to `cur/` as seen and returns the text to the session as
added context, so a dwarf receives mail without asking for it.

**Topics.** The crate publishes nothing itself. The runtime's mail task publishes unread mail on
`mail/<mailbox>/<id>` from what this library reports.

## State it owns

| What | Format |
|---|---|
| `<mail>/<mailbox>/{tmp,new,cur}` | maildir; a file in `new/` is unread, in `cur/` with flags `:2,S` seen and `R` replied |
| `<mail>/archive/cur` | archived messages |
| `<mail>/thread/<ask>/`, `<mail>/thread/pending/` | the replies on each question; the ask-backs a dwarf session still owes a reply to |
| kind files under `spira/mail/kinds/` | one per kind (`question`, `suit`, `note`, `report`, `alert`, `event`, `decision`): required headers and required body sections |
| the index (`SPIRA_MAIL_INDEX`) | tab-separated: mailbox, message id, tracking bead, kind, default, work bead |
| `<run>/mail-repeat/<fingerprint>` with `.lock` and `.refused` | repeat guard records |
| `<run>/mail-reconcile/<message id>` | per-reply ledger of completed steps |
| `<run>/spira-sendmail/*.eml` | spool; a file remains only when delivery failed |

Each message is RFC 5322 text. Besides `From`, `Subject`, `Date` and `Message-ID` (`<id>@spira`) it may carry
`X-Spira-Kind`, `X-Spira-Default`, `X-Spira-Requested-By`, `X-Spira-Urgent`, `X-Spira-Digest`,
`X-Spira-Condition`, `X-Spira-Channel` (how a reply arrived, recorded on the ask; `mail` when absent),
`X-Spira-Bead` (the tracking ask), `X-Spira-Work-Bead`, `X-Spira-Lint-Override` and
`X-Spira-Repeat-Override`.

## How it works

**Sending.** `send` runs a fixed sequence of checks and stops at the first refusal; nothing is written
before all pass.

1. The body must be non-empty and the mailbox name valid.
2. Mail to the operator that looks like a test (`probe`, `deleteme`, `plumbing test`, `test ping`) is
   refused.
3. The operator's door. Kinds `question` and `decision` need `--class`, `--default` and filled sections
   `## Question`, `## Default`, `## Class basis` and `## What was read` (the approved designs, operator
   rulings and statutes the sender read, and why none of them answers the question; it only has to be
   filled). Kind `report` needs `--requested-by`. Kind `alert` needs
   the operator override. The door judges the kind before anything else, and no flag admits another kind:
   `--digest` does not, and neither does the override. The override (`SPIRA_MAIL_OPERATOR_CONSIDERED`)
   waives the ask rules for a `question` or `decision` and admits an `alert`; a `report` needs
   `--requested-by` with or without it. A `question` or `decision` that fails the door is refused. Every
   other message that fails it, including an `alert` without the override, a `report` nobody requested
   and every other kind, is rerouted to the `concierge` mailbox, with the reason on stderr and as the
   first line of the body, and carries no ask.
4. Statute check. Text bound for the operator or the Concierge is matched against the statute registry; a
   statute marked to refuse stops the send, one marked to show is prepended to the body. An unreadable
   registry refuses.
5. A recipient `dwarf:<bead>` maps to the mailbox `dwarf-<bead>`, which must already exist.
6. Headers are validated (no folding tricks, NUL or bare carriage return).
7. Duplicate guards: a question about a work bead is refused when the same question (exact subject) is
   already open on that bead, or was sent for it within a day. Other operator mail is refused when the same
   sender, normalised subject and mailbox were used inside `SPIRA_MAIL_REPEAT_WINDOW`. Both work under a
   file lock.
8. Lint (`lint.rs`): a real `From`; a subject that does not lead with a bead id; a body that says more than
   a bead id; the kind's required headers and sections; `--urgent` needs `## Why it is urgent`.

Then, for a `question` or `decision` to the operator, `send` files the tracking ask: a bead labelled with
`SPIRA_ASK_LABEL` and `work-bead:<id>`, related to the work bead. The subject gains ` [<ask id>]`. With
`--bead`, a summary of that bead is rendered into the body. The message is written to `tmp/` and renamed
into `new/`. If delivery fails the ask is abandoned again. Finally the index line and guard records are
written. When `SPIRA_MAIL_MUTE` is set, mail that is not about a work bead is delivered already seen.

**Replying.** `sendmail` takes a complete message, as a mail client or the submission listener produces it,
or a body alone (standard input whose first line is not `Name: value`) with `--from` and `--in-reply-to`
supplying the headers. A header standard input already carries is never overridden: a flag that differs from
it is refused. A message without a `Message-ID` is given one. A message with no `In-Reply-To` is delivered,
and the printed line says it lifts no ask hold.
It finds the message named by `In-Reply-To`, delivers the reply to the mailbox of that message's sender (a
persona name or a missing mailbox falls back to `concierge`), and marks the original replied. It changes no
bead. `--check` only proves that parsing works and the `concierge` mailbox is writable.

Headers are read in two ways on purpose (`message.rs`). `list` and the tidy rules scan the whole file for the
first line starting with the header's name, case-sensitively. `sendmail` reads only the header block, up
to the first empty line, and ignores case, so a body line that happens to start with `Subject:` or
`In-Reply-To:` is never taken for a header of the reply.

**Asking back.** A question can be asked back on without closing it (`thread.rs`). The message has
`X-Spira-Kind: ask-back`, is threaded to the question, and carries `X-Spira-Answers: no`, so no pass applies
it. It goes to the asking persona's live dwarf session on that item, else to `concierge`. If that session
ends before anyone replies and the ask is still open, the next `mail.answers` pass sends it to
`concierge`. An agent
replies with `mail sendmail --in-reply-to "<ask-back id>"`, and may carry `X-Spira-Default` to revise the
recommendation. Such a reply, and any reply under an agent's name (a persona, or `claude`) on a question
that has been asked back on, is delivered with `X-Spira-Answers: no` and closes nothing. The operator's reply
to the question is still his answer.

Every reply on a question is headed `X-Spira-Thread: <ask>` and also copied into `<mail>/thread/<ask>/`, so
that a teardown or a tidy of the mailbox it reached takes nothing from the conversation.

**Reconciling.** The runtime's `mail.answers` task connects replies to beads. `reconcile::pending` lists
every reply younger than three days whose ledger is not complete, with what its ledger already records, and
`reconcile::mark` appends to that ledger, so a rerun resumes rather than repeats. The task decides and runs
the steps (see [Runtime tasks](../docs/components/runtime-tasks.md)):

| Step | Effect |
|---|---|
| `note-orig` | note the reply on the tracking bead |
| `close` | for a question or decision, record the answer on the ask first (closing the bead would withdraw it); close the tracking bead for kinds `question`, `decision` and `suit`; a refused close becomes a note plus a line in the Concierge's mailbox |
| `note-work` | note the answer on the work bead |
| `lift` | lift the ask hold on the work bead |
| `answer` | record the ask as answered |

A step that fails thirty times is abandoned with a message to the Concierge.

**Tidying.** The runtime's `mail.tidy` task archives what no longer needs a reader, by this crate's `tidy`
rules (`scan`, `keeps`, `open_asks`, `archive`). It keeps the first message of a subject while its bead is an
open ask, while it is a read alarm whose condition is still raised (asked of the owning tool), or while it is
fresh and its bead is not closed. If the store cannot be read, nothing is archived.

After archiving, `tidy::prune` deletes archived mail older than `SPIRA_MAIL_ARCHIVE_KEEP` seconds (default 90 days,
`0` keeps everything), at most 500 a pass. Mail whose `X-Spira-Bead` or `X-Spira-Work-Bead` header, or whose index
line, names a bead not known closed is kept; if the store cannot be read, nothing is deleted.

Deleting an ask's mail does not close the ask.

**Finding a message by id.** A message is delivered under a filename derived from its Message-ID: the local part of
an `@spira` id this program minted, otherwise a digest of the id (`maildir::name_of_id`). `find_message_by_id`
looks that name up in each mailbox's `new/` then `cur/`, and opens nothing. Mail not stored under its id's name
(delivered by an earlier version) is not found: an answer to it is delivered as an answer to an unknown id.
No mail verb opens every file of a mailbox: `list` and `read` open the mail they show, `tidy::scan` the one
mailbox it tidies, `reconcile::pending` the replies inside its window and their originals, and `prune` the
archived mail past its keep time. `prune` alone lists the archive. A reply archived inside the window is also
linked into `archive/replies/`, which is all `pending` reads of the archive.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| operator ask missing class, default or sections | `refusing an ask for the operator` and what is missing | supply them; the kind file under `spira/mail/kinds/` shows the shape |
| lint violation | the rule broken | fix the message, or set `SPIRA_MAIL_LINT_CONSIDERED` with a reason |
| repeat inside the window | the earlier message is named | wait, or set `SPIRA_MAIL_REPEAT_CONSIDERED` |
| the same question on a work bead again | it is already waiting for an answer and must not be sent again | wait for the reply |
| statute refuses the text | the statute's slug and text | change the plan, or set the statute override with a reason |
| statute registry unreadable | refusal; an unchecked send is not a pass | restore `SPIRA_STATUTE_GUARDS` |
| `dwarf-<bead>` mailbox absent | refusal | the dwarf is not running; address the Concierge |
| repeat lock not obtained within `SPIRA_MAIL_LOCK_TIMEOUT_MS` (default 30 s) | refusal; the lock is held from the check to the stamp, and a holder that never releases it makes later sends refuse, not hang | retry |
| ask could not be filed | the send fails before delivery | the store answering |
| delivery failed after the ask was filed | the ask is abandoned; the send fails | fix the mailbox |
| `sendmail` cannot deliver | the message stays in `<run>/spira-sendmail/` | redeliver from the spool |

## How it is tested

Unit tests in each module use temporary maildirs and fake `Bd` and `Lc` traits for the store.
`tests/sendmail_verb.rs` runs the built program and `tests/dwarf_hook.rs` runs the hook script under a shell.
Delivery through a real mail client and the full ask round trip against a live
store are covered by the simulator and acceptance runs, not here.
