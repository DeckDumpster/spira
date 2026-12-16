//! The builder's manual. Every verb `work` serves has one [`Entry`]; every refusal `work` can
//! give is an [`R`], and its text lives only in an entry. Code refuses by naming an `R`, so a
//! refusal with no entry does not compile, and `work prime` prints what the code says.

use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum R {
    UnknownVerb,
    ReservedFlag,
    NotBound,
    ForeignBead,
    ForFlag,
    TwoBodies,
    BodyRead,
    NoBinding,
    IdPrefix,
    SocketUnreachable,
    StoreNotRunning,
    SubmitNoTip,
    SubmitTipArg,
    StatuteUsage,
    StatuteStdin,
    StatuteConfig,
    StatuteConfigUnset,
    StatuteRegistry,
    StatuteReport,
    StatuteNoteNotRecorded,
    CratesGit,
    CargoFailed,
    CargoCut,
    CargoNotRun,
    CratesSelect,
    HelpUsage,
    HelpUnknown,
    LawUsage,
    LawNotFound,
    ReviewArgs,
    ReviewShow,
    ReviewGit,
    ReviewConfig,
    ReviewAgentUnset,
    ReviewTimedOut,
    ReviewFailed,
    ChecksUsage,
    ChecksGit,
    ChecksConfig,
    ChecksBuild,
    TestWorkspace,
    TestWorktree,
    TestGit,
    TestSelect,
    TestDeadline,
    TestRunner,
    TestWrapper,
    SubmitScratch,
    SubmitReads,
    SubmitBrief,
}

impl R {
    pub const ALL: &'static [R] = &[
        R::UnknownVerb,
        R::ReservedFlag,
        R::NotBound,
        R::ForeignBead,
        R::ForFlag,
        R::TwoBodies,
        R::BodyRead,
        R::NoBinding,
        R::IdPrefix,
        R::SocketUnreachable,
        R::StoreNotRunning,
        R::SubmitNoTip,
        R::SubmitTipArg,
        R::StatuteUsage,
        R::StatuteStdin,
        R::StatuteConfig,
        R::StatuteConfigUnset,
        R::StatuteRegistry,
        R::StatuteReport,
        R::StatuteNoteNotRecorded,
        R::CratesGit,
        R::CargoFailed,
        R::CargoCut,
        R::CargoNotRun,
        R::CratesSelect,
        R::HelpUsage,
        R::HelpUnknown,
        R::LawUsage,
        R::LawNotFound,
        R::ReviewArgs,
        R::ReviewShow,
        R::ReviewGit,
        R::ReviewConfig,
        R::ReviewAgentUnset,
        R::ReviewTimedOut,
        R::ReviewFailed,
        R::ChecksUsage,
        R::ChecksGit,
        R::ChecksConfig,
        R::ChecksBuild,
        R::TestWorkspace,
        R::TestWorktree,
        R::TestGit,
        R::TestSelect,
        R::TestDeadline,
        R::TestRunner,
        R::TestWrapper,
        R::SubmitScratch,
        R::SubmitReads,
        R::SubmitBrief,
    ];
}

pub struct Refusal {
    pub id: R,
    pub text: &'static str,
    pub fix: &'static str,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Read,
    Ask,
    Followups,
    Law,
    Verify,
    Review,
    Submit,
    Lane,
}

impl Group {
    pub const FLOW: &'static [Group] = &[
        Group::Read,
        Group::Ask,
        Group::Followups,
        Group::Law,
        Group::Verify,
        Group::Review,
        Group::Submit,
        Group::Lane,
    ];

    fn title(self) -> &'static str {
        match self {
            Group::Read => "1. Reading the work item",
            Group::Ask => "2. Asking, noting, and being blocked",
            Group::Followups => "3. Follow-ups and splits",
            Group::Law => "4. The law",
            Group::Verify => "5. Verifying",
            Group::Review => "6. Review",
            Group::Submit => "7. Submitting",
            Group::Lane => "8. Other verbs (reach depends on your persona)",
        }
    }

    fn note(self) -> &'static str {
        match self {
            Group::Verify => "Run suites only through testenv; `testenv --help` is its manual.",
            Group::Lane => "The broker refuses a verb your persona's allow row does not name; that refusal is its own text.",
            _ => "",
        }
    }
}

pub struct Entry {
    pub verb: &'static str,
    pub group: Group,
    pub does: &'static str,
    pub when: &'static str,
    pub args: &'static [&'static str],
    pub checks: &'static [&'static str],
    pub refusals: &'static [Refusal],
}

const fn lane(
    verb: &'static str,
    does: &'static str,
    when: &'static str,
    args: &'static [&'static str],
) -> Entry {
    Entry {
        verb,
        group: Group::Lane,
        does,
        when,
        args,
        checks: &["the broker's allow row for your persona names this verb"],
        refusals: &[],
    }
}

const CARGO_FAILED: Refusal = Refusal {
    id: R::CargoFailed,
    text: "cargo metadata failed with exit status {status}",
    fix: "fix the `Cargo.toml` cargo names in its stderr, printed in full below; if it names none, run `cargo metadata --format-version 1 --no-deps` by hand",
};

const CARGO_CUT: Refusal = Refusal {
    id: R::CargoCut,
    text: "cargo metadata was cut at its deadline of {secs} seconds (exit status 124)",
    fix: "cargo did not answer within the bound; run `cargo metadata --format-version 1 --no-deps` by hand to see what it is waiting on (what it had written to stderr is printed below)",
};

