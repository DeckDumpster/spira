//! The brief (README.md "How it works", **Brief**): the runes template, the operator's overlays, the
//! session-specific blocks and the split into system.md / task.md.
//!
//! Pure: every input is in the arguments. Nothing here claims, selects or reads the store —
//! claim selection lives in claim.rs and never touches this module (sp-f0qhr). What the
//! session is told about finishing is the `work` verbs' alone (sp-wmcvb, sp-v62vn).
//!
//! Texts are dwarf.sh's and lib.sh's, verbatim. Substitution is literal.

use std::collections::BTreeMap;
use std::path::Path;

use bead::{depends, issue, source_check};
use spira_config::fact_kind::{self, FactKind};

// ---- the blocks computed from repo-map / the fixture / the clock ----------------------

pub fn landing_brief(
    repo_land: &str,
    branch: &str,
    base_branch: &str,
    repo_name: &str,
    base: &str,
) -> String {
    match repo_land {
        "pr" => format!("landing-pass pushes `{branch}` and opens a pull request against `{base_branch}`; {repo_name}'s own CI is the gate, so write the commit for a reviewer"),
        "hold" => format!("Spira does not advance {repo_name}'s `{base_branch}`, so the sentinel gates `{branch}` and leaves it for the operator to merge by hand"),
        _ => format!("the sentinel merges `{branch}` into `{base_branch}` and pushes it once the landing gate passes — there is no reviewer between your commit and `{base}`"),
    }
}

pub fn park_brief(repo_land: &str, branch: &str, repo_name: &str, base_branch: &str) -> String {
    if repo_land == "pr" {
        format!(
            "## Your lifetime: do the work, then exit

**There is no CI run for you to wait on.** `landing-pass` pushes `{branch}`, opens or
refreshes its pull request, and — once that pull request merges — closes the bead for real,
citing the landed commit. None of that is this session's job, and none of it needs `gh`
credentials this session may not have.

**So do not push the branch, do not open a pull request, and do not create a gh:run gate.**
A gate here is never read by anything: nothing discovers or checks one for a bead landing-pass
already owns. Leaving the bead open is just as inert, the opposite way — `landing-pass` acts
only on a closed bead, so an open one is simply skipped, forever, by the one thing that would
otherwise push it.

When the work is committed on your branch, close the bead with its evidence and exit.
$REPO_NAME's own CI runs against the pull request `landing-pass` opens — that pull request
is the review, and its CI is the gate — but watching it is not a builder's job."
        )
    } else {
        format!(
            "## Your lifetime: do the work, then exit

**There is no CI run to wait for in this repository.** {repo_name} lands by `{repo_land}`, so
nothing opens a pull request for `{branch}` and no run will ever report on it. The landing
gate is the only gate, and once it passes there is nothing further to wait for.

**So do not create a gh:run gate for this bead.** A gate means \"parked on a run somebody
else is watching\", and it excludes the bead from ready — the mechanism that would otherwise
make the bead claimable. Applied where no run exists it is a permanent, invisible hold: not
claimable, not reported, and shown to the operator as \"in CI\", which is the one description
that stops anybody looking for the real cause.

When the work is committed on your branch, close the bead with its evidence and exit. How the
branch reaches `{base_branch}` from there is described above, and none of it needs you."
        )
    }
}

/// `{{TESTENV}}`: the testenv runner, by bare name (sp-gypjk). A restricted session's PATH
/// names the release's `model-bin/`, which links `testenv`, so it is the release's binary — never a path relative to the
/// dwarf's worktree (a dwarf told `{{SPIRA_HOME}}/../bin/testenv` once ran
/// `./spira/testenv.sh`, the container helper, instead: sp-4vq2q).
pub const TESTENV: &str = "testenv";

/// The runes's tool placeholders. The model's PATH holds only `work` (sp-st0mm), so each
/// is the `work` verb that reaches the same tool through the spira-lc broker — `{{GROOM}}
/// close <id>` is `work groom close <id>`, run by the broker under the persona's own allow
/// row. Unconditional: the runes is written for these verbs.
pub fn tool_tokens() -> Vec<(&'static str, String)> {
    vec![
        ("SOP", "work sop".to_string()),
        ("INCIDENT", "work incident".to_string()),
        ("ASK", "work ask".to_string()),
        ("GROOM", "work groom".to_string()),
        ("DEP", "work dep-add".to_string()),
    ]
}

/// Tokens never rendered: the bd database path and the harness's home — the model reaches
/// neither (sp-st0mm), so no persona prompt names them.
pub const WITHHELD: &[&str] = &["DB", "SPIRA_HOME"];

/// `{{NO_BD}}`: the persona prompts' "you have no bd" line.
pub fn no_bd_brief() -> String {
    "- You have no `bd` and no database path: every bead operation is a `work` verb, run by the
  spira-lc broker under this persona's own allow row — a verb it may not run is refused."
        .to_string()
}

/// `{{FOLLOWUP}}`: how to file work discovered rather than done — the `work` verbs, which
/// parent the child for the model and never copy its `branch:` label (sp-o4co5).
pub fn followup_brief(bead_id: &str) -> String {
    format!(
        "A small fix-up you find while working this bead is not filed: do it now, in its own commit that
  says what it is, and name it in your `work note` before you submit. Small means it stays in the
  crates or files the bead already touches (or their tests and fixtures), needs no round or design
  of its own, and leaves the acceptance unchanged. A second, unrelated defect still gets its own
  bead (`law-a-second-defect-gets-its-own-bead`); a small fix-up in the same area does not.
  **Work that cannot ride this branch is filed as a bead** — `work file-followup \"<title>\" --repo <name>`
  for work that follows from this one. It files at P3 unless you pass `--blocks \"<the work it blocks>\"`
  or `--defect \"<what is broken for a user now>\"`. Use `work split \"<title>\" --repo <name>` for a piece of this bead's own scope.
  Both are parented to `{bead_id}` for you. For a piece that must land before this bead can,
  use `work split … --prerequisite`: it is filed beside this bead, not under it, and this bead
  waits on it. None carries this bead's `branch:` label. `--repo` is required and is the repo
  the new bead's work lives in; it is never copied from this bead.
  A bead for a builder needs a body (`--body-file -`, text on stdin) with a `## Build` section
  naming the deliverable, the component it lives in and the behaviour that changes. A problem
  with no named deliverable is not builder work: say so in your submission instead of filing it."
    )
}

/// The fixture this session built, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixtureInfo {
    pub name: String,
    pub dir: String,
    pub baseline: String,
    pub bin: String,
    pub started_service: String,
    pub mode: String,
    pub server_init_hash: String,
}

pub fn fixture_brief(fixture: Option<&FixtureInfo>, testdb_lib: &str, fixture_ms: u64) -> String {
    match fixture {
        Some(f) => {
            let (engine, cleanup) = if f.mode == "server" {
                (
                    "a private Dolt sql-server started for this fixture alone".to_string(),
                    "testdb_drop (which stops that server)".to_string(),
                )
            } else {
                (
                    "the embedded Dolt engine — no shared server, no external port".to_string(),
                    "`rm -rf` on the fixture directory".to_string(),
                )
            };
            format!(
                "**The fixture is already built.** One throwaway database was created for this
session and exported into your environment (`TESTDB_SHARED=1`, `TESTDB_NAME={}`),
so a suite that sources `{testdb_lib}` and calls `testdb_up` resets it in a fraction of
a second instead of spending the {fixture_ms}ms that build cost. Never unset those variables
and never build a database of your own: a suite that reaches past `testdb_up` pays the build
again on every run, and nothing anywhere reports that it did.

The fixture uses {engine}. Cleanup is {cleanup}.",
                f.name
            )
        }
        None => "This repository has no shared test fixture, so a suite that needs one builds
its own. If that turns out to be the slowest thing in your session, say so when you close the
bead — the number is worth having."
            .to_string(),
    }
}

/// The kill time of a call starting at `now`: the wall counts from the call, never from a
/// time carried on the bead or from when the process began.
pub fn call_deadline(timeout: Option<u64>, now: i64) -> Option<i64> {
    timeout.map(|t| now + t as i64)
}

/// A call whose wall is spent is refused before launch, naming the cause.
pub fn spent_wall(deadline_at: Option<i64>, now: i64) -> Option<String> {
    let at = deadline_at?;
    (at - now <= 0).then(|| format!("session wall already spent at launch: kill time {at}, now {now} ({} s remaining); refusing to launch", at - now))
}

