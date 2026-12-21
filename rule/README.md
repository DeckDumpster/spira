# rule

`rule` is the one command that changes the harness's law. A *statute* is a standing rule, a single paragraph
stored under a slug `law-<name>`, that every agent session is given or can look up. Changing a statute
touches several places that must agree: the planning store, where the text lives; an on-disk mirror that
readers use; a generated page in the operator's wiki; and the *statute code*, a numbered book of Parts and
sections in the same wiki. `rule` exists so that these change together or not at all. It is called by
sessions through the `rule.sh` wrapper at the root of the harness and by `spira/lib.sh`; its `code` module
is also used by `work` to resolve section numbers. It reaches that store only through
`spira-lc`'s content door, and calls `spira-lint` for vocabulary and inventory rules, [`sop`](../sop/README.md) for the retirement record format, and two
scripts, `spira/law-synth.sh` and `spira/wiki-commit.sh`.

## Interface

**Program `rule`**, normally reached as `rule.sh <verb>`. The wrapper loads the configuration, refuses with
exit 75 when `rule` is not on the path, and passes `--home <harness home>`. A slug may be written with or
without `law-`.

| Verb | Purpose |
|---|---|
| `enact <slug> "<text>" (--tool <cmd> \| --mechanism <bead> \| --tool none --reason <why>) --part <n> [--answers <decision>]… [--case <words>]… [--dry-run]` | write or overwrite a statute and file it in a Part |
| `point <slug> --at <path> --words <his words> --answers <decision>… [--case <words>]…` | enter a ruling that lives elsewhere, by pointer |
| `case <slug> <words>` | store the words of a question a ruling in force should have answered, and run the cases |
| `retire <slug> --reason <why> [--replaced-by <slug> \| --merged-into <slug>]` | remove a statute, leaving a pointer |
| `list` | every statute in force: slug, word count, start of its first sentence |
| `show <slug \| §N.M>` | one statute's text, following pointers from old numbers and retired slugs |
| `code [--check] [--texts <dir>]` | regenerate the book in the wiki checkout, or report drift |
| `code --land` | bring the book up to date with the store, commit and push it |
| `audit [--file --for <persona> [--repo <name>] [--max <n>]]` | list statutes and rune files that name a tool, verb, skill or path the release lacks; optionally file beads |
| `render-memories [<prefixes> [<budget> [<core>]]]` | print the statute section of a session prompt |
| `system-prompt-split <sysfile> <taskfile> <statutes> <prompt>` | split a rendered prompt at `<!-- task -->` into two files |

All verbs exit 0 on success and 1 on any refusal or failure.

**Library.** `code` (table of contents, pointers, generation, `resolve`), `book::Book` (store access),
`mirror`, `audit`, `memories`, `hook`, and the argument and text helpers in `lib.rs`.