const CARGO_NOT_RUN: Refusal = Refusal {
    id: R::CargoNotRun,
    text: "cargo is not runnable: {err}",
    fix: "put a runnable `cargo` on PATH",
};

pub const GENERAL: Entry = Entry {
    verb: "(any verb)",
    group: Group::Read,
    does: "Rules every verb shares.",
    when: "Always.",
    args: &[],
    checks: &[
        "the verb is one `work` serves",
        "`--help` or `-h` anywhere in the arguments prints the verb's entry and does nothing else",
        "no argument is `--actor` or `--stdin`: the client sends those itself",
        "a bound verb runs only inside a bead's environment and names no bead but the bound one",
        "at most one body (`--body-file`, `--reason-file`, `--why`, or a lone `-`) per request",
        "the socket answers; a verb that cannot reach it exits 2 (\"cannot tell\"), which is safe to retry",
    ],
    refusals: &[
        Refusal { id: R::UnknownVerb, text: "unknown verb {verb:?} (want {want})", fix: "use one of the verbs listed; `work prime` shows them all" },
        Refusal { id: R::ReservedFlag, text: "{flag} is the client's to send, never the caller's", fix: "drop {flag}; the client supplies your persona and the request body itself" },
        Refusal { id: R::NotBound, text: "this environment is not bound to a bead (SPIRA_WORK_BEAD_ID), and {verb} acts on the bound bead", fix: "run it from a bead's own session, or use a verb that names its target" },
        Refusal { id: R::ForeignBead, text: "{foreign} is not the bound bead ({bound})", fix: "name only your own bead; `superseded-by`, `stack-on` and the `--follow-on`/`--escalation` values of submit and done are the only places another bead belongs" },
        Refusal { id: R::TwoBodies, text: "more than one body in one request{detail}", fix: "put one body on stdin or in one file; fold the rest into it" },
        Refusal { id: R::BodyRead, text: "{err}", fix: "check the path you passed to the body flag, or pipe the text on stdin" },
        Refusal { id: R::NoBinding, text: "cannot tell: SPIRA_WORK_BEAD_ID is not set — this environment is not bound to a bead", fix: "run inside the bead's session; exit 2 means nothing was done and a retry is safe" },
        Refusal { id: R::IdPrefix, text: "cannot tell: spira.id_prefix, the prefix of this installation's bead ids, cannot be used: {err}", fix: "nothing was done; report it in a note or to the operator, and retry once spira.id_prefix is set" },
        Refusal { id: R::SocketUnreachable, text: "cannot tell: {err}", fix: "nothing was recorded; retry. If it persists, leave a note with the evidence and exit non-zero" },
        Refusal { id: R::StoreNotRunning, text: "store not running: nothing was sent; waited {secs}s", fix: "nothing was recorded; run the same verb again" },
    ],
};

