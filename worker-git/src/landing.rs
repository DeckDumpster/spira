//! The runners of `landing`: what its observe reads outside the store, and the requests the
//! `landing` decider asks of git, the forge and mail, which `worker-git` runs. What is decided
//! from the answers is `deciders::landing`.

pub use deciders::landing::*;

fn lc() -> Result<spira_store::lc_call::LcClient, String> {
    Ok(spira_store::lc_call::LcClient::configured()?.within(std::time::Duration::from_secs(5)))
}

fn registry() -> Result<spira_config::repos::Registry, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    Ok(spira_config::repos::Registry::from_env(
        std::env::vars().collect(),
        &home,
    ))
}

fn git(path: &str, args: &[&str], secs: u64) -> Option<String> {
    task_kernel::git::git(std::path::Path::new(path), args, secs).map(|o| o.trim().to_string())
}

fn forge(verb: &str, path: &str, args: &[&str], input: Option<&[u8]>) -> forge::client::Reply {
    forge::client::call(verb, std::path::Path::new(path), args, input)
}

fn leg_of(input: &str, effect: &str) -> Result<Leg, String> {
    serde_json::from_str(input).map_err(|e| format!("{effect}: bad input: {e}"))
}

/// The snapshot: every pr-mode repository's `spira/*` branches, each with its pull request's
/// state, whether its content is already on the base, whether it is behind, and whether a live
/// dwarf still holds it. A branch whose bead `input` says is not handed on is read for its pull
/// request's state alone: nothing else about it is decided.
pub fn observe(e: &crate::env::Env, input: &str) -> Result<String, String> {
    let asked: ObserveIn =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    let enabled = spira_config::process::cfg("SPIRA_BATCHER_FORGE_ENABLE")?;
    let forge_enabled = matches!(enabled.trim(), "1" | "true" | "yes");
    if !forge_enabled {
        return serde_json::to_string(&Snapshot::default()).map_err(|e| e.to_string());
    }
    let reg = registry()?;
    let mut repos = vec![];
    for name in reg.names().into_iter().filter(|n| reg.land(n) == "pr") {
        let Some(path) = reg
            .root(&name)
            .filter(|p| std::path::Path::new(p).join(".git").exists())
        else {
            continue;
        };
        let refs = match spira_config::git_refs::branch_tips(
            std::path::Path::new(&path),
            "refs/heads/spira/",
        ) {
            Some(t) => t,
            None => {
                let listed = git(
                    &path,
                    &[
                        "for-each-ref",
                        "--format=%(refname:short) %(objectname)",
                        "refs/heads/spira/",
                    ],
                    10,
                )
                .unwrap_or_default();
                listed
                    .lines()
                    .filter_map(|l| {
                        l.split_once(' ')
                            .map(|(b, t)| (b.to_string(), t.to_string()))
                    })
                    .collect()
            }
        };
        if refs.is_empty() {
            continue;
        }
        let Some(landref) = spira_config::repos::landref(&reg, &path) else {
            continue;
        };
        let base_fq = spira_config::repos::qualify_base_ref(&landref, &path);
        let leg = Leg {
            repo: name.clone(),
            path: path.clone(),
            landref: landref.clone(),
            ..Leg::default()
        };
        let _ = fetch(&e.refs, &serde_json::to_string(&leg).unwrap_or_default());
        let base_sha = spira_config::git_refs::sha_of(std::path::Path::new(&path), &base_fq)
            .or_else(|| git(&path, &["rev-parse", "--verify", "--quiet", &base_fq], 10))
            .unwrap_or_default();
        let branches = refs
            .into_iter()
            .map(|(br, tip)| {
                let id = br.trim_start_matches("spira/");
                let handed = !asked.not_handed.contains(id);
                branch(e, &path, &landref, br.clone(), tip, id, handed)
            })
            .collect();
        let listed = forge("pr-list-mine", &path, &[], None);
        let open_prs = listed
            .stdout()
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter_map(|(n, b)| {
                Some(OpenPr {
                    number: n.trim().parse().ok()?,
                    br: b.trim().to_string(),
                })
            })
            .collect();
        repos.push(Repo {
            name,
            path,
            landref,
            base_fq,
            base_sha,
            branches,
            open_prs,
            open_prs_unreadable: listed.code != 0,
        });
    }
    serde_json::to_string(&Snapshot {
        forge_enabled,
        repos,
    })
    .map_err(|e| e.to_string())
}

