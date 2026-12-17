//! queue — the merge queue's operator and landing tool. See DESIGN.md.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod batches;
pub mod cli;
pub mod conf;
pub mod direct;
pub mod ident;
pub mod lock;
pub mod model;
pub mod ops;
pub mod ports;
pub mod publish_range;
pub mod real;
pub mod records;
pub mod round_bus;
pub mod seam;
pub mod stats;
pub mod telemetry;
pub use landing_pass::text_only;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub mod testutil;

use cli::Cmd;
use ports::World;

/// Run one parsed command against a world; the process exit code.
pub fn dispatch(w: &World, cmd: &Cmd) -> i32 {
    use ops::*;
    match cmd {
        Cmd::Help => {
            w.out(cli::USAGE);
            0
        }
        Cmd::Submit { branch, repo } => simple::submit(w, branch, repo.as_deref()),
        Cmd::Protect { repo } => simple::protect(w, repo.as_deref()),
        Cmd::Stats => simple::stats(w),
        Cmd::BackfillCarriers { apply } => integrate::backfill_carriers(w, *apply),
        Cmd::Flush { repo } => simple::flush(w, repo.as_deref()),
        Cmd::Step { repo } => simple::step(w, repo),
        Cmd::StepAll => simple::step_all(w),
        Cmd::Verdict { repo } => verdict::verdict(w, repo),
        Cmd::Eject {
            suites,
            red: true,
            harness_fault: false,
            ..
        } if suites.trim().is_empty() => {
            w.err("queue eject: --red names no failing check — pass --suites <csv> naming the suite or step that failed, so the resubmit can be held to proving it");
            USAGE
        }
        Cmd::Eject {
            suites,
            red,
            harness_fault,
            conflict: true,
            ..
        } if *red || *harness_fault || !suites.trim().is_empty() => {
            w.err("queue eject: --conflict is a moved base, not a judged red or a harness fault — drop --red, --suites and --harness-fault");
            USAGE
        }
        Cmd::Eject {
            id,
            repo,
            reason,
            suites,
            red,
            harness_fault,
            conflict,
            dry_run,
        } => batch::eject(
            w,
            id,
            repo.as_deref(),
            reason,
            suites,
            *red,
            *harness_fault,
            *conflict,
            *dry_run,
        ),
        Cmd::Abandon {
            repo,
            reason,
            dry_run,
        } => batch::abandon(w, repo.as_deref(), reason, *dry_run),
        Cmd::OpenBatch {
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
        } => batch::open_batch(
            w,
            &batch::OpenArgs {
                repo: repo.as_deref(),
                members,
                skip_pregate: *skip_pregate,
                dry_run: *dry_run,
                replace: replace.then_some(reason),
                head: head.as_deref(),
                body,
                name: name.as_deref(),
                lease_token: lease_token.as_deref(),
                owner: owner.as_deref(),
            },
        ),
        Cmd::BatchSweep { repo } => batch::batch_sweep(w, repo.as_deref()),
        Cmd::BatchShow { repo, ended: None } => batch::batch_show(w, repo.as_deref()),
        Cmd::BatchShow {
            repo,
            ended: Some(n),
        } => batch::batch_show_ended(w, repo.as_deref(), *n),
        Cmd::Claim {
            repo,
            reason,
            force,
        } => simple::claim(w, repo.as_deref(), reason, *force),
        Cmd::Release { repo } => simple::release(w, repo.as_deref()),
        Cmd::Rework {
            id,
            repo,
            by,
            reason,
        } => simple::rework(w, id, repo.as_deref(), by, reason),
        Cmd::Resubmit {
            id,
            repo,
            tip,
            by,
            reason,
            evidence,
            evidence_tip,
        } => simple::resubmit(
            w,
            id,
            repo.as_deref(),
            tip,
            by,
            reason,
            evidence,
            evidence_tip,
        ),
        Cmd::Absolve {
            id,
            repo,
            by,
            reason,
            evidence,
            evidence_tip,
        } => simple::absolve(w, id, repo.as_deref(), by, reason, evidence, evidence_tip),
        Cmd::SettleLanded {
            id,
            repo,
            by,
            evidence_tip,
        } => simple::settle_landed(w, id, repo.as_deref(), by, evidence_tip),
        Cmd::ForcedSuites {
            id,
            repo,
            clear,
            by,
            reason,
        } => simple::forced_suites(w, id, repo.as_deref(), *clear, by, reason),
        Cmd::Regate {
            id,
            repo,
            by,
            reason,
        } => simple::regate(w, id, repo.as_deref(), by, reason),
        Cmd::LandLocal {
            repo,
            head,
            members,
            worktree,
        } => hand_land::refuse_direct(w, repo.as_deref()).unwrap_or_else(|| {
            land::land_local(w, repo.as_deref(), head, members, worktree.as_deref())
        }),
        Cmd::HandLand {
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
        } => hand_land::hand_land(
            w,
            &hand_land::Args {
                bead: id,
                repo: repo.as_deref(),
                tip,
                by,
                reason,
                evidence,
                evidence_tip,
                evidence_full_suite: *evidence_full_suite,
                round: round.as_deref().and_then(hand_land::Policy::parse),
                dry_run: *dry_run,
                worktree: worktree.as_deref(),
            },
        ),
        Cmd::Revert {
            id,
            repo,
            by,
            reason,
            round,
            tip,
            dry_run,
        } => revert::revert(
            w,
            &revert::Args {
                id,
                repo: repo.as_deref(),
                by,
                reason,
                round: round.as_deref().and_then(hand_land::Policy::parse),
                tip: tip.as_deref(),
                dry_run: *dry_run,
            },
        ),
        Cmd::Publish { repo } => publish::publish(w, repo.as_deref()),
        Cmd::PublishSettle { repo } => publish::publish_settle(w, repo.as_deref()),
        Cmd::ToForge { repo } => transition::to_forge(w, repo.as_deref()),
        Cmd::ToLocal { repo } => transition::to_local(w, repo.as_deref()),
        Cmd::ModeSwitch { repo, mode } => transition::mode_switch(w, repo, mode),
        Cmd::RollbackLocal { repo } => land::rollback_local(w, repo.as_deref()),
        Cmd::ActivateLanded { repo } => land::activate_landed(w, repo.as_deref()),
        Cmd::RebaseWaiting { repo } => rebase::rebase_waiting(w, repo.as_deref()),
        Cmd::Round(r) => round::run(w, r),
    }
}