pub static ENTRIES: &[Entry] = &[
    Entry {
        verb: "show",
        group: Group::Read,
        does: "Prints your bead: description, labels, notes, children, and the last round or gate red it was ejected for.",
        when: "First, and again after any amendment or reopen.",
        args: &[],
        checks: &["the bead is the bound one"],
        refusals: &[],
    },
    Entry {
        verb: "logs",
        group: Group::Read,
        does: "Lists the kept full output of every step that judged your bead after a submit, or prints one file of it.",
        when: "Your bead was sent back and the brief's digest is not enough: the gate, a round or sift kept the whole output.",
        args: &["[<entry> <file>]   (no argument lists the entries and their files)"],
        checks: &["the entry is one your own bead's `send-back-logs` facts name", "an entry is kept SPIRA_SENDBACK_KEEP_DAYS days"],
        refusals: &[],
    },
    lane("read", "Prints another bead.", "You need a bead your own names (a dependency, a parent).", &["<bead-id>"]),
    lane("list", "Lists beads matching a filter.", "You need to find work by state or label.", &["filter flags as the persona allows"]),
    lane("search", "Searches beads by text.", "You are looking for a bead whose id you do not have.", &["<text>"]),
    Entry {
        verb: "note",
        group: Group::Ask,
        does: "Leaves a plain note on your bead. No lifecycle effect.",
        when: "You want evidence or a decision recorded where the next reader will see it.",
        args: &["<text> | -   (text on stdin)"],
        checks: &["the bead is the bound one"],
        refusals: &[],
    },
    Entry {
        verb: "cite-check",
        group: Group::Ask,
        does: "Judges a commit message on stdin: refuses one citing a bead id the store does not hold.",
        when: "The commit-msg hook runs it; run it by hand to try a message before you commit.",
        args: &["-   (the message on stdin)"],
        checks: &["the citation rule is the one `work submit` and the gate apply"],
        refusals: &[],
    },
    Entry {
        verb: "verdict",
        group: Group::Ask,
        does: "The steward's: on a built change, `show` prints the item, the brief and the diff, the verdict is fits or departs and binds the tip, departs is noted and recorded on the item, and neither moves its state. `show` prints the item whole and fits one recorded answer: a long diff is shortened, then a long brief, each saying where to read the rest. `show` on an upkeep pass prints what the landing left to judge, which takes no verdict; where it names Surfaces to correct, `surfaces` lands the corrected brief with no ask. No Skuld draft takes a verdict.",
        when: "Steward persona only, once for each submitted tip.",
        args: &["show", "surfaces --body-file <file>   (an upkeep pass's corrected brief)", "\"<item title>\" fits|departs [-]   (departs reads its text on stdin, or from --body-file)", "[--quote \"<the diff's words>\"]   (departs)", "[--adds-mechanism yes|no] [--existing <name|nothing>] [--unused-because \"<why>\"]   (the home repository)"],
        checks: &[
            "each citation resolves: brief: \"<a whole line of the brief>\" (one to a line), path: `<path at the landing ref>`, mechanism: `<a name steward machinery prints>`",
            "departs cites a brief line and quotes the diff's words",
            "a built tip takes one verdict",
            "a change to a screen needs a `steward look` capture of a sibling at the tip",
        ],
        refusals: &[],
    },
    Entry {
        verb: "source-verdict",
        group: Group::Ask,
        does: "`show <request>`, for anyone, with or without a bound bead: every verdict recorded on the request, with the drafts it judged and each row of its ledger. The rest is the source-check persona's: `show` prints the request's source resolved, its own body as the brief under review, each draft and amendment to judge with its digest, and the repository and its landing ref, in numbered parts that each name the next when it is too large for one answer, the last ending `# End of packet`; otherwise records one verdict, `match` or `gaps <n>`, on the request with the ledger on stdin.",
        when: "`show <request>` to read what the check recorded; otherwise source-check persona only, once for the pass's request.",
        args: &["show <request>", "show", "show --part <k> --packet <name>   (the call an earlier part named)", "match | gaps <n>   (the ledger on stdin or from --body-file <file>: requirement:, adds:, identity:, premise:, observation:, acceptance:, default:, artifact:, start: and finding: rows, one a line)"],
        checks: &[
            "a match is refused over a missing, weakened or contradicted requirement, a false premise, a failed acceptance step, an unnamed artifact, another starting point or a finding; gaps <n> is refused unless n is the count of those",
            "a verdict on an issue-sourced request holds an `artifact:` row for each artifact the packet lists and does not say another draft names",
            "a delivered requirement quotes a line of a draft judged, and a premise marked true names a path at the landing ref",
            "a request that names no source, or one that does not resolve, is never a match",
            "a draft or amendment takes one verdict over its title and digest",
            "a request that owes no verdict is moot: `show` says so in one line, and a verdict is refused; both name the exit",
        ],
        refusals: &[],
    },
    Entry {
        verb: "issue-match",
        group: Group::Ask,
        does: "`show` fetches the images the item is to match, with what the issue says of each, and prints the rule, the render command and each linked source page with its own; otherwise records the pass's one verdict for the tip it was filed for. `none` lets that tip land, `differences <n>` returns the item to REWORK with the list, `unreachable` returns it naming the states the built page gives no way to check, `cannot-check` keeps it unlanded and tells the Concierge.",
        when: "Issue-match persona only, for the item its pass names.",
        args: &[
            "show",
            "none   (stdin: `<image> | <render path>`, one line for every image; an image is its URL or `image <k>`)",
            "differences <n>   (stdin: `<image> | <render path> | <what differs>`, one line each)",
            "where the issue links source, each image also has, never counted in <n>: `<image> | <render path> | source-render <path>`, `| no-source: <why>` or `| host-drawn <source render path>: <what differs>`",
            "an Apple system face, under `none` or `differences`: `<image> | <render path> | apple-face <face>: <what differs>`, never counted in <n>",
            "unreachable   (stdin: `<image> | <the state it shows> | no-path: <what is missing>` or `| no-content: <what is missing>`, one line each)",
            "cannot-check   (stdin: `<image or source page> | <why> | grant: <what to grant>`, one line each)",
        ],
        checks: &[
            "a render is a `steward render` of this item at this tip",
            "a `none` renders every image; `differences <n>` has exactly n unmarked rows",
            "a marked row names an Apple system face the match rule lists; a verdict with no unmarked row lets the tip land",
            "where the issue links source, a verdict follows `show`; a `source-render` or `host-drawn` row cites a source render of a listed page taken against that image at the viewport of the tip render on that row, and every image has one or says `no-source`",
            "the item still waits at the tip the pass names",
        ],
        refusals: &[],
    },
    lane("ask", "Posts a question to the operator's mailbox, or the Concierge's.", "A question outside your bead needs an answer; always give a default. One the Concierge can act on goes `--to concierge`; a class is for a decision that is the operator's.", &["--subject <q>", "--kind question", "--default <what you would do>", "[--to operator|concierge]   (default operator; a source-check pass defaults to concierge and is refused operator)", "--class <permissions|policy|destructive|design>   (operator only; refused with --to concierge)", "--body-file -   (the body on stdin; an operator question or decision needs filled ## Question, ## Default, ## Class basis and ## What was read, the last naming the approved designs, operator rulings and statutes you read and why none answers it)"]),
    Entry {
        verb: "blocked",
        group: Group::Ask,
        does: "Holds your bead and files the ask in one step.",
        when: "You cannot finish without an answer. A question the Concierge can act on (a dispatch, a hold, a submit, a credential it holds) goes `--to concierge`; otherwise only the operator can answer.",
        args: &["\"<the question>\"   (the human topic; never start it with a bead id: the bound bead is attached automatically)", "--default \"<what you would do by default>\"", "--class <permissions|policy|destructive|design>   (operator only)", "--class-basis \"<why it is that class>\"   (operator only)", "--read \"<what was read and why it does not answer>\"   (operator only: the approved designs, operator rulings and statutes you read)", "[--to concierge]   (takes no --class, --class-basis or --read; a source-check pass must give it)"],
        checks: &["the bead is the bound one", "a default is given", "a question for the operator has a class, a class basis and what was read; one for the Concierge has none of them"],
        refusals: &[],
    },
    Entry {
        verb: "ack",
        group: Group::Ask,
        does: "Records your answer to a live amendment of the bead.",
        when: "`work show` lists an amendment awaiting your answer.",
        args: &["<amendment-id>", "--accept | --decline (with a reason)"],
        checks: &["the amendment belongs to your bead"],
        refusals: &[],
    },
    Entry {
        verb: "file-followup",
        group: Group::Followups,
        does: "Files a bead for work that cannot ride your branch, parented to your bead, at P3.",
        when: "The work is in another subsystem, needs its own round or design, or is a defect whose fix is not small. A small fix-up (in the crates or files your bead already touches, or their tests and fixtures; no round or design of its own; your acceptance unchanged) is not filed: do it now, in its own commit that says what it is, and name it in your note before submit (a mender: in its outcome diagnosis). A second, unrelated defect still gets its own bead (`law-a-second-defect-gets-its-own-bead`); a small fix-up in the same area does not. A builder child needs a body with a `## Build` section naming the artifact and where.",
        args: &["\"<title>\"", "--repo <name>   (required: where the child's work lives)", "--body-file -   (body on stdin)", "--priority <0..4>   (default P3)", "--blocks \"<the work it blocks, naming its bead id>\"", "--defect \"<what is broken for a user now>\"", "[--issue github:<owner>/<repo>#<n>]   (the GitHub issue the follow-up is for; without it a follow-up carries none)", "[--no-issue]"],
        checks: &["the parent is your bead", "the child never carries your `branch:` label", "with no statement it files at P3; with --blocks or --defect and no --priority it files at P2", "--priority 0, 1 or 2 without --blocks or --defect is refused and nothing is filed", "--blocks must name a bead id", "the statement is noted on the new bead and shown to its Skuld review"],
        refusals: &[Refusal { id: R::ForFlag, text: "--for is the client's to send (it files as your own persona)", fix: "drop --for" }],
    },
    Entry {
        verb: "open-items",
        group: Group::Followups,
        does: "Lists one repository's READY and REWORK items, or with `--in-flight` also its WORKING, SUBMITTED and CERTIFIED ones: id, state, priority, title, the text under each `## Outcome` heading (null with none); an in-flight item also carries the paths its branch has changed against the landing ref (capped, with a total), or why they could not be read (changed is null with no branch label).",
        when: "Before you draft or file work, to see what is already waiting.",
        args: &["--repo <name>   (required)", "[--exclude <id,…>]", "[--in-flight]", "[--json]"],
        checks: &["the broker's allow row for your persona names this verb"],
        refusals: &[],
    },
    Entry {
        verb: "split",
        group: Group::Followups,
        does: "Files a bead for a piece of your own bead's scope: a child of it, or with `--prerequisite` a bead beside it that yours waits on.",
        when: "Part of this bead's scope is better landed on its own. Use `--prerequisite` when the piece must land before your bead can.",
        args: &["\"<title>\"", "--repo <name>   (required)", "--body-file -", "--prerequisite   (this piece lands first; your bead waits on it)", "[--issue github:<owner>/<repo>#<n>]   (the piece carries its split bead's GitHub issue; a different one is refused)", "[--no-issue]   (refused when your bead carries a GitHub issue)"],
        checks: &["without `--prerequisite` the parent is your bead; with it the new bead has no parent and yours waits on it", "the new bead never carries your `branch:` label", "`--prerequisite` is refused with `--after-landing`, and for a filer whose lane carries the incident label", "in a lane that requires Skuld, the new bead waits on its Skuld review"],
        refusals: &[],
    },
    Entry {
        verb: "statute-check",
        group: Group::Law,
        does: "Checks a plan against the statutes before a governed decision and records the plan and the slugs on the bead.",
        when: "Before you add a program, service, daemon or unit; a language or file type; a dependency; or a protocol. A plan that adds none records nothing.",
        args: &["\"<one-paragraph plan>\" | -   (plan on stdin)"],
        checks: &["the registry and the statute mirror are configured and readable", "every statute returned has its full text", "the note is recorded before the text is printed"],
        refusals: &[
            Refusal { id: R::StatuteUsage, text: "usage: work statute-check \"<one-paragraph plan>\" | work statute-check - < plan", fix: "pass exactly one argument: the plan, or `-` with the plan on stdin" },
            Refusal { id: R::StatuteStdin, text: "reading stdin: {err}", fix: "pass the plan as an argument instead" },
            Refusal { id: R::StatuteConfig, text: "refusing: {err}", fix: "the statute settings are missing from your environment; report it in a note and exit non-zero" },
            Refusal { id: R::StatuteConfigUnset, text: "refusing: SPIRA_STATUTE_GUARDS and SPIRA_STATUTE_DIR must both be set; an unconfigured check is not a pass", fix: "do not proceed as if checked; report the missing settings in a note and exit non-zero" },
            Refusal { id: R::StatuteRegistry, text: "refusing: cannot read the statute registry {path}: {err}", fix: "the check cannot run; report it in a note and exit non-zero rather than proceeding unchecked" },
            Refusal { id: R::StatuteReport, text: "refusing: {err}", fix: "a returned statute has no text in the mirror; report it in a note, the check is incomplete" },
            Refusal { id: R::StatuteNoteNotRecorded, text: "the note was not recorded on the bead (exit {code}): {err}", fix: "retry; an unrecorded check does not count" },
        ],
    },
    Entry {
        verb: "law",
        group: Group::Law,
        does: "Prints the statute code from the book in the brain checkout (`SPIRA_LAW_BOOK` within `SPIRA_WIKI`): the table of contents, one part, one numbered section, or one statute by slug. A superseded number, or a merged or retired slug, follows its pointers one printed line per hop to the statute in force.",
        when: "Before a choice the statutes govern, to read the rule itself rather than a summary of it.",
        args: &["[<part> | <part>.<n> | §<part>.<n> | <slug>]   (default: the table of contents; <n> may be a superseded number)"],
        checks: &["it reads the book directory the configuration names; no store, no socket"],
        refusals: &[
            Refusal { id: R::LawUsage, text: "usage: work law [<part> | <part>.<n> | §<part>.<n> | <slug>]", fix: "pass at most one argument" },
            Refusal { id: R::LawNotFound, text: "{err}", fix: "pick a part, section or slug from the table of contents printed with it" },
        ],
    },
    Entry {
        verb: "crates",
        group: Group::Verify,
        does: "Prints the `-p` words for your diff: touched crates plus their direct dependents.",
        when: "Before `cargo build`/`check`, or to see what `work test` selects when you name no `-p`. Run tests with `work test`. Empty output means nothing buildable changed. Never use `--workspace`.",
        args: &["[<base>]   (default local/main)"],
        checks: &["run it inside your worktree, where git and cargo can see the diff"],
        refusals: &[
            Refusal { id: R::CratesGit, text: "git diff {base}...HEAD failed", fix: "check the base ref exists (`local/main` by default) and that you are in your worktree" },
            CARGO_FAILED,
            CARGO_CUT,
            CARGO_NOT_RUN,
            Refusal { id: R::CratesSelect, text: "{err}", fix: "the diff could not be mapped to crates; test the crate you edited by name with `work test -p <crate>`" },
        ],
    },
    Entry {
        verb: "test",
        group: Group::Verify,
        does: "Runs Rust tests under the test sandbox (`tools/test-sandbox/runner --around cargo nextest run`), printing each command before it runs. It compiles as the gate does, with `--features integration`, and first builds every binary the selected crates declare in `[package.metadata.spira] test-bins`, into the same `debug` directory the tests read. With no `-p`, it tests the crates `work crates` prints.",
        when: "To run Rust tests; bare `cargo test` is refused. With no target flag it runs `--lib --bins`, the gate's unit tier; to run the `tests/` targets pass `--features integration` or a target flag such as `--test <name>`.",
        args: &["[-p <crate>]… [cargo test args] [-- <libtest args>]   (every argument reaches `cargo nextest run` unchanged, except `-h`/`--help`, which anywhere prints this entry; for libtest's own help run the test binary cargo names)"],
        checks: &[
            "run it inside your worktree",
            "the build step runs whenever a selected crate declares test-bins, in the gate's words; a caller's own `--features integration` spelling is kept",
            "a failed build exits with its code and runs no tests; otherwise the exit code is nextest's",
            "a compile (the test-bins build, or the test compile up to nextest's `Starting` line) still running at `SPIRA_TESTENV_BUILD_HANG_SECS` seconds is ended with its process tree, named with the seconds and the key, and exits 124 with no test run; a missing or zero key is refused before any cargo command",
            "in a session with a wall-clock cap, the cap's clock stands still while a compile step runs",
            "in a mender's session, a whole-crate run (`-p <crate> --features integration`, no target or filter, committed tree) holds the mending row's deadline off for its tests as well and is recorded on the row when green; any other run holds it off only while a compile step runs",
            "a test that runs past the gate's per-test deadline for its kind (the unit keys for `--lib`/`--bins`, the integration keys for `tests/` targets, `SPIRA_*_TEST_DEADLINE_*`) is ended with its process tree, named with the seconds, and the run exits non-zero; a missing or zero key is refused",
            "tests run under nextest, as the gate runs them: doctests are not run, and `--doc` is nextest's to refuse",
            "with no `-p` and a diff that touches no crate, it says so and exits 0",
        ],
        refusals: &[
            Refusal { id: R::TestWorkspace, text: "{flag} is refused", fix: "name the crates with `-p`, or name none to test your diff's crates" },
            Refusal { id: R::TestWorktree, text: "not inside a git worktree", fix: "run it from inside your worktree" },
            Refusal { id: R::TestGit, text: "git diff {base}...HEAD failed", fix: "check `local/main` exists, or name the crates with `-p`" },
            CARGO_FAILED,
            CARGO_CUT,
            CARGO_NOT_RUN,
            Refusal { id: R::TestSelect, text: "{err}", fix: "if the diff could not be mapped to crates, name the crate with `-p <crate>`; otherwise fix the `Cargo.toml` it names" },
            Refusal { id: R::TestDeadline, text: "{err}", fix: "set the named key to a positive number (see spira/conf.d)" },
            Refusal { id: R::TestRunner, text: "cannot run the test sandbox runner: {err}", fix: "run it from a worktree that holds `tools/test-sandbox/runner`" },
            Refusal { id: R::TestWrapper, text: "this branch is older than the released `work` can test: its test wrapper does not take `{words}`", fix: "run `git merge {base}`, then `work test` again" },
        ],
    },
    Entry {
        verb: "checks",
        group: Group::Verify,
        does: "Runs each `[[check]]` row the repository declares in `.spira/checks.toml`, each bounded by its budget, and prints `-- <name>: ok` or `FAIL` per row. A row with `build = \"<package>\"` runs the binary built from this worktree; every other program resolves from the release `bin/`, except in a tree whose flake names `devShells`: there every row runs with that dev shell's environment, its PATH alone, and a tool the shell lacks fails the row. A program that resolves in no release dir fails the row and names the program, before anything runs. `{affected}` in a row becomes `-p` for each crate the diff against `local/main` touches plus its dependents (the round's unit-tier selection), or `--workspace` when a workspace-wide input changed; a row naming it is skipped when the diff affects no crate. `{branch}` becomes the current branch. A row whose `run` has the word `--fix` applies changes: such rows run first, and what each changed is committed to the bound item's own branch, those paths alone, under a subject naming the item, whether the row then passed or failed; every later row, and the recorded pass, is for that tip. Such a row fails without running while a tracked file holds uncommitted changes, and fails if its changes cannot be committed (outside the item's branch, or a hook refused); a row cut at its budget commits nothing. A row that declares `deferred_to = \"<stage>\"` and is cut at its budget prints `deferred to the <stage>` instead of failing, and no pass is recorded; a `gate` row's FAIL line names `work submit --unit-red-on-base <bead-id>`. Every `fence-<name>` row is deferred to the `round`, which runs each fence again under the fence's own limit. A non-cargo row cut at its budget has its whole process tree killed at that moment, descendants in their own process group included. A pass is recorded for the tip, so `work submit` on that clean tip does not run the checks again. It also runs one `fence-<name>` row per fence of the tree's `gate.steps`, the list the round runs before its suites, so a fence added there is checked here with no edit.",
        when: "Before you submit, to run the checks the repository itself asks of a finished change. `--list` prints the rows without running them.",
        args: &["[--list]"],
        checks: &["run it inside your worktree", "exits non-zero when any row fails, naming each failed row"],
        refusals: &[
            Refusal { id: R::ChecksUsage, text: "usage: work checks [--list]", fix: "pass no argument, or `--list`" },
            Refusal { id: R::ChecksGit, text: "not inside a git worktree", fix: "run it from inside your worktree" },
            Refusal { id: R::ChecksConfig, text: "refusing: .spira/checks.toml is unreadable: {err}", fix: "fix the file's TOML; a repository with no checks omits the file" },
            Refusal { id: R::ChecksBuild, text: "-- <name>: FAIL (cannot build {pkg} from this worktree: {err})", fix: "fix the build; `cargo build -p <pkg>` reproduces it" },
        ],
    },
    Entry {
        verb: "review",
        group: Group::Review,
        does: "Launches one read-only reviewer session over your bead's text, the plan it is part of with your notes, and your branch's diff, and prints its findings, one `- file:line — what to change` per line. It changes nothing.",
        when: "Before you submit. Answer each finding in your submission.",
        args: &["[--timeout SECONDS]   (default 600)", "[--base REF]   (default local/main)"],
        checks: &["the bead's text is read through `work show`", "an item that is part of a plan is reviewed with that plan and the item's notes", "the reviewer runs with your persona's configured model", "a reviewer that outlives the timeout is stopped; exit 124", "a review that cannot run exits 3"],
        refusals: &[
            Refusal { id: R::ReviewArgs, text: "{err}", fix: "`work review [--timeout SECONDS] [--base REF]`; the timeout is a whole number of seconds, at least 1" },
            Refusal { id: R::ReviewShow, text: "work show refused (exit {code}): {err}", fix: "run it from your bead's own session; `work show` must answer first" },
            Refusal { id: R::ReviewGit, text: "git diff {base}...HEAD failed", fix: "check the base ref exists (`local/main` by default) and that you are in your worktree" },
            Refusal { id: R::ReviewConfig, text: "refusing: {err}", fix: "the reviewer's settings are missing from your environment; report it in a note and submit without a review" },
            Refusal { id: R::ReviewAgentUnset, text: "refusing: SPIRA_AGENT is not set", fix: "the reviewer cannot be launched; report it in a note and submit without a review" },
            Refusal { id: R::ReviewTimedOut, text: "timed out after {secs}s; the reviewer was stopped and no findings were returned", fix: "retry with a longer `--timeout`, or submit and say no review was returned" },
            Refusal { id: R::ReviewFailed, text: "{err}", fix: "the reviewer session failed; retry once, then submit and say no review was returned" },
        ],
    },
    Entry {
        verb: "submit",
        group: Group::Submit,
        does: "Moves your bead to SUBMITTED; the landing pass certifies and lands it.",
        when: "The work is committed on your branch, its commit subject names your bead. A branch that conflicts with the landing ref is refused at submit: rebase or merge onto it, resolve, re-run your tests, and submit again. Do not run the full gate first.",
        args: &["--met \"<measured value and where>\" | --contradicted \"<evidence>\" | --short \"<value>\" with --follow-on <id> or --escalation <id>   (only when the description carries a `Target:` line)", "[--unit-red-on-base <bead-id>]   (a filed bead recording that the failing unit-tests row is red on the base too)", "[--refutes <test-id>:<question> -]   (your refutation of a test code reviewer's send-back, its text on stdin; at the tip you were returned at, after the gate passed it, the gate judge rules on it and no gate or review runs again; at a new tip the judge rules beside the gate run)"],
        checks: &[
            "the tip is read from your branch, never taken from you",
            "a tip the gate turned red for is refused, a refutation or none: only a send-back of the test code reviewer on a tip the gate passed is answered at the same tip",
            "a tip whose merge onto the landing ref has a content conflict is refused, naming the conflicting paths and the bead ids landed on them since your branch forked (a remote landing ref is fetched first; a failed fetch is refused as cannot-tell); a tip that is only behind is submitted",
            "a submitted tip is compared with every other waiting item of its repository; the answer names those it conflicts with or contains, as advice — this never refuses",
            "in a repository other than the home repo, a branch whose diff against its landing ref changes flake.nix, flake.lock, .spira/checks.toml, .spira/testenv.toml or .spira/deploy.toml, and leaves the environment, submit-checks, test-tiers or deploy clause of `repo-contract check` not met on its tip, is refused, naming the clause line",
            "a branch whose diff against its landing ref adds a path under `.runtime/session-tmp-*` is refused, naming the paths",
            "a branch whose diff against its landing ref changes `.spira/product.md`, creating or deleting it included, is refused: the steward updates Surfaces after the change lands, and every other section changes only by `steward rule`, on a recorded answer of the operator's",
            "in the home repo, a branch that deletes a round-image recipe or tag input file, or a fixture key the active release's config registry still requires, is refused, naming it",
            "a bead with a `Target:` line is submitted with a verdict; a submission without one is refused by the broker",
            "a --short verdict names a follow-on or escalation you filed",
            "your rune's `RUNE_WORKING_EXITS` names SUBMITTED; a rune without it is refused, and the refusal names the next step",
        ],
        refusals: &[
            Refusal { id: R::SubmitNoTip, text: "no tip could be read from the worktree", fix: "run it from your worktree after committing; your branch is spira/<bead>" },
            Refusal { id: R::SubmitScratch, text: "{err}", fix: "`git rm -r --cached .runtime`, commit, and run `work submit` again" },
            Refusal { id: R::SubmitBrief, text: "refused: {err}", fix: "drop the change to `.spira/product.md` from the branch and submit: the steward updates Surfaces after the change lands. A change to any other section is put to the operator as a ruling, which `steward rule <repo> --ask <ask-id> --brief-file <path>` lands" },
            Refusal { id: R::SubmitReads, text: "refused: {err}", fix: "land the change that stops the active release reading it first; submit the removal once a release carrying that change is in effect (`rule.sh show a-removal-the-round-machinery-reads-lands-in-two-steps`)" },
            Refusal { id: R::SubmitTipArg, text: "{flag} is read from the worktree, never taken from the caller", fix: "drop {flag}; commit and run `work submit` bare" },
        ],
    },
    Entry {
        verb: "done",
        group: Group::Submit,
        does: "Closes a bead whose deliverable is not code on this branch (child beads, a document, mail).",
        when: "You produced something other than a commit.",
        args: &["--delivers \"<what you produced, or where it lives>\"", "verdict flags as for submit", "[--no-verdict \"<why>\"]   (a steward pass that can give no verdict; the why is noted on the item)"],
        checks: &[
            "the bead is the bound one",
            "a bead with a `Target:` line carries a verdict",
            "a steward pass on a built change has its verdict, or --no-verdict says why it can give none",
            "your rune's `RUNE_WORKING_EXITS` names DONE; a rune without it is refused and asks with `work blocked` that the bead be closed",
        ],
        refusals: &[],
    },
    Entry {
        verb: "superseded-by",
        group: Group::Submit,
        does: "Requests that your bead be retired because another bead already landed its work. Holds it; does not close it.",
        when: "You verified the successor's commit is on local/main (`git log local/main | grep <id>`).",
        args: &["<successor-id>"],
        checks: &["the successor is the only other bead you may name"],
        refusals: &[],
    },
    Entry {
        verb: "stack-on",
        group: Group::Submit,
        does: "Continues your work on top of another unlanded item of the same repository whose tip is fixed: merges its current tip into your own branch and records the stack on your row, so the two land together in one round or the sibling first. If the sibling is later sent back, your item follows it: a submit whose branch still holds the withdrawn tip is refused naming `base_withdrawn` (one rebased off it submits without that prerequisite), and a submitted one goes to REWORK.",
        when: "The overlap notice named a sibling that has submitted and your change builds on it, or a sibling you stacked on resubmitted at a new tip (run it again to follow the new tip). Never for an item still being built.",
        args: &["<sibling-id>"],
        checks: &[
            "the sibling is in your repository and is SUBMITTED, CERTIFIED or IN_DELIVERY, at a tip not known red",
            "the stack would not pass `SPIRA_STACK_MAX_DEPTH`",
            "the sibling's tip merges into your branch (a merge that conflicts is aborted and nothing is recorded)",
            "the sibling's tip is still its current tip when the stack is recorded",
            "your persona is the builder's",
        ],
        refusals: &[],
    },
    lane("note-on", "Leaves a note on another bead.", "A lane persona annotates work it does not own.", &["<bead-id>", "<text>"]),
    lane("label-add", "Adds a label to a bead.", "A lane persona classifies work.", &["<bead-id>", "<label>"]),
    lane("label-remove", "Removes a label from a bead.", "A lane persona reclassifies work.", &["<bead-id>", "<label>"]),
    lane("dep-add", "Adds a dependency between beads.", "A lane persona records a real blocking edge.", &["<bead-id>", "<depends-on-id>"]),
    lane("relate", "Relates two beads without blocking.", "A lane persona links related work.", &["<bead-id>", "<other-id>"]),
    lane("reopen", "Reopens a bead.", "A lane persona returns work to the queue.", &["<bead-id>"]),
    lane("close-other", "Closes another bead with a reason.", "A lane persona retires work.", &["<bead-id>", "<reason>"]),
    lane("file", "Files a bead outside any parent.", "A lane persona with a remit to file.", &["<title> --for <persona> --repo <name> --body-file -   (work; a skuld request adds --issue github:<owner>/<repo>#<n> or --no-issue)", "<title> --kind <kind> --body-file -   (a record)"]),
    lane("groom", "Runs the groomer.", "Grooming persona only.", &["<sub>"]),
    lane("incident", "Runs the incident tool.", "Czar persona only.", &["<sub>"]),
    lane("sop", "Reads or writes standing procedures.", "No persona is allowed it.", &["<sub>"]),
    lane("census", "Runs the census.", "Mimir persona only.", &[]),
    lane("pass-done", "Says this session's pass finished, retained on `persona/<rune>/pass` with the time and the session.", "A groomer or Mimir pass is over, whatever its outcome.", &[]),
    lane("queue", "Runs queue steps.", "Queue persona only.", &["<sub>"]),
    lane("landing-pass", "Runs the landing pass.", "Landing persona only.", &["<sub>"]),
    lane("strand", "Runs the stranded-work tool.", "Czar and groomer personas only.", &["<sub>"]),
    lane("fence", "Runs the fence tool.", "Czar persona only.", &["<sub>"]),
    lane("hel", "Runs the hel tool.", "Czar persona only.", &["<sub>"]),
    lane("mender", "Runs the mender tool.", "Mender persona only.", &["move <spec> <bead> <commit>", "diagnose|outcome <path> ... (text on stdin)", "death <log|pressure|gates|sccache|verdict> <case> ... (verdict: diagnosis on stdin)", "hold <read|verdict> <case> ... (verdict: diagnosis on stdin)"]),
    Entry {
        verb: "prime",
        group: Group::Read,
        does: "Prints this whole manual, generated from the code.",
        when: "Before you begin.",
        args: &[],
        checks: &[],
        refusals: &[],
    },
    Entry {
        verb: "help",
        group: Group::Read,
        does: "Prints one verb's entry: what it does, its arguments, what it checks, and each refusal with its fix.",
        when: "A verb refused you, or you are about to use one for the first time.",
        args: &["<verb>"],
        checks: &["the verb is one `work` serves"],
        refusals: &[
            Refusal { id: R::HelpUsage, text: "usage: work help <verb>", fix: "name one verb; `work prime` lists them all" },
            Refusal { id: R::HelpUnknown, text: "no verb {verb:?}", fix: "run `work prime` for the verbs" },
        ],
    },
];