/// One branch's facts; `handed` is whether its bead may be handed on.
fn branch(
    e: &crate::env::Env,
    path: &str,
    landref: &str,
    br: String,
    tip: String,
    id: &str,
    handed: bool,
) -> Branch {
    let base_fq = spira_config::repos::qualify_base_ref(landref, path);
    let base_fq = base_fq.as_str();
    let pr = forge("pr-state", path, &[&br], None)
        .stdout()
        .map(|s| s.trim().to_string());
    let pr_state = match pr.as_deref() {
        Some("open") => PrState::Open,
        Some("merged") => PrState::Merged,
        Some("closed") => PrState::Closed,
        _ => PrState::None,
    };
    let behind = pr_state == PrState::Open
        && task_kernel::git::git_out(
            std::path::Path::new(path),
            &["merge-base", "--is-ancestor", base_fq, &br],
            10,
        )
        .is_ok_and(|(c, _, _)| c == Some(1));
    let content_on_base = handed
        && git(path, &["cherry", base_fq, &br], 10)
            .is_some_and(|o| !o.lines().any(|l| l.starts_with('+')));
    let pr = if handed {
        pr_read(path, &br, pr_state)
    } else {
        None
    };
    let red = pr
        .filter(|p| p.status == PrStatus::Red && !behind)
        .and_then(|_| red_read(path, &br));
    Branch {
        pr,
        red,
        holder_alive: handed && hel::reap::holder_alive(&e.run_dir, id),
        br: br.clone(),
        tip,
        pr_state,
        merge_sha: None,
        content_on_base,
        behind,
        published: if pr_state == PrState::Open {
            published_head(path, landref, &br)
        } else {
            None
        },
    }
}

/// The head the remote holds for `br`: none when the remote cannot be asked or has no such
/// branch.
pub fn published_head(path: &str, landref: &str, br: &str) -> Option<String> {
    let remote = spira_config::repos::ref_remote(landref, Some(path))?;
    let refname = format!("refs/heads/{br}");
    let out = git(path, &["ls-remote", &remote, &refname], 10)?;
    out.lines().find_map(|l| {
        let (sha, name) = l.split_once('\t')?;
        (name == refname && sha.len() >= 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| sha.to_string())
    })
}

/// The pull request of `br` as the forge reads it now; a closed one is none.
fn pr_read(path: &str, br: &str, pr_state: PrState) -> Option<PrRead> {
    if matches!(pr_state, PrState::None | PrState::Closed) {
        return None;
    }
    let number: u64 = forge("pr-number", path, &[br], None)
        .stdout()?
        .trim()
        .parse()
        .ok()?;
    let status = match pr_state {
        PrState::Merged => PrStatus::Merged,
        _ => checks_status(
            &forge("pr-checks", path, &[&number.to_string()], None)
                .stdout()
                .unwrap_or_default(),
        ),
    };
    Some(PrRead {
        number,
        status,
        since: 0,
    })
}

/// Why `br`'s open pull request reads red: `forge pr-red`'s answer as a [`RedRead`]; none when the
/// forge shows no red check or cannot be read.
fn red_read(path: &str, br: &str) -> Option<RedRead> {
    red_from(br, &forge("pr-red", path, &[br], None).stdout()?)
}

/// The reopen's note from `forge pr-red`'s lines: the head, then each failing job with its failed
/// step and the output lines that show the failure.
pub fn red_from(br: &str, lines: &str) -> Option<RedRead> {
    let mut head = String::new();
    let mut note = String::new();
    let mut shown = false;
    let close = |note: &mut String, shown: &mut bool, open: bool| {
        if open && !*shown {
            note.push_str("(no failing output could be read from its log)\n");
        }
        *shown = false;
    };
    let mut open = false;
    for l in lines.lines() {
        if let Some(h) = l.strip_prefix("head ") {
            head = h.trim().to_string();
        } else if let Some(j) = l.strip_prefix("job ") {
            close(&mut note, &mut shown, open);
            open = true;
            note.push_str(&format!("Failing job: {}\n", j.trim()));
        } else if let Some(st) = l.strip_prefix("step ") {
            note.push_str(&format!("Failing step: {}\n", st.trim()));
        } else if let Some(t) = l
            .strip_prefix("step-line: ")
            .or_else(|| l.strip_prefix("fail-line: "))
        {
            shown = true;
            note.push_str(t);
            note.push('\n');
        }
    }
    close(&mut note, &mut shown, open);
    (!head.is_empty() && open).then(|| RedRead {
        note: format!("the pull request for {br} has a red required check at {head}.\n{note}"),
        head,
    })
}