/// `render_deadline_brief <at> <now>`. `hms` is the local `%H:%M:%S %Z` of `at` (None when
/// it cannot be formatted, which renders `epoch <at>`).
pub fn deadline_brief(at: Option<i64>, now: i64, hms: Option<String>) -> String {
    match at {
        Some(at) => {
            let when = hms.unwrap_or_else(|| format!("epoch {at}"));
            format!(
                "**This session is killed at {when} — {} seconds from now.**
The kill comes from outside the session, on a clock, and it is a wall rather than a request:
work in progress is discarded and anything you learned that is not written down goes with it.
Time a `work test` spends compiling does not count, so each compile moves the kill that much
later. Do not estimate what is left — read it, as often as you need to:

    echo $(( {at} + $(cat \"${marks}/{compiled}\" 2>/dev/null || echo 0) - $(date +%s) ))",
                at - now,
                marks = spira_config::compile_clock::DIR_ENV,
                compiled = spira_config::compile_clock::COMPILED_SECS_FILE,
            )
        }
        None => "**This session has no wall-clock deadline.** It runs until its work is
done. What ends a session that is not moving is the heartbeat: it stops when nothing has
observably changed for several checks, the lease then expires, and the bead returns to the
queue. So a long session is fine and a silent one is not."
            .to_string(),
    }
}

/// `render_resume_brief`: empty unless a prior session committed on this branch.
pub fn resume_brief(branch: &str, work: &str, n: &str, log: &str) -> String {
    if n.is_empty() || n == "0" || n == "?" {
        return String::new();
    }
    format!(
        "## Prior work on this branch

`{branch}` carries **{n}** commit(s) from a previous session:

```
{log}
```

Run `git -C {work} log --oneline` and read the bead's notes (shown in \"The bead\" above)
before doing any work. The notes record why the previous session did not land. Fix that
specific problem — do not redo work that is already committed."
    )
}

pub const SLAY_MARK: &str = ": wip — salvaged at slay (";

/// `render_slain_brief`: empty unless the last commit is a slay.sh wip salvage.
pub fn slain_brief(
    last_subject: &str,
    n: &str,
    base: &str,
    slay_when: &str,
    diffstat: &str,
    logf: &str,
) -> String {
    if !last_subject.contains(SLAY_MARK) {
        return String::new();
    }
    let why = last_subject
        .rsplit_once("salvaged at slay (")
        .map(|(_, w)| w)
        .unwrap_or("");
    let why = why.strip_suffix(')').unwrap_or(why);
    let when = if slay_when.is_empty() {
        "unknown time"
    } else {
        slay_when
    };
    let why = if why.is_empty() {
        "unknown reason"
    } else {
        why
    };
    let ds = if diffstat.is_empty() {
        String::new()
    } else {
        format!(" ({diffstat})")
    };
    format!(
        "## A previous attempt was slain

A prior session was slain at {when} ({why}). The branch carries **{n}** commit(s) beyond `{base}`{ds}; the last is a salvaged wip commit — review it before building on it.

Prior transcript (do not inline; read only if needed): `{logf}`"
    )
}

/// `bound_bead_notes <keep> <max>`: fold all but the newest `keep` recurrence notes into one
/// line, then tail-truncate the NOTES section to `max` characters.
pub fn bound_bead_notes(text: &str, keep: usize, max_chars: usize) -> String {
    let notes_re = regex::Regex::new(r"(?m)^NOTES$").unwrap();
    let Some(m) = notes_re.find(text) else {
        return text.to_string();
    };
    let start = m.end();
    let tail_re =
        regex::Regex::new(r"(?m)^(LABELS:|CHILDREN$|BLOCKS$|RELATED$|COMMENTS$)").unwrap();
    let end = tail_re
        .find(&text[start..])
        .map(|t| start + t.start())
        .unwrap_or(text.len());
    let (head, notes, tail) = (&text[..start], &text[start..end], &text[end..]);
    format!("{head}{}{tail}", bound_notes(notes, keep, max_chars))
}

/// `text` with its NOTES section removed, for a rune that is not shown notes.
pub fn without_notes(text: &str) -> String {
    let notes_re =
        regex::Regex::new(r"(?ms)^NOTES$.*?(^(?:LABELS:|CHILDREN$|BLOCKS$|RELATED$|COMMENTS$)|\z)")
            .unwrap();
    notes_re.replace(text, "$1").into_owned()
}

fn bound_notes(notes: &str, keep: usize, max_chars: usize) -> String {
    let mut notes = notes.to_string();
    let lines: Vec<&str> = notes.split('\n').collect();
    let marker = regex::Regex::new(r"^\s*Recurrence (\d+) at \S+\.\s*$").unwrap();
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| marker.is_match(l))
        .map(|(i, _)| i)
        .collect();
    if starts.len() > keep {
        let cut = starts.len() - keep;
        let nums: Vec<String> = starts
            .iter()
            .map(|&i| marker.captures(lines[i]).unwrap()[1].to_string())
            .collect();
        let preamble = lines[..starts[0]].join("\n");
        let banner = format!(
            "\n  [{cut} earlier recurrence notes omitted — recurrences {}..{}]\n",
            nums[0],
            nums[cut - 1]
        );
        let kept = lines[starts[cut]..].join("\n");
        notes = preamble + &banner + &kept;
    }
    let chars: Vec<char> = notes.chars().collect();
    if chars.len() > max_chars {
        let tailpart: String = chars[chars.len() - max_chars..].iter().collect();
        notes = format!("\n  [notes truncated to the last {max_chars} characters]\n{tailpart}");
    }
    notes
}

/// The item's own text, for a brief whose template does not show the item; empty without any.
pub fn item_brief(
    id: &str,
    description: &str,
    notes: &str,
    keep: usize,
    max_chars: usize,
) -> String {
    let (description, notes) = (description.trim(), notes.trim());
    if description.is_empty() && notes.is_empty() {
        return String::new();
    }
    let mut s = format!("\n## Your item, {id}\n");
    if !description.is_empty() {
        s.push_str(&format!("\n{description}\n"));
    }
    if !notes.is_empty() {
        let notes = bound_notes(notes, keep, max_chars);
        s.push_str(&format!("\n## Notes\n{}\n", notes.trim_matches('\n')));
    }
    s
}

pub fn dirty_brief(dirty: &[String]) -> String {
    if dirty.is_empty() {
        return String::new();
    }
    let list = dirty
        .iter()
        .map(|l| format!("  {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "## Pre-existing dirty files — do not stage these

**These files were already modified or untracked in your worktree when this session started.** They belong to another process (another agent, an operator, a prior session's scratch work) and must not appear in your commit.

```
{list}
```

**Never use `git add -A` or `git add .`** — they sweep everything and will pick these up. Stage only the paths you yourself wrote:

    git add -- <specific-path>

The pre-commit hook will refuse any commit that stages a pre-session path and name the offenders. Override (only when genuinely necessary):

    SPIRA_ALLOW_DIRTY_STAGE=1 git commit ..."
    )
}

pub fn rebase_brief(branch: &str, base: &str, work: &str, conflicts: &str) -> String {
    let c = if conflicts.is_empty() {
        "unknown"
    } else {
        conflicts
    };
    format!(
        "## Rebase your branch first

`{branch}` is behind `{base}` and does not rebase onto it cleanly. It will not land until
it does, so this is part of the bead, not a reason to stop:

    git -C {work} rebase {base}

conflicts in: {c}

Resolve every conflict, `git add` each file, `git rebase --continue`, then do the work.
A merge conflict is not an escalation — do not close the bead and do not ask about it.
"
    )
}

pub fn already_done_brief(base: &str, bead_id: &str, work: &str) -> String {
    // The model has no `bd` (sp-st0mm): the record is the supersede *request* `work
    // superseded-by` files.
    let record = "2. Once confirmed on the base, **request the supersede**:

       work superseded-by <successor-id>

That holds the bead; the supersede duty confirms it once the successor is LANDED (if it is not,
the operator is asked). Once confirmed, the sentinel, landing pass and cleanup checks all
recognise this bead as retired and skip it correctly. A close reason alone is not read by any
of them.";
    format!(
        "## If you find the work is already done

If you conclude this bead's work has already landed on `{base}` under another commit — a
different bead already carried it — do **not** close with an \"already done\" reason. The
sentinel verifies landing by reading the commit graph, not the close reason: a bare close
without a commit naming `{bead_id}` is indistinguishable from a failed attempt, and the
sentinel reopens it and charges an attempt toward the poison threshold.

The machine-readable path:

1. **Verify the successor actually landed.** Closed is not landed — a bead can be closed
   without its commit on the base. Check the commit graph, not the bead's status:

       git -C {work} log --format='%s' -n ${{SPIRA_VERDICT_WINDOW:-400}} {base} | grep <successor-id>

{record}"
    )
}

/// The craft of a fast test, carried in the builder's prompt.
pub const TEST_SPEED: &str = include_str!("../../spira/runes/test-speed.md");

/// The builder's whole system prompt: its rune with the three session substitutions and the
/// craft of a fast test.
pub fn static_system(template: &str, id: &str, worktree: &str, repo_dir: &str) -> String {
    template
        .replace("{{TEST_SPEED}}", TEST_SPEED.trim_end())
        .replace("{{ID}}", id)
        .replace("{{WORKTREE}}", worktree)
        .replace("{{REPO_DIR}}", repo_dir)
}

/// The rule `issue-match` judges by, and the images it will compare with the source pages the
/// issue links, for an item that names images of its issue; empty for any other. `row` is the item and `show` the content door's
/// answer for another one.
pub fn match_brief(
    row: &serde_json::Value,
    mut show: impl FnMut(&str) -> Result<serde_json::Value, String>,
) -> String {
    let text = |row: &serde_json::Value, key: &str| row[key].as_str().unwrap_or("").to_string();
    let filed = |row: &serde_json::Value| issue::Filed {
        description: text(row, "description"),
        external_ref: text(row, "external_ref"),
        drafted_by: row["metadata"][bead::DRAFTED_BY_KEY]
            .as_str()
            .map(str::to_string),
    };
    let images = issue::named_images(&filed(row), |id| {
        let found = show(id)?;
        match found["id"].as_str() {
            Some(_) => Ok(filed(&found)),
            None => Err(format!("{id}'s body could not be read")),
        }
    });
    let listed = match images {
        Ok((images, _)) if images.is_empty() => return String::new(),
        Ok((images, issue)) => {
            let mut listed: String = images.iter().map(|i| format!("- {}\n", i.url)).collect();
            let sources = issue::source::links(&issue);
            if !sources.is_empty() {
                listed.push_str("\nLinked source pages of the issue:\n");
                for link in sources {
                    listed.push_str(&format!("- {}\n", link.url()));
                }
            }
            listed
        }
        Err(why) => format!("Which of its issue's images this item names cannot be read: {why}\n"),
    };
    format!("## The issue's images\n\n{}\n\n{listed}", issue::MATCH_RULE)
}

/// The named facts a static-prompt session is told, and only these.
pub struct TaskFacts<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub repo: &'a str,
    pub worktree: &'a str,
    pub branch: &'a str,
    pub landing_ref: &'a str,
    pub deadline: &'a str,
    pub description: &'a str,
    /// [`match_brief`]'s answer.
    pub images: &'a str,
    /// [`bead::plan::Plan::section`].
    pub plan: &'a str,
    pub notes: &'a str,
    pub history: &'a str,
    pub prior: &'a str,
    pub lint_rules: &'a str,
}

pub fn static_task(f: &TaskFacts) -> String {
    let mut s = format!(
        "# {}: {}\n\nRepository {}, worktree {}, branch {}, landing ref {}.\nDeadline {}\n\n{}\n",
        f.id,
        f.title,
        f.repo,
        f.worktree,
        f.branch,
        f.landing_ref,
        f.deadline,
        f.description.trim_end_matches('\n')
    );
    if !f.images.is_empty() {
        s.push_str(&format!("\n{}\n", f.images.trim_end_matches('\n')));
    }
    if !f.notes.trim().is_empty() {
        s.push_str(&format!("\n## Notes\n{}\n", f.notes.trim_end_matches('\n')));
    }
    if !f.history.trim().is_empty() {
        s.push_str(&format!("\n{}\n", f.history.trim_end_matches('\n')));
    }
    if !f.prior.trim().is_empty() {
        s.push_str(&format!(
            "\n## Prior attempt\n{}\n",
            f.prior.trim_end_matches('\n')
        ));
    }
    if !f.plan.is_empty() {
        s.push_str(&format!("\n{}\n", f.plan.trim_end_matches('\n')));
    }
    if !f.lint_rules.trim().is_empty() {
        s.push_str(&format!("\n{}\n", f.lint_rules.trim_end_matches('\n')));
    }
    s
}

pub const LINT_RULES_MAX_BYTES: usize = 25_000;

/// Every spira-lint rule of this release, by name, each followed by the text lint prints with its findings.
pub fn lint_rules_brief() -> Result<String, String> {
    lint_rules_section(&spira_lint::all_rules())
}

fn lint_rules_section(rules: &[Box<dyn spira_lint::Rule>]) -> Result<String, String> {
    let blank = spira_lint::rules_without_text(rules);
    if !blank.is_empty() {
        return Err(format!(
            "spira-lint rules with no text: {}",
            blank.join(", ")
        ));
    }
    let mut s = String::from(
        "## The craft spira-lint holds this repository to\n\nEach rule below can refuse your work; write to it from the first line.\n",
    );
    for r in rules {
        s.push_str(&format!("\n### {}\n{}\n", r.name(), r.hint()));
    }
    s.push_str(&format!(
        "\n### {}\n{}: {}. {}\n",
        gate::spawn_tally::FENCE,
        gate::spawn_tally::JUDGED_BY,
        gate::spawn_tally::RULE,
        gate::spawn_tally::EXITS
    ));
    Ok(s)
}

/// The builder's task prompt: the send-back sections, then the task.
pub fn static_prompt(lead: &str, f: &TaskFacts) -> String {
    format!("{lead}{}", static_task(f))
}

/// The newest `max_chars` characters of the bead's notes.
pub fn tail_notes(notes: &str, max_chars: usize) -> String {
    let chars: Vec<char> = notes.chars().collect();
    if chars.len() <= max_chars {
        return notes.to_string();
    }
    let tail: String = chars[chars.len() - max_chars..].iter().collect();
    format!("[earlier notes omitted]\n{tail}")
}

/// The bead's last fast-tier red, as the first section of the brief; empty when there is none.
pub fn fast_tier_red_brief(digest: &str) -> String {
    let d = digest.trim();
    if d.is_empty() {
        return String::new();
    }
    let repro = if crate::fast_tier::names_lint(d) {
        "Reproduce with `work checks` before you submit: its spira-lint row runs the gate's own lint step, with the gate's deny list and your item. Resubmitting an unchanged tip is refused."
    } else {
        "Reproduce with `cargo check` before you submit."
    };
    format!("## Your last closeout failed — fix this first\n\n{d}\n\n{repro}\n\n")
}

/// One send-back of a bead: a gate or round `eject-failure`, or a `send-back` fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendBack {
    pub actor: String,
    pub at_epoch: i64,
    pub tip: String,
    pub text: String,
}

impl SendBack {
    pub fn from_fact(f: crate::checkpoint::Fact) -> Option<Self> {
        let (tip, text) = match FactKind::parse(&f.kind)? {
            fact_kind::EJECT_FAILURE => (
                spira_config::ejection::parse(&f.cause).tip,
                f.cause.trim().to_string(),
            ),
            fact_kind::SEND_BACK => {
                let (tip, reason) = spira_config::send_back::parse(&f.cause);
                (tip, reason.trim_end().to_string())
            }
            _ => return None,
        };
        Some(Self {
            actor: f.actor,
            at_epoch: f.at_epoch,
            tip,
            text,
        })
    }
}

/// A bead this one was blocked on, as read at the claim. `state` is `cannot tell (<why>)` when
/// the store gave no answer, so an unreadable blocker is never rendered as absent.
pub struct Dep {
    pub id: String,
    pub state: String,
    pub since: Option<i64>,
    pub commit: Option<String>,
}

pub fn dependencies_brief(deps: &[Dep]) -> String {
    if deps.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Beads this one was blocked on, as of this claim:\n\n");
    for d in deps {
        match d.since {
            Some(at) => out.push_str(&format!(
                "- {} {} since {}",
                d.id,
                d.state,
                crate::util::iso_utc(at)
            )),
            None => out.push_str(&format!("- {} state {}", d.id, d.state)),
        }
        if let Some(c) = d.commit.as_deref().filter(|c| !c.is_empty()) {
            out.push_str(&format!(", {} on the landing ref", &c[..c.len().min(12)]));
        }
        out.push('\n');
    }
    out.push_str("\nA dependency that is LANDED or DONE is an input that changed since any earlier note on this bead.\n\n");
    out
}

/// The claim's stack, told to the builder: the base already merges each tip, and landing order
/// is the queue's to sequence, so there is nothing to ask the operator.
pub fn stacked_brief(stack: &std::collections::BTreeMap<String, String>) -> String {
    if stack.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Stacked on unlanded work\n\n");
    for (prereq, tip) in stack {
        out.push_str(&format!("- {prereq} at {tip}\n"));
    }
    out.push_str("\nYour worktree's base already merges these tips; do not duplicate their changes. Submit when your own work is done: the queue admits this item only after each prerequisite lands, and a later rebase onto the landing ref is the queue's, not a question for the operator.\n\n");
    out
}

const EARLIER_SENDS_MAX: usize = 5;

fn first_line(t: &str) -> &str {
    t.trim().lines().next().unwrap_or("")
}

/// Why the bead was sent back, as the first section of its brief: the newest send-back that
/// judged one of `heads` (the branch at claim, before the rebase, and after it), verbatim,
/// then the older ones. Empty when none judged a head.
pub fn send_back_brief(
    sends: &[SendBack],
    amendments: &[spira_config::amendment::Record],
    heads: &[&str],
) -> String {
    let mut sends: Vec<&SendBack> = sends.iter().filter(|s| !s.text.trim().is_empty()).collect();
    sends.sort_by_key(|s| std::cmp::Reverse(s.at_epoch));
    let Some(at) = sends
        .iter()
        .position(|s| heads.iter().any(|h| !h.is_empty() && *h == s.tip))
    else {
        return String::new();
    };
    let lead = sends[at];
    let mut out = format!(
        "## Sent back — the reason, verbatim\n\nBy {} at {} on tip {}:\n\n{}\n\nFull output of every step that judged you: `work logs`.\n\nThis is the evidence the sender held; start from it, not from a search of the box.\n\n",
        lead.actor,
        crate::util::iso_utc(lead.at_epoch),
        lead.tip,
        lead.text.trim_end()
    );
    let earlier: Vec<&&SendBack> = sends[at + 1..].iter().take(EARLIER_SENDS_MAX).collect();
    if !earlier.is_empty() {
        out.push_str("### Earlier send-backs\n\n");
        for e in earlier {
            out.push_str(&format!(
                "- {} {} on tip {}: {}\n",
                e.actor,
                crate::util::iso_utc(e.at_epoch),
                e.tip,
                first_line(&e.text)
            ));
        }
        out.push('\n');
    }
    if amendments
        .iter()
        .map(|a| a.created)
        .max()
        .is_some_and(|newest| lead.at_epoch > newest)
    {
        out.push_str("This send-back is newer than every amendment on this bead; it is the task, and the amendments below are history.\n\n");
    }
    out
}

/// The amendments already answered, as history: not instructions. Empty when none was answered.
pub fn amendment_history_brief(amendments: &[spira_config::amendment::Record]) -> String {
    use spira_config::amendment::State;
    let rows: Vec<String> = amendments
        .iter()
        .filter(|a| a.state != State::Pending)
        .map(|a| {
            let state = match &a.state {
                State::Accepted => "accepted".to_string(),
                State::Declined(why) => format!("declined ({why})"),
                State::Enforced => "enforced".to_string(),
                State::Pending => unreachable!(),
            };
            format!(
                "- {} by {}, {}, {state}: {}",
                a.id,
                a.amender,
                crate::util::iso_utc(a.created),
                first_line(&a.text)
            )
        })
        .collect();
    if rows.is_empty() {
        return String::new();
    }
    format!(
        "## Amendments — history, already answered\n\nThese were answered in an earlier session. An answered amendment is merged into the description under `--- appended <date> ---`, and a \"Live amendment … awaiting acknowledgement\" note above is history once answered: neither is an open instruction.\n\n{}\n",
        rows.join("\n")
    )
}

pub fn thrash_banner(streak: &str, last: &str) -> String {
    let last = if last.is_empty() { "?" } else { last };
    format!(
        "STICKING POINT ({streak} consecutive thrash(es), nothing committed since): {last}
Start there — do not spend a turn rediscovering it from the note history below.
"
    )
}

// ---- the runes and its overlays ---------------------------------------------------

/// The runes brief after the operator's overlays (whole file, sections, append), and the
/// log lines the overlay pass printed. Trailing newlines stripped, as `$(cat …)` did.
pub fn runes_with_overlays(rune: &str, runes_file: &Path, overlay: &Path) -> (String, Vec<String>) {
    let mut logs = Vec::new();
    let whole = overlay.join(format!("{rune}.md"));
    let append = overlay.join(format!("{rune}.append.md"));
    let read = |p: &Path| std::fs::read_to_string(p).map(|s| s.trim_end_matches('\n').to_string());
    if !overlay.as_os_str().is_empty() && whole.is_file() {
        logs.push(format!("brief replaced whole-file by {}", whole.display()));
        return (read(&whole).unwrap_or_default(), logs);
    }
    let mut content = read(runes_file).unwrap_or_default();
    if overlay.as_os_str().is_empty() {
        return (content, logs);
    }
    let prefix = format!("{rune}.");
    let mut sections: Vec<std::path::PathBuf> = std::fs::read_dir(overlay)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    n.starts_with(&prefix)
                        && n.ends_with(".md")
                        && n.len() > prefix.len() + 3
                        && p.is_file()
                })
                .collect()
        })
        .unwrap_or_default();
    sections.sort();
    for f in sections {
        if f == append {
            continue;
        }
        let n = f.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let section = &n[prefix.len()..n.len() - 3];
        let heading = format!("## {}", section.replace('_', " "));
        if content.lines().any(|l| l == heading) {
            let repl: String = std::fs::read_to_string(&f)
                .unwrap_or_default()
                .lines()
                .map(|l| format!("{l}\n"))
                .collect();
            content = splice_section(&content, &heading, &repl);
            logs.push(format!(
                "runes section '{heading}' overlaid by {}",
                f.display()
            ));
        } else {
            logs.push(format!(
                "runes overlay {} names a section ({heading}) absent from {} — ignored",
                f.display(),
                runes_file.display()
            ));
        }
    }
    if append.is_file() {
        let a = read(&append).unwrap_or_default();
        content = format!("{content}\n\n{a}");
    }
    (content, logs)
}

