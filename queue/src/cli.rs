//! Argument parsing (DESIGN.md §2.1). Errors are usage errors: exit 2 with the message.

use std::path::PathBuf;

/// Where a text or member list comes from: argv (legacy callers) or a file / stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Text {
    None,
    Arg(String),
    File(PathBuf),
    Stdin,
}

impl Text {
    pub fn is_none(&self) -> bool {
        matches!(self, Text::None)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    Submit {
        branch: String,
        repo: Option<String>,
    },
    Protect {
        repo: Option<String>,
    },
    Stats,
    /// `backfill-carriers [--apply]`: names the carrier of each member of an integration already open.
    BackfillCarriers {
        apply: bool,
    },
    Flush {
        repo: Option<String>,
    },
    Step {
        repo: String,
    },
    /// `verdict <repo>`: settle the repository's CI result (DESIGN-verdict.md).
    Verdict {
        repo: String,
    },
    /// `step --all`: every queue-mode repository (queue-step-all.md).
    StepAll,
    Eject {
        id: String,
        repo: Option<String>,
        reason: Text,
        suites: String,
        red: bool,
        harness_fault: bool,
        conflict: bool,
        dry_run: bool,
    },
    Abandon {
        repo: Option<String>,
        reason: Text,
        dry_run: bool,
    },
    /// `batch open` and its alias `open-batch`.
    OpenBatch {
        repo: Option<String>,
        members: Text,
        skip_pregate: bool,
        dry_run: bool,
        replace: bool,
        reason: Text,
        head: Option<String>,
        body: Text,
        name: Option<String>,
        lease_token: Option<String>,
        owner: Option<String>,
    },
    /// `batch sweep --repo <r>`: settle what a crashed `batch open` left.
    BatchSweep {
        repo: Option<String>,
    },
    /// `batch show --repo <r>`: the open batch's record, as `key=value` lines; nothing when none.
    /// `--ended <n>`: the newest `n` ended forge batches instead, each record followed by a blank line.
    BatchShow {
        repo: Option<String>,
        ended: Option<usize>,
    },
    Claim {
        repo: Option<String>,
        reason: Text,
        force: bool,
    },
    Release {
        repo: Option<String>,
    },
    /// `resubmit <id> --tip <40-hex> --by concierge --reason <why>`: re-tip a REWORK bead held manual, a READY one, or a SUBMITTED one moved by hand.
    Resubmit {
        id: String,
        repo: Option<String>,
        tip: String,
        by: String,
        reason: Text,
        evidence: Text,
        evidence_tip: String,
    },
    /// `absolve <id> --by concierge --reason <why> --evidence <checks> --evidence-tip <tip>`: withdraw a red recorded against the bead's tip that was not the tree's fault.
    Absolve {
        id: String,
        repo: Option<String>,
        by: String,
        reason: Text,
        evidence: Text,
        evidence_tip: String,
    },
    /// `settle-landed <id> [<repo>] --by <actor> --evidence-tip <sha>`: a SUBMITTED or CERTIFIED bead whose tip is already on the landing ref becomes LANDED.
    SettleLanded {
        id: String,
        repo: Option<String>,
        by: String,
        evidence_tip: String,
    },
    /// `rework <id> --by <actor> --reason <evidence>`: send a SUBMITTED/CERTIFIED bead outside any round to REWORK.
    Rework {
        id: String,
        repo: Option<String>,
        by: String,
        reason: Text,
    },
    /// `forced-suites <id> [--clear --by concierge --reason <why>]`: show, or drop, the suites an eject forces on the bead's recertification.
    ForcedSuites {
        id: String,
        repo: Option<String>,
        clear: bool,
        by: String,
        reason: Text,
    },
    /// `regate --bead <id> --by <actor> --reason <why>`: drop the branch's gate back-off so the next landing walk gates it.
    Regate {
        id: String,
        repo: Option<String>,
        by: String,
        reason: Text,
    },
    LandLocal {
        repo: Option<String>,
        head: String,
        members: Text,
        worktree: Option<PathBuf>,
    },
    HandLand {
        id: String,
        repo: Option<String>,
        tip: String,
        by: String,
        reason: Text,
        evidence: Text,
        evidence_tip: String,
        evidence_full_suite: bool,
        round: Option<String>,
        dry_run: bool,
        worktree: Option<PathBuf>,
    },
    Revert {
        id: String,
        repo: Option<String>,
        by: String,
        reason: Text,
        round: Option<String>,
        tip: Option<String>,
        dry_run: bool,
    },
    Publish {
        repo: Option<String>,
    },
    PublishSettle {
        repo: Option<String>,
    },
    ToForge {
        repo: Option<String>,
    },
    ToLocal {
        repo: Option<String>,
    },
    ModeSwitch {
        repo: String,
        mode: String,
    },
    RollbackLocal {
        repo: Option<String>,
    },
    /// `activate-landed [<repo>]`: activate the landing ref's release when `current` is behind it.
    ActivateLanded {
        repo: Option<String>,
    },
    /// `rebase-waiting [<repo>]`: rebase every waiting bead onto the landing ref.
    RebaseWaiting {
        repo: Option<String>,
    },
    Round(Round),
    Help,
}

/// `--carried <blocker> --evidence <text>`: the caller's claim that the running release carries
/// a blocker whose row names no commit to judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Carried {
    pub dep: String,
    pub evidence: String,
}

/// `round <verb>`: the shared round lifecycle (ops/round.rs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Round {
    Open {
        by: String,
        repo: Option<String>,
        members: Text,
        name: Option<String>,
        worktree: Option<PathBuf>,
        carried: Vec<Carried>,
    },
    Certify {
        by: String,
        batch: String,
        repo: Option<String>,
        attest: Option<String>,
        ran: Option<String>,
        rehead: Option<String>,
        host_only: bool,
        lease_token: Option<String>,
    },
    Eject {
        by: String,
        batch: String,
        id: String,
        repo: Option<String>,
        reason: Text,
        suites: String,
        red: bool,
        harness_fault: bool,
        rebuild: bool,
        with: String,
        lease_token: Option<String>,
    },
    Land {
        by: String,
        batch: String,
        repo: Option<String>,
        lease_token: Option<String>,
    },
    Abandon {
        by: String,
        batch: String,
        repo: Option<String>,
        reason: Text,
        lease_token: Option<String>,
        /// One word for the `.result` cause `abandoned:<word>`; `hand` when none is given.
        cause: String,
    },
    /// Remove the unheld certify lock of every ended or unrecorded batch of one repository, or all.
    SweepLocks {
        repo: Option<String>,
        all: bool,
    },
    /// Stops cutting for the repo until its owner starts it again; a landing does not lift it.
    Stop {
        repo: Option<String>,
        by: String,
        reason: Text,
        until: String,
    },
    /// Lifts the owned stop of cutting.
    Start {
        repo: Option<String>,
        by: String,
        reason: Text,
    },
    PassStart {
        batch: String,
        repo: Option<String>,
        resume: bool,
    },
    SuitesStarted {
        batch: String,
        repo: Option<String>,
    },
    Failed {
        batch: String,
        repo: Option<String>,
        suite: String,
    },
    /// A red whose unreached rerun was red is asked of a mender again: its settled row reopens.
    Reask {
        batch: String,
        repo: Option<String>,
        suite: String,
    },
    /// A mender's outcome for one failure (`mended|return|environment|flaky|unsure|unreached`), or `triage-ended`.
    Mend {
        outcome: String,
        batch: String,
        suite: String,
        repo: Option<String>,
        tips: String,
        checked: String,
        reason: Text,
        by: String,
        evidence: Text,
        evidence_tip: String,
        members: Text,
    },
    PassVerdict {
        batch: String,
        repo: Option<String>,
        verdict: String,
        red_suites: String,
        suites_s: u64,
        build_s: u64,
        reason: Text,
    },
    Status {
        repo: Option<String>,
    },
    /// Assemble the next round behind the open one and run the fences on it.
    Stage {
        by: String,
        repo: Option<String>,
        members: Text,
        name: Option<String>,
        worktree: Option<PathBuf>,
        carried: Vec<Carried>,
    },
    /// The staged round's own VM pass, once the round it waits behind is green.
    StageTest {
        by: String,
        repo: Option<String>,
    },
    /// The round it waited behind landed: cut the staged round, reusing its pass when the tree matches.
    Promote {
        by: String,
        repo: Option<String>,
    },
    Discard {
        by: String,
        repo: Option<String>,
        reason: Text,
    },
}