/// `git fetch <remote>` in the repository.
pub fn fetch(refs: &spira_pub::refs::RefBus, input: &str) -> Result<String, String> {
    let leg = leg_of(input, FETCH)?;
    let remote = spira_config::repos::ref_remote(&leg.landref, Some(&leg.path))
        .unwrap_or_else(|| "origin".into());
    let run = || git(&leg.path, &["fetch", "--quiet", &remote], 55);
    crate::queue_step::fetching(
        refs,
        &leg.repo,
        std::path::Path::new(&leg.path),
        &leg.landref,
        run,
    )
    .map(|_| format!("fetched {remote}"))
    .ok_or_else(|| format!("{FETCH}: git fetch {remote} failed in {}", leg.path))
}

fn delivered(
    effect: &str,
    id: &str,
    what: &str,
    done: Result<spira_store::lifecycle_row::Delivered, String>,
) -> Result<String, String> {
    use spira_store::lifecycle_row::Delivered;
    match done.map_err(|e| format!("{effect}: {e}"))? {
        Delivered::Recorded => Ok(format!("{id}: {what} recorded")),
        Delivered::NotRecorded(why) => Ok(format!("{id}: {what} not recorded: {why}")),
    }
}

/// The merged pull request's exit: its proof is the branch's change in force on the merge
/// commit, or the merge commit on `HEAD` once the branch is deleted.
fn pr_merged(
    effect: &str,
    c: &spira_store::lc_call::LcClient,
    leg: &Leg,
    merge_sha: &str,
) -> Result<String, String> {
    use spira_store::lifecycle_row::{deliver_on, Delivered, Delivery, NotRecorded};
    let git = hel::git::Git(std::path::Path::new(&leg.path));
    let d = Delivery::PrMerged {
        merge_sha: merge_sha.to_string(),
        in_force: git.merged_proof(&leg.br, merge_sha),
    };
    match deliver_on(c, &leg.id, &d, d.actor()).map_err(|e| format!("{effect}: {e}"))? {
        Delivered::NotRecorded(NotRecorded::ProofNotInForce) => Err(format!(
            "{effect}: {}: the merge {merge_sha}: its change is not in force on {}",
            leg.id, leg.base_fq
        )),
        done => delivered(effect, &leg.id, "pull request merged", Ok(done)),
    }
}

/// `spira-lc deliver pr-merged`'s rules, sent as events: a bead with no delivery row is landed on
/// content proof, a bead in a delivery round is left alone, and a change not in force is an error.
pub fn deliver_pr_merged(input: &str) -> Result<String, String> {
    deliver_pr_merged_on(&lc()?, input)
}

pub fn deliver_pr_merged_on(
    c: &spira_store::lc_call::LcClient,
    input: &str,
) -> Result<String, String> {
    let leg = leg_of(input, DELIVER_PR_MERGED)?;
    pr_merged(DELIVER_PR_MERGED, c, &leg, &leg.tip)
}

/// A pull request whose content is already on the base: a bead with no delivery row is landed on
/// content proof, a bead in a delivery round is the quiet case.
pub fn deliver_by_content(input: &str) -> Result<String, String> {
    deliver_by_content_on(&lc()?, input)
}

pub fn deliver_by_content_on(
    c: &spira_store::lc_call::LcClient,
    input: &str,
) -> Result<String, String> {
    let leg = leg_of(input, DELIVER_BY_CONTENT)?;
    pr_merged(DELIVER_BY_CONTENT, c, &leg, &leg.base_sha)
}

