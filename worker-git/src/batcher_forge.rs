//! `batcher.forge`'s requests. The cut, the corpus and the withdrawals are [`crate::batcher_local`]'s;
//! the forge's own are the queue's arming, the shots and the PR.

use batcher_cut::io;

use bf::{ObserveIn, Opened, Refused, Repo, Snapshot};
use deciders::batcher_forge as bf;
use deciders::batcher_local::Leg;

use crate::batcher_local::{leg, Ports};

fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
    serde_json::to_string(v).map_err(|e| e.to_string())
}

/// One repo's pool read, as the probe puts it in the snapshot.
pub fn pool_snapshot(env: &io::Env, repo: &io::Repo) -> Result<Repo, String> {
    let (certified, left_out) = io::certified_pool_left_out(env, repo)?;
    Ok(Repo {
        conditions_over: io::conditions_over(env, repo),
        ..bf::observed_repo(certified, left_out, None, io::resolve_base_sha(repo)?)
    })
}

/// The probe: every `queue` repo's certified pool, read from the rows the store listed for the
/// decider; the open batches are the decider's own facts.
pub fn observe(p: &Ports, input: &str) -> Result<String, String> {
    let asked: ObserveIn =
        serde_json::from_str(input).map_err(|e| format!("observe: bad input: {e}"))?;
    let env = (p.env)()?;
    io::lc_forget(&env);
    if let Some(rows) = asked
        .pool
        .and_then(|p| serde_json::from_str::<Vec<serde_json::Value>>(&p).ok())
    {
        *env.lc_handed.lock().unwrap_or_else(|e| e.into_inner()) = Some(rows);
    }
    let reg = io::registry(&env);
    let mut snap = Snapshot {
        now_ms: asked.now_ms,
        ..Snapshot::default()
    };
    for name in reg.names().into_iter().filter(|n| reg.land(n) == "queue") {
        let repo = (p.repo)(&env, &name)?;
        snap.repos.insert(name, pool_snapshot(&env, &repo)?);
    }
    json(&snap)
}

pub fn note_left_out(p: &Ports, input: &str) -> Result<String, String> {
    crate::batcher_local::note_left_out(p, input)
}

/// `forge pr-arm-queue`: the repo's merge queue is armed before a batch settles.
pub fn arm(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bf::ARM, input)?);
    io::forge_arm_queue(&(p.repo)(&env, &leg.repo)?)?;
    Ok("{}".into())
}

pub fn fetch(p: &Ports, input: &str) -> Result<String, String> {
    crate::batcher_local::fetch(p, input)
}

pub fn assemble(p: &Ports, input: &str) -> Result<String, String> {
    crate::batcher_local::assemble(p, input)
}

/// A member that conflicts is withdrawn as `batcher.local` does it; one whose branch got the open
/// refused names no conflict.
pub fn withdraw(p: &Ports, input: &str) -> Result<String, String> {
    let asked = leg(bf::WITHDRAW, input)?;
    let Some((id, tip)) = asked.members.first() else {
        return crate::batcher_local::withdraw(p, input);
    };
    io::lc_withdraw_carrier(&(p.env)()?, id, tip, &asked.why)?;
    Ok("{}".into())
}

/// `testenv shots` for the opened PR's head, posted on the PR as a comment; best effort.
pub fn shots(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bf::SHOTS, input)?);
    let loom = spira_config::process::cfg("SPIRA_LOOM_ADDR").ok();
    post_shots(&env, &(p.repo)(&env, &leg.repo)?, &leg, loom.as_deref())
}

/// [`shots`] on a resolved repo.
pub fn post_shots(
    env: &io::Env,
    repo: &io::Repo,
    leg: &Leg,
    loom: Option<&str>,
) -> Result<String, String> {
    let section = io::batch_shots_section(
        &env.testenv_bin,
        &env.run,
        loom,
        &repo.name,
        &leg.base,
        &leg.head,
    );
    if !section.is_empty() {
        io::forge_pr_comment(repo, &leg.pr, &section)?;
    }
    Ok(section)
}