**Config keys.** `SPIRA_STATUTE_DIR` (the mirror; `<run>/statutes` when empty), `SPIRA_RUN`, `SPIRA_WIKI`
(the wiki checkout), `SPIRA_LAW_BOOK` (the book's directory inside it), `SPIRA_STATUTE_PAGE`,
`SPIRA_WIKI_HOOK`, `SPIRA_STATUTE_CORE`, `SPIRA_MEMORIES_CACHE`, `SPIRA_MEMORIES_CACHE_AGE`,
`SPIRA_HOME_REPO`. Environment: `BEADS_ACTOR` or `USER` (who retired), `SPIRA_MEMORIES_CMD` (a test stand-in
for the store read).

## State it owns

| What | Format |
|---|---|
| store keys `law-<slug>` | the statute text, written through the content door |
| store keys `ruling-law-<slug>` | JSON ruling record: `answers`, `cases` (the words, and whether they last found the ruling), and for a pointed ruling `at` and `words` |
| store keys `retired-law-<slug>` | JSON retirement record: who, when, reason, the text, optional successor |
| the mirror directory | one `<key>.txt` per stored key whose content is the text; made to match the store exactly on every write |
| `<book>/toc.toml` | the Parts (number, name, slug, scope) and the ordered slugs in each |
| `<book>/pointers.toml` | arrays `moved` (old section, slug, date), `merged` (from, into, reason, date), `retired` (slug, reason, optional successor, date) |
| `<book>/index.md`, `<book>/<n>-<part>/index.md`, `<book>/<n>-<part>/<n>.<m>-<slug>.md` | generated files; never edited by hand |
| the page `SPIRA_STATUTE_PAGE` | all statutes on one page, regenerated whole by `law-synth.sh` |
| `<run>/law-book.log` | one line per failure to commit the book |
| the memories cache file | the last store read, used by `render-memories` when the mirror is empty |

## How it works

**Identity and number.** A statute's slug is its identity. Its section number `§N.M` is presentation: Part N,
position M in that Part's list in `toc.toml`. When a statute moves, merges or is retired, a pointer row is
written, so an old number or slug always leads somewhere. `code::resolve` follows the chain and reports a
cycle as an error.

`resolve` takes `law-x`, `x`, `N.M` or `§N.M`. A number that names a current section wins over a `moved`
row for the same number. From the slug it follows merged and retired-with-successor rows for as many hops
as there are, printing one line per hop, and ends at a statute in force or at a retirement with no
successor. It misses only for a name no record ever held. `rule show` and `work law` both call it.

`pointers.toml` is an input, like `toc.toml`: generation never deletes it. It carries `version = 1`; another
version or an unknown field is refused. A `moved` row is appended by `code` for every committed slug whose
section changed. A `merged` row is written by `retire --merged-into`. A `retired` row is written by `retire`,
and is also rebuilt from the store's `retired-law-*` records, so a retirement
survives the loss of the checkout that carried it. A successor that the store holds and the table of
contents does not yet list takes the old slug's section; otherwise the section is gone and later ones
renumber. A pointer's target must be in `toc.toml` or be carried on by another pointer. A `toc.toml` that
drops a slug the store still holds is refused by name: the book is exactly the statutes in force.

**Enact.** Before anything is written, `enact` refuses when:

- no declaration says what complies with the statute: a tool that performs it, a bead building the
  mechanism, or `--tool none` with a reason for a rule that only constrains judgement;
- `--part` is missing or unknown, or the slug already sits in another Part;
- the text is longer than 130 words;
- the slug or text holds a term from the retired vocabulary;
- the text holds something the inventory rule refuses, such as a real host or path;
- the synthesis hook is not an absolute path to an executable file;
- the same text is already in force under another slug.

It then writes the text to the store. If the store reports an error, `enact` reads the book back to learn
whether the write landed and says which of three cases holds: in force despite the error, not written, or
unknown. The write is followed by three steps that must all succeed:

1. The mirror directory is synchronised to the new book.
2. The synthesis hook (`SPIRA_WIKI_HOOK`, by default `spira/law-synth.sh`) regenerates the single page.
3. The page is committed and pushed through `spira/wiki-commit.sh`, when a wiki checkout exists.

If step 1 or 2 fails, the store is put back as it was, the mirror is restored and the command exits 1. A
statute is therefore never in force without being readable. Last, the book is brought up to date:
`code::catch_up` appends the slug to its Part, drops slugs the store no longer holds, records moves, and the
changed files are committed and pushed. If only this last step fails, the statute is in force, the failure
is logged to `<run>/law-book.log`, and `code --land` finishes the job later. That log is a row of the
shipped watcher manifest, so an unread line reaches the operator through `watchd`'s notify pass.

The book commit takes only the paths git reports changed under the book and commits them as
`law: <verb> <key>`. It makes no branch, worktree or bead, and the harness's landing ref does not move.
Every write regenerates the whole book from the store, so concurrent writers converge. Store slugs that
the book does not yet name are appended under Part 1 in key order, and the enacted slug under its own
Part. `code --land` prints `law: book is up to date with the store.` when nothing is behind or drifted;
`code --check` reports a gap as `behind the store by N: <slugs>`; `code` with neither flag writes the
book without committing it. The book holds `law-` keys only, and a store key of another family is not
counted as behind. A dated `(per <name>, <date>)` mark is dropped from a text wherever it sits when the
page is generated. The memories cache file is removed after every write.

A statute that has to quote a retired term carries the marker `ffx-ok` in its first sentence, which is the
sentence that reaches each Part's index; the vocabulary check then lets it through. `retire` writes no text
and is not checked.

**Rulings.** `--answers` is a plain sentence for what an agent would be about to ask or do when the ruling
applies; `statute-check` ranks it with the statute's text. `--case` is the actual words of a question the
ruling should have answered. New sentences replace the old ones, cases accumulate, and an `enact` or `point`
that names neither keeps both. `point` writes only the record: no page is moved or rewritten, and nothing
joins the book. After every `enact` and `point` all stored cases are run through the ranking with its
default settings; a case that does not find its ruling is printed and recorded, and the write stands. The
refusals below judge the statute text only, not a case, `--words` or `--at`. Retiring a statute forgets its
record; retiring a pointed ruling forgets the record and nothing else.

**Retire.** `retire` requires a reason and, when a successor is named, that the successor is in force. It
writes the retirement record, then forgets the statute; a refused forget takes the record back out. A merge
writes a `merged` pointer and no record. The same mirror, hook and commit steps follow, with the same
rollback. The retired slug leaves `toc.toml`; its pointer stays.

**Generating the book.** `code::generate` is a pure function from the table of contents, the pointers and
the texts to a map of files. Each section page holds the statute text with any trailing case citation
removed; a merged or retired slug renders its pointer instead. Pages carry wiki frontmatter whose dates are
kept while a page's body is unchanged. `code --check` generates in memory and compares: any hand edit, stray
file, unrecorded retirement or move, or statute the book lacks is reported, and the exit code is 1.

**Reading.** `list` and `show` read the mirror, not the store, so a slow or stopped store cannot make the
law unreadable. Only a mirror that has never been filled causes a store read, which then fills it.

**Prompt rendering.** `render-memories` builds the statute section of a session prompt within a character
budget (120000 by default). Statutes named in `SPIRA_STATUTE_CORE` are printed in full; all others, and any
core statute that would exceed the budget, appear as a list of slugs under a heading that tells the session
how to fetch the full text. Runbooks (`sop-` keys) get their own list.

**Audit.** `audit` extracts from each statute and each rune file the script names, `tool verb` pairs in
backticks and placeholder paths, and looks each up in the release. A rune file also names skills, as a
backticked name followed by the word `skill`; each must be `spira/claude-plugins/<plugin>/skills/<name>/SKILL.md`
in a plugin the release's marketplace lists. The audit reports every unshipped one: the allow list
`spira-lint/persona-prompt-refs-allow` holds them back in the gate only. A script's verb is read from its text. A
compiled tool, or the one a wrapper script hands over to, is asked: `<tool> --verbs`, with an empty
environment and a deadline, once per run. A tool that cannot answer is reported as one it cannot tell for,
and its verbs are not judged; the run then exits 2.

With `--file` it files one bead per finding not already named by an open bead, up to `--max`.

## How it fails

| Trigger | What is printed | What clears it |
|---|---|---|
| no compliance declaration | `refusing — a statute must name what can comply with it` | pass `--tool`, `--mechanism` or `--tool none --reason` |
| no or unknown `--part` | the refusal and the list of Parts | pass a listed Part |
| over 130 words | the word count and the limit | shorten the text |
| retired vocabulary or inventory in the text | the offending term and its replacement | reword |
| duplicate text | `already in force as <slug>` | amend or retire that slug |
| hook missing, relative or failing | `wiki page NOT regenerated`; the write is rolled back | fix the hook, enact again |
| rollback also failed | the book and the page are said to disagree | re-run the same command once the hook or mirror works |
| store unreachable | `cannot reach the statute book` | the store answering |
| store error with read-back impossible | told to run `show <slug>` before retrying | check, then retry under the same slug |
| book not committed | `in force but was not committed to the book` and a log line | `rule.sh code --land` |
| `SPIRA_WIKI` not a git checkout, or `SPIRA_LAW_BOOK` not a plain relative path | refusal | fix the configuration |
| retiring a slug with no section | told to run `code --land` first | do so, then retire |

## How it is tested

Unit tests cover argument parsing, the refusals, the mirror, the audit's extraction the store protocol
of `Book` against a scripted store, and a ruling's cases against a mirrored shelf. An end-to-end `enact` against a live store and a real wiki remote is not run here.
The tree's own persona prompts are checked by the `persona-prompt-refs` rule of `spira-lint`, not here.