pub fn entry(verb: &str) -> Option<&'static Entry> {
    ENTRIES.iter().find(|e| e.verb == verb)
}

fn find(id: R) -> Option<(&'static Entry, &'static Refusal)> {
    std::iter::once(&GENERAL)
        .chain(ENTRIES.iter())
        .find_map(|e| e.refusals.iter().find(|r| r.id == id).map(|r| (e, r)))
}

fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut s = template.to_string();
    for (k, v) in vars {
        s = s
            .replace(&format!("{{{k}}}"), v)
            .replace(&format!("{{{k}:?}}"), &format!("{v:?}"));
    }
    s
}

/// The refusal as the verb prints it: its text and its fix, from the entry that documents it.
pub fn refusal(id: R, verb: &str, vars: &[(&str, &str)]) -> String {
    let (_, r) = find(id).expect("every R has a refusal row (tested)");
    let mut all = vars.to_vec();
    if !vars.iter().any(|(k, _)| *k == "verb") {
        all.push(("verb", verb));
    }
    let text = fill(r.text, &all);
    let fix = fill(r.fix, &all);
    if verb.is_empty() {
        format!("work: {text} — {fix}")
    } else if text.starts_with("cannot tell") {
        format!("{text} — {fix}")
    } else {
        format!("work {verb}: {text} — {fix}")
    }
}