pub const USAGE: &str = "usage: queue submit <branch> [<repo>] | queue protect [<repo>] | queue stats | queue backfill-carriers [--apply] | queue flush [<repo>] | queue step <repo> | queue step --all | queue verdict <repo> | queue eject <id> [--reason <text>] [--harness-fault] [--conflict] [--dry-run] [<repo>] | queue abandon [<repo>] --reason <text> [--dry-run] | queue batch open [--repo <repo>] [--members <id[@tip]>,...] [--head <sha> --body-file <path|->] [--name <id> [--lease-token <t>]] [--owner <who>] [--skip-pregate] [--dry-run] [--replace --reason <why>] (alias: open-batch [<repo>]) | queue batch sweep --repo <repo> | queue batch show --repo <repo> [--ended <n>] | queue claim [<repo>] --reason <text> [--force] | queue release [<repo>] | queue resubmit <id> [<repo>] --tip <40-hex> --by concierge --reason <why> | queue rework <id> [<repo>] --by <concierge|operator> --reason <evidence> | queue absolve <id> [<repo>] --by <concierge|operator> --reason <why> --evidence <checks> --evidence-tip <tip> | queue settle-landed <id> [<repo>] --by <actor> --evidence-tip <sha> | queue forced-suites <id> [<repo>] [--clear --by <concierge|operator> --reason <why>] | queue regate --bead <id> [--repo <repo>] --by <batcher|concierge|operator> --reason <why> | queue land-local [<repo>] --head <sha> --members <id:tip[,id:tip...]> | queue hand-land <id> [<repo>] --tip <40-hex> --by <actor> --reason <why> --evidence <checks> --evidence-tip <tip> [--evidence-full-suite] --round <wait|subvert> [--worktree <dir>] [--dry-run] | queue revert <id> [<repo>] --by <batcher|concierge|operator> --reason <evidence> --round <wait|subvert> [--tip <40-hex>] [--dry-run] | queue publish [<repo>] | queue publish-settle [<repo>] | queue to-forge [<repo>] | queue to-local [<repo>] | queue mode-switch <repo> <queue.forge|queue.local> | queue rollback-local [<repo>] | queue activate-landed [<repo>] | queue rebase-waiting [<repo>] | queue round open [<repo>] --by <actor> --members <id[:tip],...> [--name <n>] [--worktree <dir>] [--carried <blocker> --evidence <text>]... | queue round certify <batch> [<repo>] --by <actor> [--attest <head> --ran <n>] [--rehead <head>] [--place host] [--lease-token <t>] | queue round eject <batch> <id> [<repo>] --by <actor> --reason <text> [--suites <csv>] [--red] [--harness-fault] [--no-rebuild] [--with <id>[,<id>...]] [--lease-token <t>] | queue round land <batch> [<repo>] --by <actor> [--lease-token <t>] | queue round abandon <batch> [<repo>] --by <actor> --reason <text> [--cause <word>] [--lease-token <t>] | queue round sweep-locks [--repo <repo> | --all] | queue round pass-start <batch> [<repo>] [--resume] | queue round suites-started <batch> [<repo>] | queue round failed <batch> [<repo>] --suite <name> | queue round mended <batch> <failure> [<repo>] --tips <id:tip,...> --checked <crate:x|suite:y,...> [--reason <text>] [--by <concierge|operator> --evidence <checks> --evidence-tip <tip>] | queue round return <batch> <failure> [<repo>] --members <id,...> --reason <text> | queue round environment|flaky|unsure <batch> <failure> [<repo>] --reason <text> | queue round triage-ended <batch> <failure> [<repo>] | queue round pass-verdict <batch> [<repo>] --verdict <green|red|incomplete> [--red-suites <csv>] [--suites-s <n>] [--build-s <n>] [--reason <text>] | queue round stop [<repo>] --by <owner> --reason <text> --until <condition> | queue round start [<repo>] --by <owner> --reason <text> | queue round status [<repo>] (round=open|none and rounds=<n>, 0 when none, say whether a round is in progress; phase= is the head round's batch state, which reads opened before the first certify and again between an eject and the re-certify) | queue round stage [<repo>] --by <actor> --members <id[:tip],...> [--name <n>] [--worktree <dir>] [--carried <blocker> --evidence <text>]... | queue round stage-test [<repo>] --by <actor> | queue round promote [<repo>] --by <actor> | queue round discard [<repo>] --by <actor> --reason <text>";

/// A usage error: the message queue.sh printed (without trailing newline) and exit 2.
#[derive(Debug, PartialEq, Eq)]
pub struct Usage(pub String);

/// One option-parsing walk: `--k v` and `--k=v`, flags, and positionals.
struct Walk<'a> {
    cmd: &'a str,
    args: &'a [String],
    i: usize,
}

enum Tok<'a> {
    Opt(&'a str, Option<String>),
    Pos(&'a str),
}

impl<'a> Walk<'a> {
    fn next(&mut self) -> Option<Tok<'a>> {
        let a = self.args.get(self.i)?;
        self.i += 1;
        if let Some(rest) = a.strip_prefix("--") {
            if let Some((k, v)) = rest.split_once('=') {
                return Some(Tok::Opt(k, Some(v.to_string())));
            }
            return Some(Tok::Opt(rest, None));
        }
        if a.starts_with('-') && a.len() > 1 {
            return Some(Tok::Opt(a.as_str(), None));
        }
        Some(Tok::Pos(a.as_str()))
    }

    /// The value of an option: inline (`--k=v`) or the next argument (empty if none, as
    /// `shift; x="${1:-}"` did).
    fn value(&mut self, inline: Option<String>) -> String {
        if let Some(v) = inline {
            return v;
        }
        let v = self.args.get(self.i).cloned().unwrap_or_default();
        self.i += 1;
        v
    }

    fn unknown(&self, name: &str) -> Usage {
        let shown = if name.starts_with('-') {
            name.to_string()
        } else {
            format!("--{name}")
        };
        Usage(format!("queue {}: unknown option: {shown}", self.cmd))
    }
}