/// A Spira tool the store has no verb for yet, run as this effect's child.
// FORK-EDGE: spira-claim reopen, rebase-stale rebase-branch, confine.sh and queue-helpers
// git-push are Spira programs; each needs its crate's library (spira-claim, rebase-stale,
// confine, queue-helpers) to become an in-process call.
fn tool(
    effect: &str,
    prog: &str,
    args: &[&str],
    secs: u64,
) -> Result<(Option<i32>, String), String> {
    use runtime::ports::Proc;
    let spec = runtime::ports::ProcSpec {
        prog: prog.into(),
        args: args.iter().map(|a| a.to_string()).collect(),
        stdin: vec![],
        deadline: std::time::Duration::from_secs(secs),
    };
    let out = runtime::ports::SysProc
        .run(&spec)
        .map_err(|e| format!("{effect}: {e}"))?;
    Ok((
        out.code,
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    ))
}

/// `bead_reopen <id> <cause> <note>` (`spira-claim reopen`).
pub fn reopen(input: &str) -> Result<String, String> {
    let leg = leg_of(input, REOPEN)?;
    let (cause, note) = leg
        .cause
        .split_once(": ")
        .unwrap_or((leg.cause.as_str(), ""));
    let note = format!("{}: {note}", leg.br);
    match tool(REOPEN, "spira-claim", &["reopen", &leg.id, cause, &note], 5)? {
        (Some(0), out) => Ok(out),
        (code, out) => Err(format!(
            "{REOPEN}: spira-claim reopen exited {code:?}: {}",
            out.trim()
        )),
    }
}

/// `spira_event <kind> <id> <title> <detail>`: `bead::event::emit`, in this process.
pub fn event(e: &crate::env::Env, input: &str) -> Result<String, String> {
    let leg = leg_of(input, EVENT)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    bead::event::emit(
        &e.run_dir,
        3_600,
        now,
        &leg.cause,
        &leg.id,
        &format!("{} {}", leg.br, leg.tip),
        "",
    )
    .map_err(|_| format!("{EVENT}: not written"))?;
    Ok(leg.cause)
}

const ROUND_LOSER_DEFAULT: &str = "rebase it by hand and land it";