pub fn render_entry(e: &Entry) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "### work {}", e.verb);
    let _ = writeln!(s, "{}", e.does);
    let _ = writeln!(s, "Use when: {}", e.when);
    if !e.args.is_empty() {
        let _ = writeln!(s, "Arguments:");
        for a in e.args {
            let _ = writeln!(s, "  {a}");
        }
    }
    if !e.checks.is_empty() {
        let _ = writeln!(s, "Checks:");
        for c in e.checks {
            let _ = writeln!(s, "  - {c}");
        }
    }
    if !e.refusals.is_empty() {
        let _ = writeln!(s, "Refusals:");
        for r in e.refusals {
            let _ = writeln!(s, "  - {}\n    Fix: {}", r.text, r.fix);
        }
    }
    s
}

pub fn help(verb: &str) -> Result<String, String> {
    let e = entry(verb).or(if verb == "(any verb)" {
        Some(&GENERAL)
    } else {
        None
    });
    e.map(render_entry)
        .ok_or_else(|| refusal(R::HelpUnknown, "help", &[("verb", verb)]))
}

/// The verb's entry when its arguments ask for help; the client prints it and does nothing else.
pub fn help_requested(verb: &str, args: &[String]) -> Option<String> {
    let served = crate::verbs().any(|v| v == verb);
    if !served || !args.iter().any(|a| a == "--help" || a == "-h") {
        return None;
    }
    entry(verb).map(render_entry)
}

pub fn prime() -> String {
    let mut s = String::from("# work — the builder's manual\n\nEvery verb below is run as `work <verb>`. Generated from the verb definitions; it cannot drift from them.\n\n");
    for g in Group::FLOW {
        let _ = writeln!(s, "## {}", g.title());
        if !g.note().is_empty() {
            let _ = writeln!(s, "{}\n", g.note());
        }
        let mut any = false;
        for e in ENTRIES.iter().filter(|e| e.group == *g) {
            any = true;
            s.push_str(&render_entry(e));
            s.push('\n');
        }
        if !any {
            s.push_str("(no verbs yet)\n\n");
        }
    }
    let _ = writeln!(s, "## Rules every verb shares");
    s.push_str(&render_entry(&GENERAL));
    s
}