fn text_file(v: String) -> Text {
    if v == "-" {
        Text::Stdin
    } else {
        Text::File(PathBuf::from(v))
    }
}

fn reason_opt(w: &mut Walk, k: &str, inline: Option<String>, reason: &mut Text) -> bool {
    match k {
        "reason" => {
            *reason = Text::Arg(w.value(inline));
            true
        }
        "reason-file" => {
            *reason = text_file(w.value(inline));
            true
        }
        _ => false,
    }
}

fn members_opt(w: &mut Walk, k: &str, inline: Option<String>, members: &mut Text) -> bool {
    match k {
        "members" => {
            *members = Text::Arg(w.value(inline));
            true
        }
        "members-file" => {
            *members = text_file(w.value(inline));
            true
        }
        _ => false,
    }
}

/// Subcommands whose only argument is an optional repo, refusing any option.
fn repo_only(cmd: &str, args: &[String]) -> Result<Option<String>, Usage> {
    let mut w = Walk { cmd, args, i: 0 };
    let mut repo = None;
    while let Some(t) = w.next() {
        match t {
            Tok::Opt(k, _) => return Err(w.unknown(k)),
            Tok::Pos(p) => repo = Some(p.to_string()),
        }
    }
    Ok(repo)
}

/// `batch open` (`cmd`) and the alias `open-batch` it replaced, whose flags it keeps.
fn parse_batch_open(cmd: &str, args: &[String]) -> Result<Cmd, Usage> {
    let mut w = Walk { cmd, args, i: 0 };
    let (mut repo, mut members, mut skip_pregate, mut dry_run, mut replace, mut reason) =
        (None, Text::None, false, false, false, Text::None);
    let (mut head, mut body, mut name, mut lease_token, mut owner) =
        (None, Text::None, None, None, None);
    while let Some(t) = w.next() {
        match t {
            Tok::Opt(k, v) if members_opt(&mut w, k, v.clone(), &mut members) => {}
            Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
            Tok::Opt("replace", None) => replace = true,
            Tok::Opt("skip-pregate", None) => skip_pregate = true,
            Tok::Opt("dry-run", None) => dry_run = true,
            Tok::Opt("repo", v) => repo = Some(w.value(v)),
            Tok::Opt("head", v) => head = Some(w.value(v)),
            Tok::Opt("body-file", v) => body = text_file(w.value(v)),
            Tok::Opt("name", v) => name = Some(w.value(v)),
            Tok::Opt("lease-token", v) => lease_token = Some(w.value(v)),
            Tok::Opt("owner", v) => owner = Some(w.value(v)),
            Tok::Opt(k, _) => return Err(w.unknown(k)),
            Tok::Pos(p) => repo = Some(p.to_string()),
        }
    }
    if lease_token.is_some() && name.is_none() {
        return Err(Usage(format!(
            "queue {cmd}: --lease-token needs --name: the lease is on the batch it names"
        )));
    }
    if head.is_some() && members.is_none() {
        return Err(Usage(format!("queue {cmd}: --head needs --members: the head is the merge of exactly the members named")));
    }
    Ok(Cmd::OpenBatch {
        repo,
        members,
        skip_pregate,
        dry_run,
        replace,
        reason,
        head,
        body,
        name,
        lease_token,
        owner,
    })
}

/// The round verbs a lease guards: each takes `--lease-token`, and no other verb does.
const LEASED_VERBS: [&str; 4] = ["certify", "eject", "land", "abandon"];

/// The round verbs that write round events: each names who is acting on the round.
const ACTED_VERBS: [&str; 9] = [
    "open",
    "certify",
    "eject",
    "land",
    "abandon",
    "stage",
    "stage-test",
    "promote",
    "discard",
];