/// The refresh-loop ask to the Concierge, through mail's question kind, sent under `env`.
pub fn ask(env: &mail::env::Env, input: &str) -> Result<String, String> {
    let leg = leg_of(input, ASK)?;
    let args = mail::cmds::SendArgs {
        mailbox: "concierge",
        from: Some("landing <landing@spira>"),
        subject: &leg.cause,
        kind: "question",
        default: ROUND_LOSER_DEFAULT,
        class: "",
        bead: &leg.id,
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    let body = format!("## Question\n{}. Its pull request keeps falling behind {} without landing. Rebase it by hand, or let it go?\n\n## Default\n{ROUND_LOSER_DEFAULT}\n", leg.cause, leg.base_fq);
    mail::cmds::send(&bd, env, &args, body).map(|o| o.delivered_path.display().to_string())
}

/// `rebase_branch <br> <onto> <repo> <name>` (`rebase-stale rebase-branch`): a [`RebaseOutcome`]
/// body; any exit but 0 or 1 is the effect failing.
pub fn rebase_branch(refs: &spira_pub::refs::RefBus, input: &str) -> Result<String, String> {
    let leg = leg_of(input, REBASE)?;
    let fmt = registry()?.format(&leg.repo).unwrap_or_default();
    let refname = format!("refs/heads/{}", leg.br);
    let tip = || spira_config::git_refs::sha_of(std::path::Path::new(&leg.path), &refname);
    let rebase = || {
        tool(
            REBASE,
            "rebase-stale",
            &[
                "rebase-branch",
                &leg.br,
                &leg.base_fq,
                &leg.path,
                &leg.repo,
                &fmt,
            ],
            115,
        )
    };
    let outcome = match refs.around(&leg.repo, &refname, tip, rebase)? {
        (Some(0), _) => RebaseOutcome::Ok,
        (Some(1), out) => RebaseOutcome::Conflict {
            detail: out.lines().last().unwrap_or("").trim().to_string(),
        },
        (code, out) => {
            return Err(format!(
                "{REBASE}: rebase-stale rebase-branch exited {code:?}: {}",
                out.trim()
            ))
        }
    };
    serde_json::to_string(&outcome).map_err(|e| format!("{REBASE}: {e}"))
}

/// `confine.sh <id> <br> <repo> <base> <labels>`: a [`ConfineOutcome`] body — status `0` clean,
/// `2` a violation, `5` inconclusive.
pub fn confine(input: &str) -> Result<String, String> {
    let leg = leg_of(input, CONFINE)?;
    let (code, out) = tool(
        CONFINE,
        "confine.sh",
        &[&leg.id, &leg.br, &leg.path, &leg.base_fq, ""],
        55,
    )?;
    let outcome = ConfineOutcome {
        status: code.unwrap_or(5),
        detail: out.lines().last().unwrap_or("").trim().to_string(),
    };
    serde_json::to_string(&outcome).map_err(|e| format!("{CONFINE}: {e}"))
}

/// `spira_git_push --force-with-lease -u <remote> <br>` (`queue-helpers git-push`).
pub fn force_push(refs: &spira_pub::refs::RefBus, input: &str) -> Result<String, String> {
    let leg = leg_of(input, FORCE_PUSH)?;
    let remote = spira_config::repos::ref_remote(&leg.landref, Some(&leg.path))
        .unwrap_or_else(|| "origin".into());
    let push = || {
        tool(
            FORCE_PUSH,
            "queue-helpers",
            &[
                "git-push",
                &leg.path,
                "-q",
                "--force-with-lease",
                "-u",
                &remote,
                &leg.br,
            ],
            55,
        )
    };
    match crate::queue_step::fetching(
        refs,
        &leg.repo,
        std::path::Path::new(&leg.path),
        &format!("{remote}/{}", leg.br),
        push,
    )? {
        (Some(0), _) => Ok(format!("pushed {}", leg.br)),
        (_, out) => Err(format!("{FORCE_PUSH}: {}", out.trim())),
    }
}

/// `forge pr-create <repo> <head> <base> <title>`, refused when the head already has an open PR.
pub fn pr_create(input: &str) -> Result<String, String> {
    let leg = leg_of(input, PR_CREATE)?;
    if forge("pr-list-open", &leg.path, &[], None)
        .stdout()
        .is_some_and(|o| {
            o.lines()
                .any(|l| l.split_once(' ').is_some_and(|(_, b)| b.trim() == leg.br))
        })
    {
        return Err(format!(
            "{PR_CREATE}: {} already has an open pull request — refused",
            leg.br
        ));
    }
    let base = spira_config::repos::ref_branch(&leg.landref);
    let title = format!(
        "{}: {}",
        leg.id,
        if leg.cause.is_empty() {
            "Spira"
        } else {
            leg.cause.as_str()
        }
    );
    let r = forge("pr-create", &leg.path, &[&leg.br, &base, &title], Some(b""));
    r.stdout()
        .ok_or_else(|| format!("{PR_CREATE}: {}", r.err.trim()))
}

/// `forge pr-automerge <repo> <head> <method>`.
pub fn pr_automerge(input: &str) -> Result<String, String> {
    let leg = leg_of(input, PR_AUTOMERGE)?;
    let r = forge("pr-automerge", &leg.path, &[&leg.br, ""], None);
    r.stdout()
        .ok_or_else(|| format!("{PR_AUTOMERGE}: {}", r.err.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t5agu4o)]
    #[test]
    fn the_red_note_names_the_job_the_step_and_its_output_when_no_line_says_fail() {
        let red = red_from(
            "spira/sp-a",
            "head 440596f\njob infra\nstep terraform fmt\nstep-line: Run terraform fmt\nstep-line: tests/spill.tftest.hcl\nstep-line: Process completed with exit code 3.\n",
        )
        .expect("a red read");
        assert_eq!(red.head, "440596f");
        for want in [
            "Failing job: infra",
            "Failing step: terraform fmt",
            "tests/spill.tftest.hcl",
            "exit code 3",
        ] {
            assert!(red.note.contains(want), "{want} missing from {}", red.note);
        }
        assert!(!red.note.contains("no failing output"));
    }

    #[test_id(tnpk8rz)]
    #[test]
    fn a_silent_forge_is_no_red_and_a_job_with_no_output_says_so() {
        assert_eq!(red_from("spira/sp-a", ""), None);
        let red = red_from("spira/sp-a", "head h\njob infra\n").expect("red");
        assert!(red.note.contains("no failing output could be read"));
    }
}