/// dwarf.sh's awk: the heading line becomes `repl`; lines are skipped until the next `## `.
fn splice_section(content: &str, heading: &str, repl: &str) -> String {
    let mut out = String::new();
    let mut skip = false;
    for line in content.lines() {
        if line == heading {
            out.push_str(repl);
            skip = true;
            continue;
        }
        if skip && line.starts_with("## ") {
            skip = false;
        }
        if skip {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim_end_matches('\n').to_string()
}

/// `block_overlay <name> <built-in>`: `blocks/<name>.md` verbatim if present.
pub fn block_overlay(overlay: &Path, name: &str, builtin: String) -> (String, Option<String>) {
    let f = overlay.join("blocks").join(format!("{name}.md"));
    if !overlay.as_os_str().is_empty() && f.is_file() {
        let t = std::fs::read_to_string(&f).unwrap_or_default();
        (
            t.trim_end_matches('\n').to_string(),
            Some(format!("{name} block overlaid by {}", f.display())),
        )
    } else {
        (builtin.trim_end_matches('\n').to_string(), None)
    }
}

/// Every value the template may name.
#[derive(Debug, Clone, Default)]
pub struct Tokens {
    pub single: Vec<(&'static str, String)>,
    pub bead: String,
    pub park: String,
    pub fixture: String,
    pub deadline: String,
    pub chain: String,
}

/// What a session on an allow-list is told of its shell before its first command.
const SHELL_RULE: &str = "Run each command as its own call, with no loop, variable or redirect. \
    A refusal covers that command only, so retry it as single plain commands before asking.";

/// The substitution, in dwarf.sh's order: the single-line tokens everywhere, then each
/// multi-line block into its FIRST occurrence, in the order BEAD, PARK, FIXTURE, DEADLINE;
/// then the thrash banner just after the first `<!-- task -->` (or at the top).
pub fn render_prompt(runes: &str, t: &Tokens, banner: Option<&str>) -> String {
    let mut p = runes.to_string();
    for (k, v) in &t.single {
        p = p.replace(&format!("{{{{{k}}}}}"), v);
    }
    // What a check accepts is said in its own words, to every persona that names it.
    p = p
        .replace(
            "{{LEDGER_FORMS}}",
            &source_check::LEDGER_FORMS.join("\n    "),
        )
        .replace("{{OBSERVATION_RULE}}", source_check::OBSERVATION_RULE)
        .replace("{{DEPENDS_RULE}}", depends::FORM_RULE)
        .replace("{{ISSUE_RULE}}", issue::RULE)
        .replace("{{SHELL_RULE}}", SHELL_RULE)
        .replace("{{ISSUE_MATCH_RULE}}", issue::MATCH_RULE);
    for (k, v) in [
        // Ahead of the bead, whose body may quote the placeholder.
        ("CHAIN", &t.chain),
        ("BEAD", &t.bead),
        ("PARK", &t.park),
        ("FIXTURE", &t.fixture),
        ("DEADLINE", &t.deadline),
    ] {
        p = p.replacen(&format!("{{{{{k}}}}}"), v, 1);
    }
    if let Some(b) = banner.filter(|b| !b.is_empty()) {
        if p.contains("<!-- task -->") {
            p = p.replacen("<!-- task -->", &format!("<!-- task -->\n{b}"), 1);
        } else {
            p = format!("{b}\n{p}");
        }
    }
    p
}

/// The earlier requests of a redraft request's chain and how to read each, origin first; empty
/// for a request that is not a redraft. `row` is the request as the content door answered it,
/// `listed` the Skuld requests.
pub fn chain_brief(
    row: &serde_json::Value,
    id: &str,
    listed: impl FnOnce() -> Result<String, String>,
) -> String {
    let unlisted = |why: String| {
        let why = why.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("This request's earlier requests cannot be listed: {why}\n\n")
    };
    if row["id"].as_str().is_none() {
        return unlisted(format!("{id}'s body could not be read"));
    }
    let Some(origin) = source_check::redraft_of(row["description"].as_str().unwrap_or("")) else {
        return String::new();
    };
    let chain = listed().and_then(|l| source_check::listed_chain(&l, id));
    let earlier = match chain {
        Ok(Some((members, round))) if members.first().is_some_and(|m| m == origin) => {
            members[..round - 1].to_vec()
        }
        Ok(_) => {
            return unlisted(format!(
                "{id} and {origin} are not among the listed requests"
            ))
        }
        Err(why) => return unlisted(why),
    };
    let commands: String = earlier
        .iter()
        .map(|m| format!("    work read {m}\n    work source-verdict show {m}\n"))
        .collect();
    format!(
        "This request is a redraft. A redraft fixes the gaps that the earlier drafts and source \
         verdicts of its chain recorded, so read them before you write. Here is every earlier \
         request, origin first: `work read` prints it with its notes (its drafts), and \
         `work source-verdict show` prints each verdict recorded on it, with its ledger.\n\n\
         {SHELL_RULE}\n\n\
         {commands}\n"
    )
}

/// `system_prompt_split`: (system.md, task.md). Everything before the first
/// `<!-- task -->` is the persona layer; with no marker the whole prompt is the task.
pub fn split(statutes: &str, prompt: &str) -> (String, String) {
    let (sys, task) = match prompt.split_once("<!-- task -->") {
        Some((s, t)) => (s.to_string(), t.strip_prefix('\n').unwrap_or(t).to_string()),
        None => (String::new(), prompt.to_string()),
    };
    (
        format!("# Memories in force\n\n{statutes}\n\n---\n\n{sys}"),
        task,
    )
}

/// Appends this installation's own core slugs (`SPIRA_STATUTE_CORE_LOCAL`) to whatever core a
/// persona already resolved (its `RUNE_STATUTE_CORE`, else `SPIRA_STATUTE_CORE`). The shipped
/// runes and the shipped default both carry only mechanism
/// (law-harness-ships-mechanism-not-inventory); a slug naming this operator's own
/// repositories, labels or preferences lives in `SPIRA_STATUTE_CORE_LOCAL` instead, in config
/// that never ships. A missing local slug refuses exactly like any other missing core slug —
/// the caller runs the merged result through [`missing_core`] same as any other core CSV.
pub fn with_local_core(core_csv: &str, local_csv: &str) -> String {
    match (core_csv.trim().is_empty(), local_csv.trim().is_empty()) {
        (true, true) => String::new(),
        (true, false) => local_csv.trim().to_string(),
        (false, true) => core_csv.trim().to_string(),
        (false, false) => format!("{},{}", core_csv.trim(), local_csv.trim()),
    }
}

/// Declared core slugs that name no memory in the namespace: the persona would start without them.
pub fn missing_core(mem_json: &str, prefixes: &str, core_csv: &str) -> Vec<String> {
    let Ok(serde_json::Value::Object(d)) =
        serde_json::from_str::<serde_json::Value>(mem_json.trim())
    else {
        return Vec::new();
    };
    let prefixes: Vec<&str> = prefixes.split(',').filter(|p| !p.is_empty()).collect();
    if !d.keys().any(|k| prefixes.iter().any(|p| k.starts_with(p))) {
        return Vec::new();
    }
    core_csv
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .filter(|k| {
            !(prefixes.iter().any(|p| k.starts_with(p)) && d.get(*k).is_some_and(|v| v.is_string()))
        })
        .map(String::from)
        .collect()
}

/// The command a session reads a statute with: an enforced rune's list admits `work`, not a script.
pub fn statute_reader(enforced: bool, release: &str) -> String {
    if enforced {
        "work law".to_string()
    } else {
        format!("{release}/rule.sh show")
    }
}

/// `render_memories <prefixes> [budget] [core]` over `bd memories --json`'s object.
/// Core statutes in full (within the budget), every other one as a slug in its namespace's
/// index. Trailing newlines stripped, as the `$(...)` that captured it did.
pub fn render_memories(
    mem_json: &str,
    prefixes: &str,
    budget: usize,
    core_csv: &str,
    reader: &str,
) -> String {
    let Ok(serde_json::Value::Object(d)) =
        serde_json::from_str::<serde_json::Value>(mem_json.trim())
    else {
        return String::new();
    };
    let prefixes: Vec<&str> = prefixes.split(',').filter(|p| !p.is_empty()).collect();
    let core: std::collections::BTreeSet<&str> = core_csv
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let mem: BTreeMap<&str, String> = d
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.as_str(), s.trim().to_string())))
        .filter(|(k, _)| prefixes.iter().any(|p| k.starts_with(p)))
        .collect();
    let (mut core_out, mut used, mut fallback, mut index) =
        (Vec::new(), 0usize, Vec::new(), Vec::new());
    for (k, v) in &mem {
        if core.contains(k) {
            let block = format!("## {k}\n\n{v}\n");
            let len = block.chars().count();
            if used + len > budget {
                fallback.push(k.to_string());
            } else {
                core_out.push(block);
                used += len;
            }
        } else {
            index.push(k.to_string());
        }
    }
    index.extend(fallback);
    index.sort();
    let mut parts = Vec::new();
    if !core_out.is_empty() {
        parts.push(core_out.join("\n"));
    }
    if !index.is_empty() {
        let namespaces = [
            (
                "law-",
                format!(
                    "## Statutes in force — full text on request\n\nThese are law and bind you exactly as the text above does. The slug states\nthe rule; read the reasoning and the scar behind any of them with:\n\n    {reader} <slug-without-law-prefix>\n"
                ),
            ),
            (
                "sop-",
                "## Runbooks on the shelf — full text on request\n\nThese bind exactly as the statutes above do. Read the full runbook —\nCHECK, FIX, ESCALATE — with:\n\n    sop show <slug-without-sop-prefix>\n".to_string(),
            ),
        ];
        for (ns, header) in namespaces {
            let group: Vec<&String> = index.iter().filter(|k| k.starts_with(ns)).collect();
            if !group.is_empty() {
                parts.push(
                    header
                        + &group
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                );
            }
        }
    }
    parts.join("\n\n").trim_end_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    struct NoText;
    impl spira_lint::Rule for NoText {
        fn name(&self) -> &'static str {
            "no-text"
        }
        fn hint(&self) -> &'static str {
            ""
        }
        fn applies_to(&self, _: &spira_lint::Entry) -> bool {
            true
        }
        fn check(
            &self,
            _: &spira_lint::Tree,
        ) -> Result<Vec<spira_lint::Finding>, spira_lint::LintError> {
            Ok(Vec::new())
        }
    }

    #[test_id(t0r29vl)]
    #[test]
    fn a_rule_with_no_text_refuses_the_brief_and_is_named() {
        let e = lint_rules_section(&[Box::new(NoText)]).unwrap_err();
        assert!(e.contains("no-text"), "{e}");
        assert!(lint_rules_section(&spira_lint::all_rules()).is_ok());
    }

    #[test_id(tnoclp4)]
    #[test]
    fn the_lint_brief_holds_the_text_the_spawn_tally_fence_prints_with_a_finding() {
        let brief = lint_rules_brief().unwrap();
        for text in [
            gate::spawn_tally::EXITS,
            gate::spawn_tally::RULE,
            gate::spawn_tally::JUDGED_BY,
        ] {
            assert!(brief.contains(text), "{text}");
        }
    }

    use super::*;

    fn tmpdir(n: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("dwarf-brief-{n}"))
    }

    // sp-4vq2q, sp-gypjk: the runner is the bare name — never a path relative to home.
    #[test_id(t0ajevq)]
    #[test]
    fn testenv_runner_is_the_bare_name() {
        assert_eq!(TESTENV, "testenv");
    }

    // sp-o4co5: {{FOLLOWUP}} names the `work` verbs, never raw `bd create`.
    #[test_id(taeh8a3)]
    #[test]
    fn followup_names_the_work_verbs() {
        let on = followup_brief("sp-a");
        assert!(on.contains("work file-followup"));
        assert!(on.contains("work split"));
        assert!(on.contains("work split … --prerequisite"));
        for said in [
            "the deliverable",
            "the component",
            "the behaviour",
            "small fix-up",
            "its own commit",
            "work note",
            "cannot ride",
            "P3",
            "--blocks",
            "--defect",
            "law-a-second-defect-gets-its-own-bead",
        ] {
            assert!(on.contains(said), "no {said:?} in {on}");
        }
        assert!(!on.contains("bead.sh file"));
    }

    const BUILDER_TASK_GOLDEN: &str = include_str!("../tests/fixtures/builder-task.md");

    fn facts<'a>(notes: &'a str, prior: &'a str) -> TaskFacts<'a> {
        TaskFacts {
            history: "",
            id: "sp-a",
            title: "Do the thing",
            repo: "spira",
            worktree: "w/sp-a",
            branch: "spira/sp-a",
            landing_ref: "local/main",
            deadline: "**This session has no wall-clock deadline.**",
            description: "## Outcome\n\nIt works.\n",
            images: "",
            plan: "",
            notes,
            prior,
            lint_rules: "",
        }
    }

    #[test_id(ta5uzmd)]
    #[test]
    fn the_builder_system_prompt_is_its_rune_with_three_substitutions() {
        let rune = include_str!("../../spira/runes/builder.md");
        let sys = static_system(rune, "sp-a", "w/sp-a", "r");
        assert_eq!(
            sys,
            rune.replace("{{TEST_SPEED}}", TEST_SPEED.trim_end())
                .replace("{{ID}}", "sp-a")
                .replace("{{WORKTREE}}", "w/sp-a")
        );
        assert!(sys.contains(TEST_SPEED.trim_end()));
        assert!(
            !sys.contains("{{") && sys.contains("`w/sp-a`") && sys.contains("work item `sp-a`")
        );
        assert!(sys.starts_with("You are a builder:") && !sys.contains("Warden"));
        assert!(
            rune.contains("{{ID}}"),
            "positive control: the template carries its tokens"
        );
    }

    #[test_id(tb5idjr)]
    #[test]
    fn stacked_brief_names_each_prerequisite_its_tip_and_says_to_submit() {
        let b = stacked_brief(&[("sp-a".to_string(), "abc123def".to_string())].into());
        assert!(
            b.contains("## Stacked on unlanded work") && b.contains("- sp-a at abc123def"),
            "{b}"
        );
        assert!(
            b.contains("already merges")
                && b.contains("do not duplicate")
                && b.contains("Submit when"),
            "{b}"
        );
    }

    #[test_id(te6osr1)]
    #[test]
    fn stacked_brief_is_empty_for_an_empty_stack() {
        assert_eq!(stacked_brief(&Default::default()), "");
    }

    #[test_id(t96luy1)]
    #[test]
    fn dependencies_brief_is_empty_without_blockers() {
        assert_eq!(dependencies_brief(&[]), "");
    }

    #[test_id(tlxip87)]
    #[test]
    fn dependencies_brief_names_a_landed_dependency_with_its_time_and_commit() {
        let d = Dep {
            id: "sp-pvn16v".into(),
            state: "LANDED".into(),
            since: Some(1795123820),
            commit: Some("8ce75d2da5f0123456789".into()),
        };
        let b = dependencies_brief(&[d]);
        assert!(
            b.contains(
                "- sp-pvn16v LANDED since 2026-11-19T21:30:20Z, 8ce75d2da5f0 on the landing ref"
            ),
            "{b}"
        );
        assert!(b.contains("an input that changed"), "{b}");
    }

    #[test_id(tjocv0n)]
    #[test]
    fn dependencies_brief_says_when_a_dependency_cannot_be_read() {
        let d = Dep {
            id: "sp-x".into(),
            state: "cannot tell (rc=2: down)".into(),
            since: None,
            commit: None,
        };
        let b = dependencies_brief(&[d]);
        assert!(b.contains("- sp-x state cannot tell (rc=2: down)"), "{b}");
    }

    #[test_id(tzgm8ia)]
    #[test]
    fn the_builder_task_prompt_matches_its_golden_fixture() {
        let t = static_task(&facts(
            "first\nsecond",
            "`spira/sp-a` carries 1 commit(s):\n\n```\n  abc1234 sp-a: x\n```",
        ));
        assert_eq!(t, BUILDER_TASK_GOLDEN);
    }

    #[test_id(trys5jt)]
    #[test]
    fn the_builder_task_prompt_omits_empty_notes_and_prior_sections() {
        let t = static_task(&facts("", " \n"));
        assert!(
            !t.contains("## Notes") && !t.contains("## Prior attempt"),
            "{t}"
        );
        assert!(
            static_task(&facts("n", "")).contains("## Notes\nn\n")
                && !static_task(&facts("n", "")).contains("Prior attempt")
        );
    }

    #[test_id(t5awj96)]
    #[test]
    fn tail_notes_keeps_the_newest() {
        assert_eq!(tail_notes("abc", 10), "abc");
        assert_eq!(tail_notes("abcdef", 2), "[earlier notes omitted]\nef");
    }

    fn runner_lines<'a>(p: &'a str, runner: &str) -> Vec<&'a str> {
        p.lines().filter(|l| l.contains(runner)).collect()
    }

    // The batcher brief, too, allows only the reproduce-one-named-suite run, never a pre-close one.
    #[test_id(tl89efc)]
    #[test]
    fn batcher_runes_runs_only_a_named_suite() {
        let runes = include_str!("../../spira/runes/batcher.md");
        let t = Tokens {
            single: vec![("TESTENV", TESTENV.into()), ("REPO_NAME", "spira".into())],
            ..Default::default()
        };
        let p = render_prompt(runes, &t, None);
        assert!(
            p.contains("    testenv --suites <suite> <branch> spira\n"),
            "{p}"
        );
        assert!(!p.contains("    testenv <branch> spira\n"), "{p}");
        let lines = runner_lines(&p, "    testenv ");
        assert!(!lines.is_empty() && lines.iter().all(|l| l.contains(" --suites <suite> ")));
        assert!(!p.contains("exactly what the landing"));
    }

    // The prompt names the verb and the allow-list admits it; either alone is a denied or unmade call.
    #[test_id(tpmj8d4)]
    #[test]
    fn skuld_reads_what_is_waiting_before_it_drafts() {
        let runes = include_str!("../../spira/runes/skuld.md");
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("SCRATCH", "s".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(runes, &t, None);
        assert!(
            p.contains("\n    work open-items --repo spira --in-flight --exclude sp-a\n"),
            "{p}"
        );
        assert!(
            p.contains("\n    ### Amend <survivor-id>: <title>\n"),
            "{p}"
        );
        assert!(!p.contains("{{"), "{p}");
        let rune = include_str!("../../spira/runes/skuld.rune");
        let tools = rune
            .lines()
            .find(|l| l.starts_with("RUNE_TOOLS="))
            .unwrap_or_default();
        assert!(tools.contains("Bash(work open-items*)"), "{tools}");
    }

    #[test_id(t5ppwy8)]
    #[test]
    fn skuld_asks_whether_the_change_should_exist_before_it_reads_the_list() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/skuld.md"), &t, None);
        let ask = p.find("**Ask whether the change should exist.**");
        let list = p.find("work open-items --repo spira");
        assert!(ask.is_some() && ask < list, "{p}");
    }

    #[test_id(tqgi639)]
    #[test]
    fn skuld_drafts_a_removal_as_a_reference_search() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/skuld.md"), &t, None);
        assert!(p.contains("\n## An item that removes something\n"), "{p}");
        assert!(p.contains("run the crates' suites"), "{p}");
    }

    #[test_id(t9jtg8b)]
    #[test]
    fn skuld_says_why_it_cannot_deliver_in_an_ask_to_the_concierge() {
        let p = include_str!("../../spira/runes/skuld.md");
        let call = p
            .split("\n\n")
            .find(|block| block.trim_start().starts_with("work blocked \""));
        assert!(
            call.is_some_and(|c| c.contains("--default \"") && c.contains("--to concierge")),
            "{p}"
        );
    }

    #[test_id(taw9c0t)]
    #[test]
    fn the_steward_brief_names_the_verdict_verb_and_its_tools_neither_file_nor_edit() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("SCRATCH", "s".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/steward.md"), &t, None);
        assert!(
            p.contains("\n    work verdict show\n") && !p.contains("{{"),
            "{p}"
        );
        let rune = include_str!("../../spira/runes/steward.rune");
        let tools: Vec<&str> = rune
            .lines()
            .find_map(|l| l.strip_prefix("RUNE_TOOLS=\"")?.strip_suffix('"'))
            .unwrap_or_default()
            .split(',')
            .collect();
        for needed in [
            "Bash(work verdict*)",
            "Bash(work note*)",
            "Bash(steward machinery *)",
            "Bash(steward look *)",
        ] {
            assert!(tools.contains(&needed), "{needed}: {tools:?}");
        }
        for said in ["`git diff --stat <base> <tip>`", "`git diff <base> <tip>`"] {
            assert!(p.contains(said), "{said}\n{p}");
        }
        // The space matters: `git diff*` would also admit `git difftool`, which runs programs.
        assert!(tools.contains(&"Bash(git diff *)"), "{tools:?}");
        let denied: Vec<&str> = rune
            .lines()
            .find_map(|l| l.strip_prefix("RUNE_DENIED_TOOLS=\"")?.strip_suffix('"'))
            .unwrap_or_default()
            .split(',')
            .collect();
        assert!(!denied.contains(&"Bash(git diff*)"), "{denied:?}");
        for kept in [
            "Bash(git*--out*)",
            "Bash(git* -O*)",
            "Bash(git*--op*)",
            "Bash(git blame*)",
        ] {
            assert!(denied.contains(&kept), "{kept}: {denied:?}");
        }
        let barred = [
            "Bash",
            "Edit",
            "Write",
            "work file",
            "work split",
            "work read",
            "bead",
            "steward rule",
        ];
        for tool in &tools {
            assert!(
                !barred.iter().any(|b| tool == b
                    || tool.strip_prefix("Bash(").is_some_and(|c| c.contains(b))),
                "{tool}"
            );
        }
    }

    #[test_id(td6ywlr)]
    #[test]
    fn the_source_check_brief_gives_no_verdict_on_a_packet_it_did_not_read_to_the_end() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/source-check.md"), &t, None);
        for said in [
            "`# End of packet`",
            "gets no verdict",
            "never records a read that failed",
            "work blocked \"work source-verdict show failed: <the read's error line> — retry this pass?\" --default \"retry the pass once show answers\" --to concierge",
        ] {
            assert!(p.contains(said), "{said}\n{p}");
        }
    }

    #[test_id(tmzbxj4)]
    #[test]
    fn a_builder_of_an_item_naming_images_reads_the_rule_the_match_pass_judges_by() {
        let request = serde_json::json!({
            "id": "sp-r",
            "external_ref": "github:o/r#8",
            "description": "![grid](https://example.com/grid.png)",
        });
        let item = |names: &str| {
            serde_json::json!({
                "id": "sp-a",
                "description": names,
                "metadata": {bead::DRAFTED_BY_KEY: "sp-r"},
            })
        };
        let told = match_brief(&item("Match https://example.com/grid.png"), |id| {
            assert_eq!(id, "sp-r");
            Ok(request.clone())
        });
        let task = static_prompt(
            "",
            &TaskFacts {
                images: &told,
                ..facts("", "")
            },
        );
        assert!(task.contains(issue::MATCH_RULE), "{task}");
        assert!(task.contains("- https://example.com/grid.png"), "{task}");
        assert_eq!(match_brief(&item("no image"), |_| Ok(request.clone())), "");
        let unread = match_brief(&item("x"), |_| Err("store down".into()));
        assert!(unread.contains(issue::MATCH_RULE) && unread.contains("store down"));
        assert!(!told.contains("Linked source pages"), "{told}");
    }

    #[test_id(t3exszt)]
    #[test]
    fn a_builder_reads_the_source_pages_its_images_issue_links_beside_them() {
        let page = "https://github.com/o/r/blob/design/system/docs/c.html";
        let request = serde_json::json!({
            "id": "sp-r",
            "external_ref": "github:o/r#8",
            "description": format!("![grid](https://example.com/grid.png)\n\n[source]({page})"),
        });
        let item = serde_json::json!({
            "id": "sp-a",
            "description": "Match https://example.com/grid.png",
            "metadata": {bead::DRAFTED_BY_KEY: "sp-r"},
        });
        let told = match_brief(&item, |_| Ok(request.clone()));
        assert!(told.contains(&format!("- {page}\n")), "{told}");
    }

    #[test_id(tor8906)]
    #[test]
    fn skuld_and_the_source_check_are_told_the_issue_rule_in_the_same_words() {
        let t = Tokens::default();
        for runes in [
            include_str!("../../spira/runes/skuld.md"),
            include_str!("../../spira/runes/source-check.md"),
        ] {
            let p = render_prompt(runes, &t, None);
            assert!(p.contains(issue::RULE), "{p}");
        }
    }

    #[test_id(tpvk6xi)]
    #[test]
    fn the_source_check_brief_lists_the_observation_row_and_says_when_such_a_line_counts() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("SCRATCH", "s".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/source-check.md"), &t, None);
        for said in [
            "\n    observation: \"<the draft line>\" | <why it is stale and harmless>\n",
            "\n    finding: <text>\n",
            "about another item's state or branch is a dated observation",
            "as an `observation` row, which is not counted, when it would not change what the builder builds",
            "as a `false` premise when it would mislead the builder about what to build",
            "depends on another item's unlanded branch is a failed `acceptance` row",
        ] {
            assert!(p.contains(said), "{said}\n{p}");
        }
        for said in source_check::LEDGER_FORMS
            .iter()
            .chain([&source_check::OBSERVATION_RULE])
        {
            assert!(p.contains(said), "the check's own words: {said}\n{p}");
        }
        assert!(!p.contains("{{"), "{p}");
    }

    #[test_id(t8adjyl)]
    #[test]
    fn the_source_check_brief_and_refusal_say_named_work_is_ordered_first_and_unnamed_still_fails()
    {
        let t = Tokens::default();
        let p = render_prompt(include_str!("../../spira/runes/source-check.md"), &t, None);
        for said in [
            "The work a draft's `Depends:` line names",
            "is ordered before the item",
            "is not failed because the work is unfiled, unlanded or has no ids",
            "unlanded work that the line does not name still fails",
        ] {
            assert!(source_check::OBSERVATION_RULE.contains(said), "{said}");
            assert!(p.contains(said), "{said}\n{p}");
        }
    }

    #[test_id(tkgjf7i)]
    #[test]
    fn skuld_is_told_the_forms_of_the_depends_line_in_the_words_done_refuses_with() {
        let p = render_prompt(
            include_str!("../../spira/runes/skuld.md"),
            &Tokens::default(),
            None,
        );
        assert!(p.contains(depends::FORM_RULE), "{p}");
    }

    #[test_id(thhp0ys)]
    #[test]
    fn the_source_check_brief_ends_a_pass_that_owes_nothing_as_moot_and_asks_no_one() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/source-check.md"), &t, None);
        for said in [
            "\n    work done --delivers \"moot: <request> owes no verdict\"\n",
            "ask no one about it",
            "attach no other request to it",
        ] {
            assert!(p.contains(said), "{said}\n{p}");
        }
    }

    #[test_id(tnl7a0t)]
    #[test]
    fn the_source_check_brief_names_the_verdict_verb_and_its_tools_neither_file_nor_edit() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("SCRATCH", "s".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/source-check.md"), &t, None);
        assert!(
            p.contains("\n    work source-verdict show\n") && !p.contains("{{"),
            "{p}"
        );
        let rune = include_str!("../../spira/runes/source-check.rune");
        let tools: Vec<&str> = rune
            .lines()
            .find_map(|l| l.strip_prefix("RUNE_TOOLS=\"")?.strip_suffix('"'))
            .unwrap_or_default()
            .split(',')
            .collect();
        for needed in [
            "Bash(work source-verdict*)",
            "Bash(work ask*)",
            "Bash(git cat-file -p *)",
        ] {
            assert!(tools.contains(&needed), "{needed}: {tools:?}");
        }
        let barred = [
            "Bash",
            "Edit",
            "Write",
            "work file",
            "work split",
            "work read",
            "bead",
            "steward rule",
        ];
        for tool in &tools {
            assert!(
                !barred.iter().any(|b| tool == b
                    || tool.strip_prefix("Bash(").is_some_and(|c| c.contains(b))),
                "{tool}"
            );
            assert_git_writes_nothing(tool);
        }
    }

    fn assert_git_writes_nothing(tool: &str) {
        let Some(git) = tool.strip_prefix("Bash(git ") else {
            return;
        };
        let verb = git.strip_prefix("-C * ").unwrap_or(git);
        let verb = verb.split_whitespace().next().unwrap_or_default();
        assert!(
            [
                "cat-file",
                "grep",
                "status",
                "ls-tree",
                "for-each-ref",
                "rev-parse"
            ]
            .contains(&verb.trim_end_matches(['*', ')'])),
            "a git verb that can write a file: {tool}"
        );
    }

    fn shipped_rune(name: &str) -> String {
        std::fs::read_to_string(testkit::manifest_dir().join("../spira/runes").join(name))
            .unwrap_or_else(|e| panic!("spira/runes/{name}: {e}"))
    }

    #[test_id(t86who5)]
    #[test]
    fn the_root_cause_brief_leaves_one_five_part_note_and_names_nothing_from_another_repository() {
        let t = Tokens {
            single: vec![
                ("BEAD_ID", "sp-a".into()),
                ("REPO_NAME", "spira".into()),
                ("REPO", "w/sp-a".into()),
                ("LANDING", "local/main".into()),
            ],
            bead: "the brief".into(),
            deadline: "no deadline".into(),
            ..Default::default()
        };
        let p = render_prompt(&shipped_rune("root-cause.md"), &t, None);
        for said in [
            "### Root cause",
            "**Cause**",
            "**Why it worked before**",
            "**Unstick**",
            "**Fix**",
            "**Ruled out**",
            "not found",
            "Under 400 words",
            "work note - < ./report.md",
            "work done --delivers",
            "Read `/proc/<pid>/environ`",
            "`/proc/<pid>/cmdline`",
            "root trace",
            "the brief",
        ] {
            assert!(p.contains(said), "{said}\n{p}");
        }
        for unsaid in ["brain", "scratch.sh", "$SPIRA_RUN", "{{"] {
            assert!(!p.contains(unsaid), "{unsaid}\n{p}");
        }
    }

    // covers: UC-safety-fences-30
    #[test_id(ta6pst6)]
    #[test]
    fn the_root_cause_tools_read_and_admit_nothing_that_acts() {
        let rune = shipped_rune("root-cause.rune");
        let field = |name: &str| -> Vec<String> {
            rune.lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix('=')?.strip_prefix('"'))
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or_default()
                .split(',')
                .map(str::to_string)
                .collect()
        };
        assert!(
            rune.lines().any(|l| l == "RUNE_PERMISSIONS=enforced"),
            "a tool list nothing enforces bars nothing"
        );
        let tools = field("RUNE_TOOLS");
        let denied = field("RUNE_DENIED_TOOLS");
        for needed in [
            "Bash(spira-lc events*)",
            "Bash(git cat-file -p *)",
            "Bash(queue round status*)",
            "Bash(readlink /proc/*/exe)",
        ] {
            assert!(tools.iter().any(|t| t == needed), "{needed}: {tools:?}");
        }
        for tool in &tools {
            assert!(
                tool != "Bash" && tool != "Edit" && tool != "Write",
                "{tool}"
            );
            assert_git_writes_nothing(tool);
        }
        for barred in [
            "cargo build",
            "cargo test -p x",
            "systemctl status x.service",
            "systemctl stop x.service",
            "kill 1",
            "journalctl -u x",
            "sudo ls",
            "ps aux",
            "pgrep x",
            "du -sh /x",
            "curl http://h/x",
            "bead.sh file t",
            "bead.sh amend x",
            "cat /proc/1/environ",
            "cat /proc/1/cmdline",
            "spira-lc hold x",
            "spira-lc unhold x",
            "spira-lc drop-bead x",
            "spira-lc unland x",
            "spira-lc land x",
            "work file t",
            "work submit",
            "queue eject x",
            "queue resubmit x",
            "queue land-local x",
            "queue round open",
            "release activate x",
            "release rollback",
            "batcher pause-set",
            "dwarf direct builder x",
            "test-registry disable --test x",
            "git commit -m x",
            "git push",
            "git log --output=f",
            "git show x",
            "git diff",
            "timeout 25 bash ./x.sh",
            "timeout 25 python3 ./x.py",
            "git -C . update-ref -m \"x rev-parse\" refs/heads/x HEAD",
            "git -C . commit -m \"cat-file -p y\"",
            "work note-on sp-y text",
            "git -C x -c core.pager=sh grep -e x",
        ] {
            assert!(
                !crate::persona_tools_tests::allows(&tools, barred),
                "a barred command is admitted: {barred}"
            );
        }
        // These fit an allowed shape, or a command the agent approves unasked: a deny refuses them.
        for barred in [
            "timeout 25 head -c 100 /proc/1/environ",
            "timeout 25 tail -c 100 /proc/1/cmdline",
            "timeout 25 grep -a x /proc/1/env*",
            "cat /proc/1/environ",
            "cd /proc/1",
            "git grep -e x -Osh",
            "git grep -e x --open-files-in-pager=sh",
            "git log --output=f",
            "git -C x show HEAD",
            "find . -delete",
        ] {
            assert!(
                crate::persona_tools_tests::allows(&denied, barred),
                "a barred command is not denied: {barred}"
            );
        }
        for read in [
            "timeout 25 tail -c 100 /w/run/x.log",
            "readlink /proc/1/exe",
            "git grep -e environment local/main -- a",
            "spira-lc events --stream s --since t --limit 5",
        ] {
            assert!(
                crate::persona_tools_tests::allows(&tools, read)
                    && !crate::persona_tools_tests::allows(&denied, read),
                "a read the remit names is refused: {read}"
            );
        }
        for file in ["environ", "cmdline"] {
            let rule = format!("Read(//proc/**/{file})");
            assert!(denied.contains(&rule), "{rule}: {denied:?}");
        }
    }

    fn shipped(name: &str) -> crate::conf::Rune {
        let vars = shipped_rune(&format!("{name}.rune"))
            .lines()
            .filter_map(|l| l.split_once('='))
            .filter(|(k, _)| k.starts_with("RUNE_"))
            .map(|(k, v)| (k.to_string(), v.trim_matches('"').to_string()))
            .collect();
        crate::conf::Rune::from_vars(name, &vars)
    }

    // covers: UC-safety-fences-30
    #[test_id(t5xpse1)]
    #[test]
    fn a_persona_that_says_it_is_restricted_starts_a_session_that_refuses() {
        for name in ["issue-match", "skuld", "source-check", "steward"] {
            let argv = shipped(name).permission_args(std::path::Path::new("run/scratch/sp-a"));
            assert!(
                argv.windows(2)
                    .any(|w| w == ["--permission-mode", "dontAsk"]),
                "{name}: {argv:?}"
            );
            assert!(
                !argv.iter().any(|a| a == "--dangerously-skip-permissions"),
                "{name}: {argv:?}"
            );
        }
    }

    // covers: UC-safety-fences-30
    #[test_id(t3gzys3)]
    #[test]
    fn the_enforced_judges_admit_their_reads_and_nothing_that_writes() {
        use crate::persona_tools_tests::allows;
        for name in ["issue-match", "skuld", "source-check", "steward"] {
            let rune = shipped(name);
            let tools: Vec<String> = rune.tools.split(',').map(str::to_string).collect();
            let denied: Vec<String> = rune.denied_tools.split(',').map(str::to_string).collect();
            let admits = |c: &str| allows(&tools, c) && !allows(&denied, c);
            for tool in &tools {
                if tool == "Edit(/{{SCRATCH}}/**)" {
                    continue;
                }
                assert!(
                    !["Bash", "Edit", "Write"].contains(&tool.split('(').next().unwrap())
                        || tool.starts_with("Bash("),
                    "{name}: {tool}"
                );
                assert!(
                    !tool.starts_with("Bash(*"),
                    "{name}: a leading wildcard admits any program: {tool}"
                );
            }
            for read in [
                "work show",
                "work note -",
                "work done --delivers \"x\"",
                "work law",
                "work ack am-1 --accept",
                "work logs",
                "git grep -e pattern local/main",
                "git ls-tree local/main",
                "cat a/b",
            ] {
                assert!(
                    admits(read),
                    "{name}: a read the remit names is refused: {read}"
                );
            }
            for barred in [
                "git -C . commit -m \"x show cat-file -p grep -e y\"",
                "git -C x log",
                "git diff",
                "git cat-file -p x --output=f",
                "git grep -e x --output=f",
                "git grep -e x -Osh",
                "git grep -e x --open-files-in-pager=sh",
                "touch x/rule.sh list",
                "work file t",
                "bead.sh file t",
                "steward rule spira",
            ] {
                assert!(
                    !admits(barred),
                    "{name}: a barred command is admitted: {barred}"
                );
            }
            if name == "steward" {
                for read in [
                    "git log --oneline",
                    "git diff a1 b2",
                    "git diff --stat a1 b2",
                ] {
                    assert!(admits(read), "{name}: {read}");
                }
                for barred in [
                    "git diff --output=f a1 b2",
                    "git diff a1 b2 --output f",
                    "git diff -Of a1 b2",
                    "git difftool a1 b2",
                    "git log --output=f",
                ] {
                    assert!(!admits(barred), "{name}: {barred}");
                }
            } else {
                assert!(!admits("git log --oneline"), "{name}");
                assert!(
                    allows(&denied, "git log"),
                    "{name}: the agent runs a read-only git verb unasked unless a deny names it"
                );
                assert!(allows(&denied, "git diff"), "{name}");
            }
        }
    }

    #[test_id(t8eewxr)]
    #[test]
    fn skuld_may_read_a_chains_drafts_and_verdicts_and_judge_none() {
        use crate::persona_tools_tests::allows;
        let rune = shipped("skuld");
        let tools: Vec<String> = rune.tools.split(',').map(str::to_string).collect();
        let denied: Vec<String> = rune.denied_tools.split(',').map(str::to_string).collect();
        let admits = |c: &str| allows(&tools, c) && !allows(&denied, c);
        for read in ["work read sp-nqr0u2", "work source-verdict show sp-4rombl"] {
            assert!(admits(read), "a chain read is refused: {read}");
        }
        for barred in [
            "work source-verdict show",
            "work source-verdict show --part 1 --packet p-1",
            "work source-verdict match",
            "work source-verdict gaps 2",
            "git log -1 --oneline local/main",
        ] {
            assert!(!admits(barred), "a barred command is admitted: {barred}");
        }
    }

    // covers: UC-safety-fences-30
    #[test_id(t8fjh6l)]
    #[test]
    fn an_enforced_rune_can_run_the_statute_command_its_brief_names() {
        use crate::persona_tools_tests::allows;
        let json = r#"{"law-a":"A"}"#;
        for name in [
            "issue-match",
            "root-cause",
            "skuld",
            "source-check",
            "steward",
        ] {
            let rune = shipped(name);
            let reader = statute_reader(rune.enforced, "rel");
            let brief = render_memories(json, "law-", 120000, "", &reader);
            let command = brief
                .lines()
                .find_map(|l| l.strip_prefix("    "))
                .unwrap_or_else(|| panic!("no command: {brief}"))
                .replace("<slug-without-law-prefix>", "a");
            let tools: Vec<String> = rune.tools.split(',').map(str::to_string).collect();
            assert!(allows(&tools, &command), "{name}: {command}");
        }
    }

    #[test_id(tm8r8g8)]
    #[test]
    fn the_match_pass_is_told_the_rule_its_builder_is_told() {
        let p = render_prompt(&shipped_rune("issue-match.md"), &Tokens::default(), None);
        let row = serde_json::json!({"id": "sp-a", "description": "![a](https://x/a.png)", "external_ref": "github:o/r#1"});
        let builder = match_brief(&row, |_| Err("no request".into()));
        for said in [&p, &builder] {
            assert!(said.contains(issue::MATCH_RULE), "{said}");
        }
    }

    #[test_id(tcvut2x)]
    #[test]
    fn the_concierge_brief_says_how_to_call_the_root_cause_persona() {
        let p = render_prompt(&shipped_rune("concierge.md"), &Tokens::default(), None);
        let call = r#"bead.sh file "<title>" --for root-cause --repo <repo> --priority <n> --body-file <brief>"#;
        let paragraph = p
            .split("\n\n")
            .find(|para| para.contains(call))
            .unwrap_or_else(|| panic!("no paragraph names {call}"));
        for said in [
            "cause is not known",
            "mitigat",
            "symptom",
            "timeline",
            "ruled out",
            "`### Root cause`",
        ] {
            assert!(paragraph.contains(said), "{said}\n{paragraph}");
        }
    }

    #[test_id(t3ej6ya)]
    #[test]
    fn the_warden_brief_names_the_hold_verdict_verbs_and_its_allow_list_admits_them() {
        let t = Tokens {
            single: vec![("REPO_NAME", "spira".into()), ("BEAD_ID", "sp-a".into())],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/warden.md"), &t, None);
        assert!(
            p.contains("\n## A held item\n")
                && p.contains("work mender hold read <spec>")
                && p.contains(
                    "work mender hold verdict <spec> split|missing-input|harness|rewrite"
                ),
            "{p}"
        );
        let rune = include_str!("../../spira/runes/warden.rune");
        let tools = rune
            .lines()
            .find_map(|l| l.strip_prefix("RUNE_TOOLS=\"")?.strip_suffix('"'))
            .unwrap_or_default();
        assert!(
            tools.split(',').any(|r| r == "Bash(work mender hold *)"),
            "{tools}"
        );
    }

    #[test_id(tnxp3u2)]
    #[test]
    fn the_mender_brief_gives_a_mender_no_way_to_ask() {
        let mut single = tool_tokens();
        single.push(("NO_BD", no_bd_brief()));
        let t = Tokens {
            single,
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/mender.md"), &t, None);
        for barred in [
            "work ask",
            "work blocked",
            "--class",
            "await-ask",
            "--to operator",
        ] {
            assert!(!p.contains(barred), "{barred}: {p}");
        }
        let flat = p.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("recorded and reported by the machine"), "{p}");
    }

    // Only `work` looks for `--help` before parsing; any other `<tool> * --help` row admits a call that acts.
    #[test_id(tytwlku)]
    #[test]
    fn skuld_runs_help_only_where_help_stops_before_acting() {
        let rune = include_str!("../../spira/runes/skuld.rune");
        let tools = rune
            .lines()
            .find_map(|l| l.strip_prefix("RUNE_TOOLS=\"")?.strip_suffix('"'))
            .unwrap_or_default();
        let rows: std::collections::BTreeSet<&str> = tools
            .split(',')
            .filter(|r| r.ends_with("--help)"))
            .collect();
        let bare = ["work", "testenv", "test-registry"];
        let mut want: Vec<String> = bare.iter().map(|t| format!("Bash({t} --help)")).collect();
        want.push("Bash(work * --help)".into());
        assert_eq!(rows, want.iter().map(String::as_str).collect());
    }

    #[test_id(tyd1z0r)]
    #[test]
    fn skuld_tool_list_admits_the_work_done_command_its_brief_ends_with() {
        let t = Tokens {
            single: vec![
                ("REPO_NAME", "spira".into()),
                ("BEAD_ID", "sp-a".into()),
                ("WIKI_DIR", "wiki".into()),
            ],
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/skuld.md"), &t, None);
        assert!(p.contains("work done --delivers \""), "{p}");
        let tools = include_str!("../../spira/runes/skuld.rune")
            .lines()
            .find_map(|l| l.strip_prefix("RUNE_TOOLS=\"")?.strip_suffix('"'))
            .unwrap_or_default();
        let rows: Vec<&str> = tools
            .split(',')
            .filter(|r| *r == "Bash(work done --delivers *)")
            .collect();
        assert_eq!(rows, ["Bash(work done --delivers *)"], "{tools}");
    }

    #[test_id(thxeezy)]
    #[test]
    fn landing_and_park_by_mode() {
        assert!(
            landing_brief("pr", "spira/sp-a", "main", "svc", "origin/main")
                .contains("opens a pull request against `main`; svc's own CI")
        );
        assert!(landing_brief("hold", "b", "main", "svc", "o/m")
            .starts_with("Spira does not advance svc's `main`"));
        assert!(
            landing_brief("queue.local", "b", "main", "svc", "local/main")
                .ends_with("between your commit and `local/main`")
        );
        let pr = park_brief("pr", "spira/sp-a", "svc", "main");
        assert!(pr.contains("`landing-pass` pushes `spira/sp-a`"));
        assert!(
            pr.contains("\n$REPO_NAME's own CI runs"),
            "dwarf.sh escaped $REPO_NAME in the pr text; kept"
        );
        let push = park_brief("push", "spira/sp-a", "svc", "main");
        assert!(push.contains("svc lands by `push`"));
        assert!(push.ends_with("none of it needs you."));
    }

    #[test_id(t5xjfvn)]
    #[test]
    fn fixture_brief_is_truthful_about_what_exists() {
        let none = fixture_brief(None, "spira/testdb.sh", 0);
        assert!(none.starts_with("This repository has no shared test fixture"));
        let f = FixtureInfo {
            name: "dwarvespa".into(),
            dir: "d".into(),
            baseline: "b".into(),
            bin: String::new(),
            started_service: "0".into(),
            mode: "embedded".into(),
            server_init_hash: String::new(),
        };
        let e = fixture_brief(Some(&f), "spira/testdb.sh", 1234);
        assert!(e.contains("`TESTDB_NAME=dwarvespa`"));
        assert!(e.contains("spending the 1234ms"));
        assert!(e.contains("embedded Dolt engine"));
        let s = fixture_brief(
            Some(&FixtureInfo {
                mode: "server".into(),
                ..f
            }),
            "spira/testdb.sh",
            1,
        );
        assert!(s.contains("private Dolt sql-server"));
        for text in [&none, &e, &s] {
            assert!(
                !text.contains("dolt-beads-test"),
                "no shared test server in the brief"
            );
        }
    }

    // covers: UC-dwarf-execution-07
    #[test_id(tdd1dsm)]
    #[test]
    fn resume_slain_deadline_renderers() {
        assert_eq!(resume_brief("b", "w", "0", "x"), "");
        assert_eq!(resume_brief("b", "w", "?", "x"), "");
        let r = resume_brief("spira/sp-a", "w", "2", "  abc one\n  def two");
        assert!(
            r.starts_with("## Prior work on this branch\n\n`spira/sp-a` carries **2** commit(s)")
        );
        assert!(r.contains("```\n  abc one\n  def two\n```"));
        assert_eq!(
            slain_brief("sp-a — the work", "1", "origin/main", "", "", "l"),
            ""
        );
        let s = slain_brief(
            "sp-a: wip — salvaged at slay (operator stop)",
            "3",
            "origin/main",
            "2026-09-28 10:00:00 +0000",
            "",
            "run/sp-a.log",
        );
        assert!(s.contains("slain at 2026-09-28 10:00:00 +0000 (operator stop)"));
        assert!(
            s.contains("beyond `origin/main`; the last"),
            "an empty diffstat adds no stray parentheses"
        );
        let s2 = slain_brief(
            "sp-a: wip — salvaged at slay (x)",
            "3",
            "o/m",
            "",
            " 2 files changed",
            "l",
        );
        assert!(
            s2.contains("slain at unknown time (x)") && s2.contains("`o/m` ( 2 files changed);")
        );
        let dl = deadline_brief(Some(1_000_600), 1_000_000, Some("10:00:00 UTC".into()));
        assert!(
            dl.starts_with("**This session is killed at 10:00:00 UTC — 600 seconds from now.**")
        );
        assert!(dl.ends_with("    echo $(( 1000600 + $(cat \"$WORK_COMPILE_MARKS/compiled_secs\" 2>/dev/null || echo 0) - $(date +%s) ))"));
        assert!(deadline_brief(Some(5), 0, None).contains("killed at epoch 5 —"));
        assert!(deadline_brief(None, 0, None)
            .starts_with("**This session has no wall-clock deadline.**"));
    }

    // covers: UC-dwarf-execution-07
    #[test_id(t2bnoju)]
    #[test]
    fn a_prompt_rendered_from_every_brief_leaves_no_placeholder_for_the_model() {
        let t = Tokens {
            chain: String::new(),
            single: vec![("BEAD_ID", "sp-a".into()), ("BRANCH", "spira/sp-a".into())],
            bead: "the bead".into(),
            park: park_brief("local/main", "spira/sp-a", "spira", "main"),
            fixture: String::new(),
            deadline: format!(
                "{}\n{}\n{}\n{}",
                deadline_brief(Some(1_000_600), 1_000_000, None),
                resume_brief("spira/sp-a", "w", "2", "abc one"),
                slain_brief(
                    "sp-a: wip — salvaged at slay (stop)",
                    "3",
                    "origin/main",
                    "",
                    "",
                    "l"
                ),
                already_done_brief("origin/main", "sp-a", "w")
            ),
        };
        let p = render_prompt(
            "work {{BEAD_ID}} on {{BRANCH}}\n{{BEAD}}\n{{PARK}}\n{{FIXTURE}}{{DEADLINE}}",
            &t,
            None,
        );
        assert!(!p.contains("{{"), "{p}");
        for part in [
            "Prior work on this branch",
            "slain at",
            "killed at epoch 1000600",
            "work superseded-by",
        ] {
            assert!(p.contains(part), "{part} missing from {p}");
        }
    }

    #[test_id(t0d8wj3)]
    #[test]
    fn the_warden_brief_renders_with_every_placeholder_filled_and_offers_no_suites_tool() {
        let mut single = tool_tokens();
        single.extend([
            ("BEAD_ID", "sp-a".to_string()),
            ("BRANCH", "spira/sp-a".to_string()),
            ("REPO", "w/sp-a".to_string()),
            ("NO_BD", no_bd_brief()),
        ]);
        let t = Tokens {
            single,
            bead: "the bead".into(),
            park: "park".into(),
            deadline: "deadline".into(),
            ..Default::default()
        };
        let p = render_prompt(include_str!("../../spira/runes/warden.md"), &t, None);
        assert!(!p.contains("{{"), "{p}");
        assert!(!p.contains("testenv suites"), "{p}");
    }

    #[test_id(t0hmxw8)]
    #[test]
    fn a_call_on_an_old_incident_gets_a_positive_wall_from_its_own_start() {
        let incident_first_seen = 1_000_000 - 6 * 86_400;
        let call_start = 1_000_000;
        let at = call_deadline(Some(480), call_start);
        assert_eq!(
            at,
            Some(call_start + 480),
            "wall anchors to the call, not to {incident_first_seen}"
        );
        assert_eq!(spent_wall(at, call_start), None);
        assert!(
            spent_wall(call_deadline(Some(480), incident_first_seen), call_start)
                .unwrap()
                .contains("already spent")
        );
        assert!(spent_wall(call_deadline(Some(0), call_start), call_start).is_some());
        assert_eq!(spent_wall(None, call_start), None);
    }

    fn send(actor: &str, at: i64, tip: &str, text: &str) -> SendBack {
        SendBack {
            actor: actor.into(),
            at_epoch: at,
            tip: tip.into(),
            text: text.into(),
        }
    }

    fn amendment(
        id: &str,
        created: i64,
        state: spira_config::amendment::State,
    ) -> spira_config::amendment::Record {
        spira_config::amendment::Record {
            id: id.into(),
            bead: "sp-a".into(),
            amender: "operator".into(),
            text: "reword the commit\nmore".into(),
            created,
            deadline: created + 600,
            state,
        }
    }

    #[test_id(tecc0yu)]
    #[test]
    fn an_eject_brief_leads_with_the_test_location_and_output_and_is_empty_without_one() {
        let d = spira_config::ejection::digest("aaa", &[], "---- t::boom stdout ----\nthread 't::boom' panicked at x/y.rs:7:1:\nit broke\n\nfailures:\n");
        let one = |tip: &str| {
            vec![send(
                "batcher",
                100,
                &spira_config::ejection::parse(tip).tip,
                tip,
            )]
        };
        let b = send_back_brief(&one(&d), &[], &["aaa"]);
        assert!(
            b.starts_with("## Sent back")
                && b.contains("t::boom at x/y.rs:7")
                && b.contains("it broke"),
            "{b}"
        );
        assert!(
            b.contains("`work logs`"),
            "the brief names the reader of the full output: {b}"
        );
        assert_eq!(
            send_back_brief(&one(&d), &[], &["bbb"]),
            "",
            "a red that judged another tip says nothing about this one"
        );
        assert!(
            send_back_brief(&one(&d), &[], &["aaa", "bbb"]).starts_with("## Sent back"),
            "judged before the rebase"
        );
        assert_eq!(send_back_brief(&one(&d), &[], &["ccc", "bbb"]), "");
        assert_eq!(send_back_brief(&one(&d), &[], &["", "bbb"]), "");
        assert_eq!(
            send_back_brief(&[send("batcher", 1, "aaa", "  \n")], &[], &["aaa", "bbb"]),
            ""
        );
    }

    #[test_id(tbnw078)]
    #[test]
    fn a_conflict_at_the_claimed_tip_leads_and_an_older_tips_red_is_only_listed() {
        let sends = [
            send("gate", 100, "A", "workspace-build exit 4\nold detail"),
            send(
                "batcher",
                200,
                "B",
                "Merge conflict: the branch conflicted\n- docs/shared.md",
            ),
        ];
        let b = send_back_brief(&sends, &[], &["B"]);
        let (lead, earlier) = b
            .split_once("### Earlier send-backs")
            .expect("both are told");
        assert!(
            lead.starts_with("## Sent back — the reason, verbatim")
                && lead.contains("Merge conflict: the branch conflicted\n- docs/shared.md"),
            "{b}"
        );
        assert!(!lead.contains("workspace-build"), "{b}");
        assert!(earlier.contains("workspace-build exit 4"), "{b}");
    }

    #[test_id(tdjf7m5)]
    #[test]
    fn a_rework_after_an_accepted_amendment_leads_with_its_reason_and_demotes_the_amendment() {
        let reason = "run both suites:\n- test-spike.sh: 'not ok 2 - a spike bead is in the spike's partition / wanted [1] got [0]'\n- test-sim.sh: 'not ok 1 - x exits 0 in 33s'";
        let am = [amendment(
            "am-1",
            1_000,
            spira_config::amendment::State::Accepted,
        )];
        let b = send_back_brief(&[send("concierge", 2_000, "aaa", reason)], &am, &["aaa"]);
        assert!(b.starts_with("## Sent back — the reason, verbatim"), "{b}");
        assert!(
            b.contains(reason)
                && b.contains("concierge")
                && b.contains(&crate::util::iso_utc(2_000))
                && b.contains("aaa"),
            "{b}"
        );
        assert!(b.contains("newer than every amendment on this bead; it is the task, and the amendments below are history"), "{b}");
        let h = amendment_history_brief(&am);
        assert!(
            h.starts_with("## Amendments — history, already answered")
                && h.contains("am-1")
                && h.contains("accepted")
                && h.contains("reword the commit")
                && !h.contains("more"),
            "{h}"
        );
        let p = static_prompt(
            &b,
            &TaskFacts {
                history: &h,
                ..facts("n", "")
            },
        );
        assert!(p.starts_with("## Sent back — the reason, verbatim"), "{p}");
        assert!(
            p.find("## Notes").unwrap() < p.find("## Amendments — history").unwrap(),
            "{p}"
        );
        let amendments_at = p.find("am-1").unwrap();
        assert!(
            amendments_at > p.find(reason).unwrap(),
            "the amendment is read after the send-back"
        );
        assert!(
            !send_back_brief(&[send("concierge", 500, "aaa", reason)], &am, &["aaa"])
                .contains("newer than every amendment")
        );
    }

    #[test_id(tmfuuqb)]
    #[test]
    fn every_sender_renders_through_one_section_newest_first() {
        let d = spira_config::ejection::digest(
            "aaa",
            &[],
            "---- t::boom stdout ----\nboom\n\nfailures:\n",
        );
        let sends = [
            send("batcher", 100, "aaa", &d),
            send("operator", 300, "aaa", "operator says no\nsecond line"),
            send("sift", 200, "aaa", "Sift sent this back\n- [no-rebase] x"),
        ];
        let b = send_back_brief(&sends, &[], &["aaa"]);
        assert!(
            b.contains("By operator") && b.contains("operator says no\nsecond line"),
            "{b}"
        );
        let earlier = b.split("### Earlier send-backs").nth(1).unwrap();
        assert!(
            earlier.find("sift").unwrap() < earlier.find("batcher").unwrap(),
            "{earlier}"
        );
        assert!(
            !earlier.contains("second line") && earlier.contains("Sift sent this back"),
            "{earlier}"
        );
        assert!(!b.contains("newer than every amendment"));
        let other = [
            send("operator", 300, "zzz", "elsewhere"),
            send("sift", 200, "aaa", "mine"),
        ];
        let b = send_back_brief(&other, &[], &["aaa"]);
        assert!(
            b.contains("By sift") && !b.contains("elsewhere"),
            "a red on another tip is not the lead: {b}"
        );
    }

    #[test_id(twt4grz)]
    #[test]
    fn pending_amendments_are_not_history() {
        let am = [amendment(
            "am-p",
            1,
            spira_config::amendment::State::Pending,
        )];
        assert_eq!(amendment_history_brief(&am), "");
        assert_eq!(amendment_history_brief(&[]), "");
        let d = amendment_history_brief(&[
            amendment(
                "am-d",
                1,
                spira_config::amendment::State::Declined("no".into()),
            ),
            am[0].clone(),
        ]);
        assert!(
            d.contains("am-d") && d.contains("declined (no)") && !d.contains("am-p"),
            "{d}"
        );
    }

    #[test_id(twv9zuj)]
    #[test]
    fn an_item_with_no_note_adds_no_notes_section() {
        assert_eq!(item_brief("sp-x", "", " ", 5, 100), "");
        let s = item_brief("sp-x", "d", "", 5, 100);
        assert!(s.contains("d") && !s.contains("## Notes"), "{s}");
    }

    #[test_id(tzlp4o7)]
    #[test]
    fn a_withheld_rune_loses_the_notes_section_and_keeps_what_follows() {
        let body = "t\nNOTES\nsecret\nCHILDREN\nsp-c";
        assert_eq!(without_notes(body), "t\nCHILDREN\nsp-c");
        assert_eq!(without_notes("t\nNOTES\nsecret"), "t\n");
    }

    // test-brief-notes.sh T6: BEAD_BODY is passed through bound_bead_notes.
    #[test_id(treboyn)]
    #[test]
    fn bead_body_is_bounded() {
        let mut body = String::from("sp-a · incident\n\nNOTES\n");
        for i in 1..=8 {
            body.push_str(&format!(
                "Recurrence {i} at 2026-09-2{i}T00:00:00Z.\nsomething\n"
            ));
        }
        body.push_str("LABELS: spira\n");
        let b = bound_bead_notes(&body, 5, 8000);
        assert!(b.contains("[3 earlier recurrence notes omitted — recurrences 1..3]"));
        assert!(
            !b.contains("Recurrence 3 at")
                && b.contains("Recurrence 4 at")
                && b.ends_with("LABELS: spira\n")
        );
        let plain = "sp-a\nNOTES\n".to_string() + &"n".repeat(50);
        let t = bound_bead_notes(&plain, 5, 10);
        assert!(t.contains("[notes truncated to the last 10 characters]\nnnnnnnnnnn"));
        assert_eq!(bound_bead_notes("no notes here", 5, 1), "no notes here");
    }

    #[test_id(t2jiyww)]
    #[test]
    fn overlays_whole_section_append_and_absent() {
        let d = tmpdir("ov");
        let runes = d.join("builder.md");
        std::fs::write(
            &runes,
            "# Builder\n## Tests\nrelease tests\nmore\n## Finishing\n{{DEADLINE}}\n\n",
        )
        .unwrap();
        let ov = d.join("overlay");
        std::fs::create_dir_all(ov.join("blocks")).unwrap();
        let (c, logs) = runes_with_overlays("builder", &runes, &ov);
        assert_eq!(
            c,
            "# Builder\n## Tests\nrelease tests\nmore\n## Finishing\n{{DEADLINE}}"
        );
        assert!(logs.is_empty());
        std::fs::write(ov.join("builder.Tests.md"), "## Tests\nmine\n").unwrap();
        std::fs::write(ov.join("builder.No_Such.md"), "## No Such\nx\n").unwrap();
        std::fs::write(ov.join("builder.append.md"), "APPENDED\n").unwrap();
        let (c, logs) = runes_with_overlays("builder", &runes, &ov);
        assert_eq!(
            c,
            "# Builder\n## Tests\nmine\n## Finishing\n{{DEADLINE}}\n\nAPPENDED"
        );
        assert!(logs
            .iter()
            .any(|l| l.contains("names a section (## No Such) absent from")
                && l.ends_with("— ignored")));
        assert!(logs
            .iter()
            .any(|l| l.starts_with("runes section '## Tests' overlaid by")));
        std::fs::write(ov.join("builder.md"), "WHOLE\n").unwrap();
        let (c, logs) = runes_with_overlays("builder", &runes, &ov);
        assert_eq!(c, "WHOLE");
        assert!(logs[0].starts_with("brief replaced whole-file by"));
        std::fs::write(ov.join("blocks/PARK.md"), "my park\n").unwrap();
        let (p, l) = block_overlay(&ov, "PARK", "builtin".into());
        assert_eq!((p.as_str(), l.is_some()), ("my park", true));
        let (f, l) = block_overlay(&ov, "DEADLINE", "builtin\n".into());
        assert_eq!((f.as_str(), l), ("builtin", None));
    }

    #[test_id(tsuuesg)]
    #[test]
    fn substitution_is_literal_and_ordered() {
        let t = Tokens {
            chain: String::new(),
            single: vec![("BEAD_ID", "sp-a".into()), ("DB", "d&b|x\\y".into())],
            bead: "body with {{PARK}} & more".into(),
            park: "PARK!".into(),
            fixture: "FX".into(),
            deadline: "DL".into(),
        };
        let p = render_prompt("id {{BEAD_ID}} db {{DB}}\n{{BEAD}}\n{{PARK}}\n{{FIXTURE}}{{FIXTURE}}\n{{DEADLINE}}{{DEADLINE}}{{UNKNOWN}}", &t, None);
        // BEAD first, so a {{PARK}} inside the bead body is the first occurrence (as before).
        assert_eq!(p, "id sp-a db d&b|x\\y\nbody with PARK! & more\n{{PARK}}\nFX{{FIXTURE}}\nDL{{DEADLINE}}{{UNKNOWN}}");
    }

    #[test_id(t7jvmzx)]
    #[test]
    fn the_shipped_groomer_splits_operations_into_system_and_finishing_into_task() {
        let (sys, task) = split(
            "LAW",
            &render_prompt(
                include_str!("../../spira/runes/groomer.md"),
                &Tokens::default(),
                None,
            ),
        );
        assert!(sys.contains("Four operations, one refusal") && sys.contains("MUST NOT do"));
        assert!(task.contains("finish the trigger bead"));
        assert!(
            !task.contains("Memories in force") && !task.contains("Four operations, one refusal")
        );
    }

    #[test_id(tbsc0hu)]
    #[test]
    fn thrash_banner_lands_in_the_task_half() {
        let b = thrash_banner("2", "Bash: cargo test");
        let p = render_prompt(
            "persona\n<!-- task -->\n## The bead\nx",
            &Tokens::default(),
            Some(&b),
        );
        let (sys, task) = split("S", &p);
        assert!(!sys.contains("STICKING POINT"));
        assert!(task.starts_with("STICKING POINT (2 consecutive thrash(es), nothing committed since): Bash: cargo test\n"));
        assert!(task.find("STICKING POINT").unwrap() < task.find("## The bead").unwrap());
        let p2 = render_prompt("no marker", &Tokens::default(), Some(&b));
        assert!(p2.starts_with("STICKING POINT") && p2.ends_with("\n\nno marker"));
    }

    #[test_id(tac339s)]
    #[test]
    fn split_layers() {
        let (s, t) = split(
            "LAW",
            "persona\n<!-- task -->\ntask body\n<!-- task -->\nmore",
        );
        assert_eq!(s, "# Memories in force\n\nLAW\n\n---\n\npersona\n");
        assert_eq!(t, "task body\n<!-- task -->\nmore");
        let (s, t) = split("LAW", "everything");
        assert_eq!(s, "# Memories in force\n\nLAW\n\n---\n\n");
        assert_eq!(t, "everything");
    }

    #[test_id(tf0cieh)]
    #[test]
    fn memories_core_and_index() {
        let j = r#"{"law-b":" B text ","law-a":"A text","sop-x":"X","other":"no","law-c":7}"#;
        let m = render_memories(j, "law-,sop-", 120000, "law-a", "h/rule.sh show");
        assert!(
            m.starts_with("## law-a\n\nA text\n\n\n## Statutes in force"),
            "{m}"
        );
        assert!(m.contains("    h/rule.sh show <slug-without-law-prefix>\nlaw-b"));
        assert!(m.ends_with("    sop show <slug-without-sop-prefix>\nsop-x"));
        assert!(!m.contains("other"));
        let tight = render_memories(j, "law-", 5, "law-a", "h");
        assert!(
            tight.starts_with("## Statutes in force") && tight.contains("law-a\nlaw-b"),
            "over budget falls back to the index"
        );
        assert_eq!(render_memories("garbage", "law-", 1, "", "h"), "");
    }

    #[test_id(trrlgls)]
    #[test]
    fn missing_core_names_unresolved_slugs() {
        let j = r#"{"law-a":"A","sop-x":"X"}"#;
        assert_eq!(missing_core(j, "law-", "law-a, law-gone"), vec!["law-gone"]);
        assert_eq!(
            missing_core(j, "law-", "sop-x"),
            vec!["sop-x"],
            "outside the prefixes it never renders"
        );
        assert!(
            missing_core(j, "law-", "law-a").is_empty() && missing_core(j, "law-", "").is_empty()
        );
        assert!(missing_core("garbage", "law-", "law-a").is_empty());
        assert!(
            missing_core("{}", "law-", "law-a").is_empty(),
            "a namespace with no memories has nothing to have renamed"
        );
        assert!(missing_core(r#"{"sop-x":"X"}"#, "law-", "law-a").is_empty());
    }

    #[test_id(tn9dexe)]
    #[test]
    fn with_local_core_appends_and_handles_empties() {
        assert_eq!(with_local_core("", ""), "");
        assert_eq!(with_local_core("law-a", ""), "law-a");
        assert_eq!(with_local_core("", "law-local"), "law-local");
        assert_eq!(
            with_local_core("law-a,law-b", "law-local"),
            "law-a,law-b,law-local"
        );
        assert_eq!(
            with_local_core(" law-a ", " law-local "),
            "law-a,law-local",
            "trims each side"
        );
    }

    #[test_id(tr8f0c9)]
    #[test]
    fn local_core_slug_renders_in_full_and_a_missing_one_refuses() {
        let j = r#"{"law-a":"A text","law-local":"Local text"}"#;
        let merged = with_local_core("law-a", "law-local");
        assert!(
            missing_core(j, "law-", &merged).is_empty(),
            "both slugs resolve"
        );
        let rendered = render_memories(j, "law-", 120000, &merged, "h");
        assert!(
            rendered.contains("## law-local\n\nLocal text"),
            "{rendered}"
        );

        let merged_missing = with_local_core("law-a", "law-gone-local");
        assert_eq!(
            missing_core(j, "law-", &merged_missing),
            vec!["law-gone-local"],
            "a SPIRA_STATUTE_CORE_LOCAL slug the database lacks refuses exactly like any other missing core slug"
        );
    }

    // covers: UC-dwarf-execution-07
    #[test_id(t02oipo)]
    #[test]
    fn close_and_already_done_blocks() {
        let composed = format!(
            "{}{}",
            already_done_brief("origin/main", "sp-a", "w"),
            rebase_brief("b", "o/m", "w", "")
        );
        assert!(!composed.contains("Before you close: rebase"), "{composed}");
        let on = already_done_brief("origin/main", "sp-a", "w");
        assert!(on.contains("-n ${SPIRA_VERDICT_WINDOW:-400} origin/main | grep"));
        assert!(
            on.contains("work superseded-by <successor-id>") && !on.contains("bd "),
            "{on}"
        );
        assert!(rebase_brief("b", "o/m", "w", "").contains("conflicts in: unknown"));
        assert!(dirty_brief(&["a".into(), "b c".into()]).contains("```\n  a\n  b c\n```"));
        assert_eq!(dirty_brief(&[]), "");
    }

    #[test_id(tinw4ms)]
    #[test]
    fn the_tool_placeholders_are_work_verbs() {
        for (k, v) in tool_tokens() {
            assert!(v.starts_with("work "), "{{{{{k}}}}} is {v:?}");
        }
    }

    #[test_id(tjhx9y2)]
    #[test]
    fn the_bd_detector_sees_a_raw_command_and_spares_prose() {
        let raw_bd =
            regex::Regex::new(r"(?m)(^|[^A-Za-z0-9_./-])bd\s+(-C\b|[a-z][a-z-]*)").unwrap();
        assert!(raw_bd.is_match("    bd -C /db note sp-a \"x\""));
        assert!(raw_bd.is_match("run `bd show <id>` first"));
        assert!(!raw_bd.is_match("that one asked `bd` a question"));
        assert!(!raw_bd.is_match("work note \"x\""));
    }
}