fn parse_round(args: &[String]) -> Result<Round, Usage> {
    let Some(verb) = args.first() else {
        return Err(Usage(USAGE.into()));
    };
    let label = format!("round {verb}");
    let mut w = Walk {
        cmd: &label,
        args: &args[1..],
        i: 0,
    };
    let (mut members, mut reason) = (Text::None, Text::None);
    let (mut name, mut worktree, mut attest, mut ran) = (None, None, None, None);
    let mut rehead = None;
    let mut host_only = false;
    let mut lease_token = None;
    let (mut suites, mut red, mut harness_fault, mut rebuild, mut resume) =
        (String::new(), false, false, true, false);
    let mut with = String::new();
    let (mut verdict, mut red_suites, mut suites_s, mut build_s) =
        (String::new(), String::new(), None, None);
    let mut suite = None;
    let (mut tips, mut checked) = (String::new(), String::new());
    let (mut by, mut evidence, mut evidence_tip) = (String::new(), Text::None, String::new());
    let mut until = String::new();
    let (mut cause, mut repo_opt, mut all) = (None, None, false);
    let mut pos: Vec<String> = Vec::new();
    let mut claims: Vec<(String, Option<String>)> = Vec::new();
    let claiming = matches!(verb.as_str(), "open" | "stage");
    while let Some(t) = w.next() {
        match t {
            Tok::Opt("carried", v) if claiming => claims.push((w.value(v), None)),
            Tok::Opt("evidence", v) if claiming => {
                let said = w.value(v);
                match claims.last_mut() {
                    Some((_, e @ None)) => *e = Some(said),
                    _ => {
                        return Err(Usage(format!(
                            "queue {label}: --evidence follows the --carried <blocker> it supports"
                        )))
                    }
                }
            }
            Tok::Opt(k, v) if members_opt(&mut w, k, v.clone(), &mut members) => {}
            Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
            Tok::Opt("name", v) => name = Some(w.value(v)),
            Tok::Opt("worktree", v) => worktree = Some(PathBuf::from(w.value(v))),
            Tok::Opt("attest", v) => attest = Some(w.value(v)),
            Tok::Opt("ran", v) => ran = Some(w.value(v)),
            Tok::Opt("rehead", v) => rehead = Some(w.value(v)),
            Tok::Opt("place", v) if verb == "certify" => match w.value(v).as_str() {
                "host" => host_only = true,
                other => {
                    return Err(Usage(format!(
                        "queue {label}: --place takes `host`, not {other:?}"
                    )))
                }
            },
            Tok::Opt("lease-token", v) if LEASED_VERBS.contains(&verb.as_str()) => {
                lease_token = Some(w.value(v))
            }
            Tok::Opt("suites", v) => suites = w.value(v),
            Tok::Opt("suite", v) => suite = Some(w.value(v)),
            Tok::Opt("tips", v) => tips = w.value(v),
            Tok::Opt("checked", v) => checked = w.value(v),
            Tok::Opt("by", v)
                if matches!(verb.as_str(), "mended" | "stop" | "start")
                    || ACTED_VERBS.contains(&verb.as_str()) =>
            {
                by = w.value(v)
            }
            Tok::Opt("until", v) if verb == "stop" => until = w.value(v),
            Tok::Opt("evidence", v) if verb == "mended" => evidence = Text::Arg(w.value(v)),
            Tok::Opt("evidence-tip", v) if verb == "mended" => evidence_tip = w.value(v),
            Tok::Opt("with", v) => with = w.value(v),
            Tok::Opt("verdict", v) => verdict = w.value(v),
            Tok::Opt("red-suites", v) => red_suites = w.value(v),
            Tok::Opt("suites-s", v) => suites_s = Some(w.value(v)),
            Tok::Opt("build-s", v) => build_s = Some(w.value(v)),
            Tok::Opt("red", None) => red = true,
            Tok::Opt("resume", None) => resume = true,
            Tok::Opt("harness-fault", None) => harness_fault = true,
            Tok::Opt("no-rebuild", None) => rebuild = false,
            Tok::Opt("cause", v) if verb == "abandon" => cause = Some(w.value(v)),
            Tok::Opt("repo", v) if verb == "sweep-locks" => repo_opt = Some(w.value(v)),
            Tok::Opt("all", None) if verb == "sweep-locks" => all = true,
            Tok::Opt(k, _) => return Err(w.unknown(k)),
            Tok::Pos(p) => pos.push(p.to_string()),
        }
    }
    let need = |what: &str, v: Option<String>| {
        v.ok_or_else(|| Usage(format!("queue round {verb}: {what} required")))
    };
    if ACTED_VERBS.contains(&verb.as_str()) && !spira_otel::rounds::ACTORS.contains(&by.as_str()) {
        return Err(Usage(format!(
            "queue round {verb}: --by {} is required — who is acting on the round",
            spira_otel::rounds::ACTORS.join("|")
        )));
    }
    let carried = claims
        .into_iter()
        .map(|(dep, evidence)| {
            match evidence.filter(|e| !e.trim().is_empty()) {
                Some(evidence) if !dep.trim().is_empty() => Ok(Carried { dep, evidence }),
                _ => Err(Usage(format!(
                    "queue {label}: --carried <blocker> needs --evidence <what shows the release carries it>"
                ))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut pos = pos.into_iter();
    match verb.as_str() {
        "open" => {
            if matches!(&members, Text::None) {
                return Err(Usage("queue round open: --members is required".into()));
            }
            Ok(Round::Open {
                by,
                repo: pos.next(),
                members,
                name,
                worktree,
                carried,
            })
        }
        "certify" => Ok(Round::Certify {
            by,
            batch: need("batch id", pos.next())?,
            repo: pos.next(),
            attest,
            ran,
            rehead,
            host_only,
            lease_token,
        }),
        "eject" => Ok(Round::Eject {
            by,
            batch: need("batch id", pos.next())?,
            id: need("bead id", pos.next())?,
            repo: pos.next(),
            reason,
            suites,
            red,
            harness_fault,
            rebuild,
            with,
            lease_token,
        }),
        "land" => Ok(Round::Land {
            by,
            batch: need("batch id", pos.next())?,
            repo: pos.next(),
            lease_token,
        }),
        "abandon" => Ok(Round::Abandon {
            by,
            batch: need("batch id", pos.next())?,
            repo: pos.next(),
            reason,
            lease_token,
            cause: cause.unwrap_or_else(|| "hand".into()),
        }),
        "sweep-locks" => {
            if all == repo_opt.is_some() || pos.next().is_some() {
                return Err(Usage(
                    "queue round sweep-locks: give exactly one of --repo <repo> or --all".into(),
                ));
            }
            Ok(Round::SweepLocks {
                repo: repo_opt,
                all,
            })
        }
        "pass-start" => Ok(Round::PassStart {
            batch: need("batch id", pos.next())?,
            repo: pos.next(),
            resume,
        }),
        "suites-started" => Ok(Round::SuitesStarted {
            batch: need("batch id", pos.next())?,
            repo: pos.next(),
        }),
        "failed" => Ok(Round::Failed {
            batch: need("batch id", pos.next())?,
            repo: pos.next(),
            suite: need("--suite", suite)?,
        }),
        "reask" => Ok(Round::Reask {
            batch: need("batch id", pos.next())?,
            repo: pos.next(),
            suite: need("--suite", suite)?,
        }),
        "mended" | "return" | "environment" | "flaky" | "unsure" | "unreached" | "triage-ended" => {
            Ok(Round::Mend {
                outcome: verb.clone(),
                batch: need("batch id", pos.next())?,
                suite: need("failure (the suite name)", pos.next())?,
                repo: pos.next(),
                tips,
                checked,
                reason,
                by,
                evidence,
                evidence_tip,
                members,
            })
        }
        "pass-verdict" => {
            if !["green", "red", "incomplete"].contains(&verdict.as_str()) {
                return Err(Usage(
                    "queue round pass-verdict: --verdict green|red|incomplete is required".into(),
                ));
            }
            let secs = |what: &str, v: Option<String>| match v {
                None => Ok(0),
                Some(s) => s.parse::<u64>().map_err(|_| {
                    Usage(format!(
                        "queue round pass-verdict: {what} must be a whole number of seconds"
                    ))
                }),
            };
            Ok(Round::PassVerdict {
                batch: need("batch id", pos.next())?,
                repo: pos.next(),
                verdict,
                red_suites,
                suites_s: secs("--suites-s", suites_s)?,
                build_s: secs("--build-s", build_s)?,
                reason,
            })
        }
        "stop" => {
            for (flag, empty) in [
                ("--by", by.is_empty()),
                ("--reason", matches!(&reason, Text::None)),
                ("--until", until.is_empty()),
            ] {
                if empty {
                    return Err(Usage(format!("queue round stop: {flag} is required")));
                }
            }
            Ok(Round::Stop {
                repo: pos.next(),
                by,
                reason,
                until,
            })
        }
        "start" => {
            for (flag, empty) in [
                ("--by", by.is_empty()),
                ("--reason", matches!(&reason, Text::None)),
            ] {
                if empty {
                    return Err(Usage(format!("queue round start: {flag} is required")));
                }
            }
            Ok(Round::Start {
                repo: pos.next(),
                by,
                reason,
            })
        }
        "status" => Ok(Round::Status { repo: pos.next() }),
        "stage" => {
            if matches!(&members, Text::None) {
                return Err(Usage("queue round stage: --members is required".into()));
            }
            Ok(Round::Stage {
                by,
                repo: pos.next(),
                members,
                name,
                worktree,
                carried,
            })
        }
        "stage-test" => Ok(Round::StageTest {
            by,
            repo: pos.next(),
        }),
        "promote" => Ok(Round::Promote {
            by,
            repo: pos.next(),
        }),
        "discard" => Ok(Round::Discard {
            by,
            repo: pos.next(),
            reason,
        }),
        _ => Err(Usage(USAGE.into())),
    }
}

type Parse = fn(&[String]) -> Result<Cmd, Usage>;

/// Answered by `main` before a parse, so it has no row below.
pub const CHECK_CONFIG: &str = "check-config";

const VERBS: &[(&str, Parse)] = &[
    ("help", |_| Ok(Cmd::Help)),
    ("submit", |args| {
        let branch =
            pos(args, 0).ok_or_else(|| Usage("queue submit: branch name required".into()))?;
        Ok(Cmd::Submit {
            branch,
            repo: pos(args, 1),
        })
    }),
    // protect/flush/step took their first positional and ignored the rest.
    ("protect", |args| Ok(Cmd::Protect { repo: pos(args, 0) })),
    ("stats", |_| Ok(Cmd::Stats)),
    ("backfill-carriers", |args| {
        let mut w = Walk {
            cmd: "backfill-carriers",
            args,
            i: 0,
        };
        let mut apply = false;
        while let Some(t) = w.next() {
            match t {
                Tok::Opt("apply", None) => apply = true,
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => {
                    return Err(Usage(format!(
                        "queue backfill-carriers: unexpected argument: {p}"
                    )))
                }
            }
        }
        Ok(Cmd::BackfillCarriers { apply })
    }),
    ("flush", |args| Ok(Cmd::Flush { repo: pos(args, 0) })),
    ("step", |args| {
        let repo = pos(args, 0).ok_or_else(|| Usage("queue step: repo required".into()))?;
        if repo == "--all" {
            if args.len() > 1 {
                return Err(Usage("queue step: --all takes no repository".into()));
            }
            return Ok(Cmd::StepAll);
        }
        if repo.starts_with("--") {
            return Err(Usage(format!("queue step: unknown option: {repo}")));
        }
        Ok(Cmd::Step { repo })
    }),
    ("verdict", |args| {
        let repo = pos(args, 0).ok_or_else(|| Usage("queue verdict: repo required".into()))?;
        if repo.starts_with('-') || args.len() > 1 {
            return Err(Usage("queue verdict: takes exactly one repository".into()));
        }
        Ok(Cmd::Verdict { repo })
    }),
    ("eject", |args| {
        let id = pos(args, 0).ok_or_else(|| Usage("queue eject: bead id required".into()))?;
        let mut w = Walk {
            cmd: "eject",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut reason, mut suites, mut red, mut harness_fault, mut dry_run) =
            (None, Text::None, String::new(), false, false, false);
        let mut conflict = false;
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("suites", v) => suites = w.value(v),
                Tok::Opt("red", None) => red = true,
                Tok::Opt("harness-fault", None) => harness_fault = true,
                Tok::Opt("conflict", None) => conflict = true,
                Tok::Opt("dry-run", None) => dry_run = true,
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        Ok(Cmd::Eject {
            id,
            repo,
            reason,
            suites,
            red,
            harness_fault,
            conflict,
            dry_run,
        })
    }),
    ("abandon", |args| {
        let mut w = Walk {
            cmd: "abandon",
            args,
            i: 0,
        };
        let (mut repo, mut reason, mut dry_run) = (None, Text::None, false);
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("dry-run", None) => dry_run = true,
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        Ok(Cmd::Abandon {
            repo,
            reason,
            dry_run,
        })
    }),
    ("open-batch", |args| parse_batch_open("open-batch", args)),
    ("batch", |args| match args.first().map(String::as_str) {
        Some("open") => parse_batch_open("batch open", &args[1..]),
        Some(verb @ ("sweep" | "show")) => {
            let label = format!("batch {verb}");
            let mut w = Walk {
                cmd: &label,
                args: &args[1..],
                i: 0,
            };
            let mut repo = None;
            let mut ended = None;
            while let Some(t) = w.next() {
                match t {
                    Tok::Opt("repo", v) => repo = Some(w.value(v)),
                    Tok::Opt("ended", v) if verb == "show" => {
                        let n = w.value(v);
                        ended = Some(n.parse::<usize>().map_err(|_| {
                            Usage(format!(
                                "queue batch show: --ended takes a count, not {n:?}"
                            ))
                        })?);
                    }
                    Tok::Opt(k, _) => return Err(w.unknown(k)),
                    Tok::Pos(p) => repo = Some(p.to_string()),
                }
            }
            Ok(match verb {
                "sweep" => Cmd::BatchSweep { repo },
                _ => Cmd::BatchShow { repo, ended },
            })
        }
        _ => Err(Usage(USAGE.into())),
    }),
    ("claim", |args| {
        let mut w = Walk {
            cmd: "claim",
            args,
            i: 0,
        };
        let (mut repo, mut reason, mut force) = (None, Text::None, false);
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("force", None) => force = true,
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        Ok(Cmd::Claim {
            repo,
            reason,
            force,
        })
    }),
    ("release", |args| {
        Ok(Cmd::Release {
            repo: repo_only("release", args)?,
        })
    }),
    ("resubmit", |args| {
        let id = pos(args, 0).ok_or_else(|| Usage("queue resubmit: bead id required".into()))?;
        let mut w = Walk {
            cmd: "resubmit",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut tip, mut by, mut reason) =
            (None, String::new(), String::new(), Text::None);
        let (mut evidence, mut evidence_tip) = (Text::None, String::new());
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("evidence", v) => evidence = Text::Arg(w.value(v)),
                Tok::Opt("evidence-file", v) => evidence = text_file(w.value(v)),
                Tok::Opt("evidence-tip", v) => evidence_tip = w.value(v),
                Tok::Opt("tip", v) => tip = w.value(v),
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        if tip.is_empty() {
            return Err(Usage("queue resubmit: --tip is required".into()));
        }
        if by.is_empty() {
            return Err(Usage("queue resubmit: --by is required".into()));
        }
        Ok(Cmd::Resubmit {
            id,
            repo,
            tip,
            by,
            reason,
            evidence,
            evidence_tip,
        })
    }),
    ("absolve", |args| {
        let id = pos(args, 0).ok_or_else(|| Usage("queue absolve: bead id required".into()))?;
        let mut w = Walk {
            cmd: "absolve",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut by, mut reason) = (None, String::new(), Text::None);
        let (mut evidence, mut evidence_tip) = (Text::None, String::new());
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("evidence", v) => evidence = Text::Arg(w.value(v)),
                Tok::Opt("evidence-file", v) => evidence = text_file(w.value(v)),
                Tok::Opt("evidence-tip", v) => evidence_tip = w.value(v),
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        if by.is_empty() {
            return Err(Usage("queue absolve: --by is required".into()));
        }
        Ok(Cmd::Absolve {
            id,
            repo,
            by,
            reason,
            evidence,
            evidence_tip,
        })
    }),
    ("settle-landed", |args| {
        let id =
            pos(args, 0).ok_or_else(|| Usage("queue settle-landed: bead id required".into()))?;
        let mut w = Walk {
            cmd: "settle-landed",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut by, mut evidence_tip) = (None, String::new(), String::new());
        while let Some(t) = w.next() {
            match t {
                Tok::Opt("evidence-tip", v) => evidence_tip = w.value(v),
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        if by.is_empty() {
            return Err(Usage("queue settle-landed: --by is required".into()));
        }
        if evidence_tip.is_empty() {
            return Err(Usage(
                "queue settle-landed: --evidence-tip is required".into(),
            ));
        }
        Ok(Cmd::SettleLanded {
            id,
            repo,
            by,
            evidence_tip,
        })
    }),
    ("forced-suites", |args| {
        let id =
            pos(args, 0).ok_or_else(|| Usage("queue forced-suites: bead id required".into()))?;
        let mut w = Walk {
            cmd: "forced-suites",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut by, mut reason, mut clear) = (None, String::new(), Text::None, false);
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("clear", _) => clear = true,
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        if clear && by.is_empty() {
            return Err(Usage(
                "queue forced-suites: --by is required with --clear".into(),
            ));
        }
        Ok(Cmd::ForcedSuites {
            id,
            repo,
            clear,
            by,
            reason,
        })
    }),
    ("regate", |args| {
        let mut w = Walk {
            cmd: "regate",
            args,
            i: 0,
        };
        let (mut id, mut repo, mut by, mut reason) =
            (String::new(), None, String::new(), Text::None);
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("bead", v) => id = w.value(v),
                Tok::Opt("repo", v) => repo = Some(w.value(v)),
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => {
                    return Err(Usage(format!(
                        "queue regate: unexpected argument '{p}' — name the bead with --bead <id>"
                    )))
                }
            }
        }
        if id.is_empty() {
            return Err(Usage("queue regate: --bead is required".into()));
        }
        if by.is_empty() {
            return Err(Usage("queue regate: --by is required".into()));
        }
        Ok(Cmd::Regate {
            id,
            repo,
            by,
            reason,
        })
    }),
    ("rework", |args| {
        let id = pos(args, 0).ok_or_else(|| Usage("queue rework: bead id required".into()))?;
        let mut w = Walk {
            cmd: "rework",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut by, mut reason) = (None, String::new(), Text::None);
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        if by.is_empty() {
            return Err(Usage("queue rework: --by is required".into()));
        }
        Ok(Cmd::Rework {
            id,
            repo,
            by,
            reason,
        })
    }),
    ("land-local", |args| {
        let mut w = Walk {
            cmd: "land-local",
            args,
            i: 0,
        };
        let (mut repo, mut head, mut members, mut worktree) =
            (None, String::new(), Text::None, None);
        while let Some(t) = w.next() {
            match t {
                Tok::Opt("head", v) => head = w.value(v),
                Tok::Opt(k, v) if members_opt(&mut w, k, v.clone(), &mut members) => {}
                Tok::Opt("worktree", v) => worktree = Some(PathBuf::from(w.value(v))),
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        if head.is_empty() {
            return Err(Usage("queue land-local: --head is required".into()));
        }
        if matches!(&members, Text::None) || matches!(&members, Text::Arg(s) if s.is_empty()) {
            return Err(Usage("queue land-local: --members is required".into()));
        }
        Ok(Cmd::LandLocal {
            repo,
            head,
            members,
            worktree,
        })
    }),
    ("hand-land", |args| {
        let id = pos(args, 0).ok_or_else(|| Usage("queue hand-land: bead id required".into()))?;
        let mut w = Walk {
            cmd: "hand-land",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut tip, mut by, mut reason) =
            (None, String::new(), String::new(), Text::None);
        let (mut evidence, mut evidence_tip) = (Text::None, String::new());
        let (mut round, mut dry_run, mut worktree) = (None, false, None);
        let mut evidence_full_suite = false;
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("evidence-full-suite", _) => evidence_full_suite = true,
                Tok::Opt("evidence", v) => evidence = Text::Arg(w.value(v)),
                Tok::Opt("evidence-file", v) => evidence = text_file(w.value(v)),
                Tok::Opt("evidence-tip", v) => evidence_tip = w.value(v),
                Tok::Opt("tip", v) => tip = w.value(v),
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt("round", v) => round = Some(w.value(v)),
                Tok::Opt("worktree", v) => worktree = Some(PathBuf::from(w.value(v))),
                Tok::Opt("dry-run", _) => dry_run = true,
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        for (word, v) in [("--tip", &tip), ("--by", &by)] {
            if v.is_empty() {
                return Err(Usage(format!("queue hand-land: {word} is required")));
            }
        }
        if let Some(r) = &round {
            if crate::ops::hand_land::Policy::parse(r).is_none() {
                return Err(Usage(format!(
                    "queue hand-land: --round {r:?}: want wait or subvert"
                )));
            }
        }
        Ok(Cmd::HandLand {
            id,
            repo,
            tip,
            by,
            reason,
            evidence,
            evidence_tip,
            evidence_full_suite,
            round,
            dry_run,
            worktree,
        })
    }),
    ("revert", |args| {
        let id = pos(args, 0).ok_or_else(|| Usage("queue revert: bead id required".into()))?;
        let mut w = Walk {
            cmd: "revert",
            args: &args[1..],
            i: 0,
        };
        let (mut repo, mut by, mut reason, mut tip) = (None, String::new(), Text::None, None);
        let (mut round, mut dry_run) = (None, false);
        while let Some(t) = w.next() {
            match t {
                Tok::Opt(k, v) if reason_opt(&mut w, k, v.clone(), &mut reason) => {}
                Tok::Opt("tip", v) => tip = Some(w.value(v)),
                Tok::Opt("by", v) => by = w.value(v),
                Tok::Opt("round", v) => round = Some(w.value(v)),
                Tok::Opt("dry-run", _) => dry_run = true,
                Tok::Opt(k, _) => return Err(w.unknown(k)),
                Tok::Pos(p) => repo = Some(p.to_string()),
            }
        }
        if by.is_empty() {
            return Err(Usage("queue revert: --by is required".into()));
        }
        if let Some(r) = &round {
            if crate::ops::hand_land::Policy::parse(r).is_none() {
                return Err(Usage(format!(
                    "queue revert: --round {r:?}: want wait or subvert"
                )));
            }
        }
        Ok(Cmd::Revert {
            id,
            repo,
            by,
            reason,
            round,
            tip,
            dry_run,
        })
    }),
    ("publish", |args| {
        Ok(Cmd::Publish {
            repo: repo_only("publish", args)?,
        })
    }),
    ("publish-settle", |args| {
        Ok(Cmd::PublishSettle {
            repo: repo_only("publish-settle", args)?,
        })
    }),
    ("to-forge", |args| {
        Ok(Cmd::ToForge {
            repo: repo_only("to-forge", args)?,
        })
    }),
    ("mode-switch", |args| {
        match (pos(args, 0), pos(args, 1), pos(args, 2)) {
            (Some(repo), Some(mode), None) => Ok(Cmd::ModeSwitch { repo, mode }),
            _ => Err(Usage(
                "queue mode-switch: usage: mode-switch <repo> <queue.forge|queue.local>".into(),
            )),
        }
    }),
    ("to-local", |args| {
        Ok(Cmd::ToLocal {
            repo: repo_only("to-local", args)?,
        })
    }),
    // rollback-local took `${1:-home}` and nothing else.
    ("rollback-local", |args| {
        Ok(Cmd::RollbackLocal { repo: pos(args, 0) })
    }),
    ("activate-landed", |args| {
        Ok(Cmd::ActivateLanded { repo: pos(args, 0) })
    }),
    ("rebase-waiting", |args| {
        Ok(Cmd::RebaseWaiting { repo: pos(args, 0) })
    }),
    ("round", |args| parse_round(args).map(Cmd::Round)),
];

/// Every top-level verb `queue` dispatches.
pub fn verbs() -> impl Iterator<Item = &'static str> {
    std::iter::once(CHECK_CONFIG).chain(spira_config::verbs::names(VERBS))
}

fn pos(args: &[String], i: usize) -> Option<String> {
    args.get(i).filter(|s| !s.is_empty()).cloned()
}

pub fn parse(argv: &[String]) -> Result<Cmd, Usage> {
    let Some(sub) = argv.first() else {
        return Err(Usage(USAGE.into()));
    };
    if matches!(sub.as_str(), "-h" | "--help") {
        return Ok(Cmd::Help);
    }
    match spira_config::verbs::find(VERBS, sub) {
        Some(parse) => parse(&argv[1..]),
        None => Err(Usage(USAGE.into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(s: &[&str]) -> Result<Cmd, Usage> {
        parse(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    /// `bare`, with `--by batcher` added to a round verb that needs an actor and names none.
    fn p(s: &[&str]) -> Result<Cmd, Usage> {
        let mut v: Vec<String> = s.iter().map(|x| x.to_string()).collect();
        if v.first().is_some_and(|a| a == "round")
            && v.get(1).is_some_and(|x| ACTED_VERBS.contains(&x.as_str()))
            && !v.iter().any(|a| a == "--by")
        {
            v.extend(["--by".to_string(), "batcher".to_string()]);
        }
        parse(&v)
    }

    #[test_id(tv7f4ys)]
    #[test]
    fn usage_names_the_binary_that_ships() {
        assert!(USAGE.starts_with("usage: queue submit "), "{USAGE}");
    }

    #[test_id(tomw608)]
    #[test]
    fn unknown_subcommand_is_usage() {
        assert_eq!(p(&["nope"]), Err(Usage(USAGE.into())));
        assert_eq!(p(&[]), Err(Usage(USAGE.into())));
    }

    #[test_id(td82qoh)]
    #[test]
    fn submit_needs_a_branch() {
        assert_eq!(
            p(&["submit"]),
            Err(Usage("queue submit: branch name required".into()))
        );
        assert_eq!(
            p(&["submit", "spira/sp-a", "spira"]),
            Ok(Cmd::Submit {
                branch: "spira/sp-a".into(),
                repo: Some("spira".into())
            })
        );
    }

    #[test_id(tm50z8g)]
    #[test]
    fn eject_reason_in_both_spellings_and_red() {
        let c = p(&["eject", "sp-a", "--reason=r1", "--red", "spira"]).unwrap();
        assert_eq!(
            c,
            Cmd::Eject {
                id: "sp-a".into(),
                repo: Some("spira".into()),
                reason: Text::Arg("r1".into()),
                suites: String::new(),
                red: true,
                harness_fault: false,
                conflict: false,
                dry_run: false
            }
        );
        let c = p(&["eject", "sp-a", "--reason-file", "-", "--suites", "t.sh"]).unwrap();
        assert!(
            matches!(c, Cmd::Eject { reason: Text::Stdin, ref suites, .. } if suites == "t.sh")
        );
        assert_eq!(
            p(&["eject", "sp-a", "--bogus"]),
            Err(Usage("queue eject: unknown option: --bogus".into()))
        );
        assert_eq!(
            p(&["eject"]),
            Err(Usage("queue eject: bead id required".into()))
        );
    }

    #[test_id(tsywpj9)]
    #[test]
    fn land_local_requires_head_and_members() {
        assert_eq!(
            p(&["land-local", "spira", "--members", "a:1"]),
            Err(Usage("queue land-local: --head is required".into()))
        );
        assert_eq!(
            p(&["land-local", "--head", "x"]),
            Err(Usage("queue land-local: --members is required".into()))
        );
        let c = p(&[
            "land-local",
            "spira",
            "--head",
            "abc",
            "--members-file",
            "tmp/m",
            "--worktree",
            "w",
        ])
        .unwrap();
        assert_eq!(
            c,
            Cmd::LandLocal {
                repo: Some("spira".into()),
                head: "abc".into(),
                members: Text::File("tmp/m".into()),
                worktree: Some("w".into())
            }
        );
    }

    #[test_id(tsfc3t0)]
    #[test]
    fn the_round_takes_no_ask_wait_by_verb_or_by_flag() {
        assert!(p(&["round", "await-ask", "b1", "test-x.sh"]).is_err());
        assert!(p(&["round", "mended", "b1", "test-x.sh", "--ask=a1"]).is_err());
        assert!(p(&["round", "mended", "b1", "test-x.sh"]).is_ok());
    }

    #[test_id(tne5xi3)]
    #[test]
    fn round_verbs_parse_their_positionals_and_options() {
        let c = p(&[
            "round",
            "open",
            "spira",
            "--members",
            "a:1,b",
            "--name",
            "r1",
            "--worktree",
            "w",
        ])
        .unwrap();
        assert_eq!(
            c,
            Cmd::Round(Round::Open {
                carried: vec![],
                by: "batcher".into(),
                repo: Some("spira".into()),
                members: Text::Arg("a:1,b".into()),
                name: Some("r1".into()),
                worktree: Some("w".into())
            })
        );
        let c = p(&[
            "round",
            "eject",
            "b1",
            "sp-a",
            "--reason=r",
            "--no-rebuild",
            "--suites",
            "t.sh",
        ])
        .unwrap();
        assert!(
            matches!(c, Cmd::Round(Round::Eject { ref batch, ref id, rebuild: false, ref suites, .. }) if batch == "b1" && id == "sp-a" && suites == "t.sh")
        );
        let c = p(&[
            "round",
            "mended",
            "b1",
            "test-x.sh",
            "spira",
            "--tips",
            "sp-a:t2",
            "--checked",
            "crate:queue",
        ])
        .unwrap();
        assert!(
            matches!(c, Cmd::Round(Round::Mend { ref outcome, ref suite, ref tips, .. }) if outcome == "mended" && suite == "test-x.sh" && tips == "sp-a:t2")
        );
        assert!(
            p(&["round", "flaky", "b1"]).is_err(),
            "an outcome names its failure"
        );
        assert_eq!(
            p(&["round", "land", "b1"]),
            Ok(Cmd::Round(Round::Land {
                by: "batcher".into(),
                batch: "b1".into(),
                repo: None,
                lease_token: None
            }))
        );
        assert_eq!(
            p(&["round", "land", "b1", "spira", "--lease-token", "9-0"]),
            Ok(Cmd::Round(Round::Land {
                by: "batcher".into(),
                batch: "b1".into(),
                repo: Some("spira".into()),
                lease_token: Some("9-0".into())
            }))
        );
        assert!(
            p(&["round", "pass-start", "b1", "--lease-token", "9-0"]).is_err(),
            "only the leased verbs take a lease token"
        );
        assert_eq!(
            p(&["round", "status"]),
            Ok(Cmd::Round(Round::Status { repo: None }))
        );
        assert_eq!(
            p(&["round", "pass-start", "b1"]),
            Ok(Cmd::Round(Round::PassStart {
                batch: "b1".into(),
                repo: None,
                resume: false
            }))
        );
        assert_eq!(
            p(&["round", "failed", "b1", "--suite", "test-x.sh"]),
            Ok(Cmd::Round(Round::Failed {
                batch: "b1".into(),
                repo: None,
                suite: "test-x.sh".into()
            }))
        );
        assert_eq!(
            p(&["round", "reask", "b1", "--suite", "unit-tests"]),
            Ok(Cmd::Round(Round::Reask {
                batch: "b1".into(),
                repo: None,
                suite: "unit-tests".into()
            }))
        );
        assert!(
            p(&["round", "failed", "b1"]).is_err(),
            "a failure names its suite"
        );
        assert_eq!(
            p(&["round", "suites-started", "b1", "spira"]),
            Ok(Cmd::Round(Round::SuitesStarted {
                batch: "b1".into(),
                repo: Some("spira".into())
            }))
        );
        let c = p(&[
            "round",
            "pass-verdict",
            "b1",
            "--verdict",
            "red",
            "--red-suites",
            "t.sh",
            "--suites-s",
            "90",
            "--build-s=30",
        ])
        .unwrap();
        assert!(
            matches!(c, Cmd::Round(Round::PassVerdict { ref verdict, ref red_suites, suites_s: 90, build_s: 30, .. }) if verdict == "red" && red_suites == "t.sh")
        );
        assert!(
            p(&["round", "pass-verdict", "b1"]).is_err(),
            "a verdict is required"
        );
        assert!(p(&[
            "round",
            "pass-verdict",
            "b1",
            "--verdict",
            "green",
            "--suites-s",
            "x"
        ])
        .is_err());
    }

    #[test_id(tk724k5)]
    #[test]
    fn staged_round_verbs_parse() {
        let c = p(&[
            "round",
            "stage",
            "spira",
            "--members",
            "a:1",
            "--name",
            "r2",
        ])
        .unwrap();
        assert_eq!(
            c,
            Cmd::Round(Round::Stage {
                carried: vec![],
                by: "batcher".into(),
                repo: Some("spira".into()),
                members: Text::Arg("a:1".into()),
                name: Some("r2".into()),
                worktree: None
            })
        );
        assert_eq!(
            p(&["round", "stage"]),
            Err(Usage("queue round stage: --members is required".into()))
        );
        assert_eq!(
            p(&["round", "stage-test"]),
            Ok(Cmd::Round(Round::StageTest {
                by: "batcher".into(),
                repo: None
            }))
        );
        assert_eq!(
            p(&["round", "promote", "spira"]),
            Ok(Cmd::Round(Round::Promote {
                by: "batcher".into(),
                repo: Some("spira".into())
            }))
        );
        assert_eq!(
            p(&["round", "discard", "--reason", "x"]),
            Ok(Cmd::Round(Round::Discard {
                by: "batcher".into(),
                repo: None,
                reason: Text::Arg("x".into())
            }))
        );
    }

    #[test_id(tqs6jhk)]
    #[test]
    fn a_round_verb_that_writes_events_needs_a_known_actor() {
        let want = "queue round eject: --by batcher|concierge|operator is required — who is acting on the round";
        let eject = ["round", "eject", "b1", "sp-a"];
        assert_eq!(bare(&eject), Err(Usage(want.into())));
        assert_eq!(
            bare(&[&eject[..], &["--by", "dwarf"]].concat()),
            Err(Usage(want.into()))
        );
        assert!(bare(&[&eject[..], &["--by", "operator"]].concat()).is_ok());
    }

    #[test_id(tooocgf)]
    #[test]
    fn round_verbs_refuse_what_they_need() {
        assert_eq!(
            p(&["round", "open"]),
            Err(Usage("queue round open: --members is required".into()))
        );
        assert_eq!(
            p(&["round", "certify"]),
            Err(Usage("queue round certify: batch id required".into()))
        );
        assert_eq!(
            p(&["round", "eject", "b1"]),
            Err(Usage("queue round eject: bead id required".into()))
        );
        assert_eq!(
            p(&["round", "land", "b1", "--bogus"]),
            Err(Usage("queue round land: unknown option: --bogus".into()))
        );
        assert_eq!(p(&["round", "nope"]), Err(Usage(USAGE.into())));
        assert_eq!(p(&["round"]), Err(Usage(USAGE.into())));
    }

    #[test_id(tba448x)]
    #[test]
    fn churn_is_not_a_subcommand() {
        assert!(matches!(p(&["churn"]), Err(Usage(_))));
        assert!(!USAGE.contains("churn"));
    }

    #[test_id(tyg4y24)]
    #[test]
    fn repo_only_commands_refuse_options() {
        assert_eq!(
            p(&["publish", "-x"]),
            Err(Usage("queue publish: unknown option: -x".into()))
        );
        assert_eq!(
            p(&["to-forge", "spira"]),
            Ok(Cmd::ToForge {
                repo: Some("spira".into())
            })
        );
        assert_eq!(
            p(&["mode-switch", "spira", "queue.local"]),
            Ok(Cmd::ModeSwitch {
                repo: "spira".into(),
                mode: "queue.local".into()
            })
        );
        assert!(p(&["mode-switch", "spira"]).is_err());
    }

    #[test_id(tihpfma)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        let unknown = Err(Usage(USAGE.into()));
        for v in verbs().filter(|v| *v != CHECK_CONFIG) {
            // A bare `batch` or `round` is refused with the usage too, so each takes a sub-verb.
            let argv: &[&str] = match v {
                "batch" => &["batch", "show"],
                "round" => &["round", "status"],
                _ => &[v],
            };
            assert_ne!(p(argv), unknown, "{v}");
        }
        assert!(verbs().all(|v| v != "no-such-verb"));
        assert_eq!(p(&["no-such-verb"]), Err(Usage(USAGE.into())));
    }
}