/// The batch PR (`open_round_pr`) for the round the decider asks to open; nothing is opened
/// while a member moved since the round was built, and the answer names them. A refusal the same
/// batch would meet again is an answer too; an `Err` can pass by itself.
pub fn batch_open(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bf::BATCH_OPEN, input)?);
    let repo = (p.repo)(&env, &leg.repo)?;
    json(&open_pr(&env, &repo, &leg)?)
}

/// [`batch_open`] on a resolved repo.
pub fn open_pr(env: &io::Env, repo: &io::Repo, leg: &Leg) -> Result<Opened, String> {
    let members: Vec<batcher::core::Member> = leg
        .members
        .iter()
        .map(|(id, tip)| batcher::core::Member {
            id: id.clone(),
            tip: tip.clone(),
            title: String::new(),
            priority: None,
            express: false,
            base_fix: false,
            certified_at: 0,
            stack: Default::default(),
            blocked_by: vec![],
            provisional: false,
            entangled: vec![],
        })
        .collect();
    let moved = io::moved_members(repo, &leg.base, &members);
    if !moved.is_empty() {
        return Ok(Opened {
            moved,
            ..Opened::default()
        });
    }
    let head = io::head_of(std::path::Path::new(&leg.wt))?;
    // No shots here: a capture outlives this effect's deadline; `shots` comments them later.
    let (pr, armed) = match batcher_cut::open_round_pr(
        env,
        repo,
        &members,
        &head,
        "",
        spira_config::vtime::now_epoch(),
        None,
        None,
        None,
    ) {
        Ok(opened) => opened,
        Err(e) if e.recurs => {
            let carriers = e
                .carriers
                .into_iter()
                .map(|(id, brought)| {
                    let why = format!(
                        "the batch could not be opened with it: its branch carries commits of \
                         non-member bead(s) {}",
                        brought.join(", ")
                    );
                    (id, why)
                })
                .collect();
            return Ok(Opened {
                refused: Some(Refused {
                    why: e.why,
                    carriers,
                }),
                ..Opened::default()
            });
        }
        Err(e) => return Err(e.why),
    };
    if let Err(e) = armed {
        eprintln!(
            "batcher.forge {}: PR {pr} opened, auto-merge not armed ({e}) — the reconciler arms it",
            leg.repo
        );
    }
    Ok(Opened {
        pr,
        head,
        ..Opened::default()
    })
}

/// Mails the Concierge why a batch of these members is not open.
pub fn tell(env: &mail::env::Env, input: &str) -> Result<String, String> {
    let leg = leg(bf::TELL, input)?;
    let members: Vec<String> = leg
        .members
        .iter()
        .map(|(id, tip)| format!("- {id} at {tip}"))
        .collect();
    let subject = format!("BATCHER: {} cannot open its batch", leg.repo);
    let (said, next) = if leg.retried {
        (
            "could not be opened",
            "The open is tried again on this round, and the batch opens by itself once the cause \
             is gone. It is cut again when its members, their tips or the base change. This error \
             is not sent again until a batch has opened.",
        )
    } else {
        (
            "is refused",
            "It is tried again when its members, their tips or the base change.",
        )
    };
    let body = format!(
        "## Note\nThe batch of {} {said}: {}\n\nMembers:\n{}\n\n{next}\n",
        leg.repo,
        leg.why,
        members.join("\n")
    );
    let args = mail::cmds::SendArgs {
        mailbox: "concierge",
        from: Some("batcher <batcher@spira>"),
        subject: &subject,
        kind: "note",
        default: "",
        class: "",
        bead: "",
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, body).map(|o| o.delivered_path.display().to_string())
}

/// The repository's batcher condition: raised with the leg's `why`, cleared when that is empty.
pub fn condition(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bf::CONDITION, input)?);
    let why = Some(leg.why.as_str()).filter(|w| !w.is_empty());
    io::lc_batcher_condition(&env, &leg.repo, why)?;
    Ok("{}".into())
}

pub fn verdict_write(p: &Ports, input: &str) -> Result<String, String> {
    let (env, leg) = ((p.env)()?, leg(bf::VERDICT_WRITE, input)?);
    io::write_local_verdict(&env, &leg.repo, &leg.bead, &leg.why);
    Ok("{}".into())
}
