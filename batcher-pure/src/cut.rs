//! What a cut says about a member it left out, a member that conflicted and an eject that was held.

use std::collections::{BTreeMap, BTreeSet};

use crate::core::Member;

/// Why a SUBMITTED or CERTIFIED bead is not in the cut.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Cause {
    Held(Vec<String>),
    EjectedRed,
    /// The queue's record says this tip went red in a batch.
    BatchRed,
    RoundRed {
        cause: String,
    },
    TipMoved {
        branch_tip: String,
    },
    Blocked {
        dep: String,
    },
    StackedOn {
        prereq: String,
    },
    NoContentRow,
    Refused {
        kind: String,
    },
    NoSift,
    RoundFull {
        cap: usize,
    },
    OutsideFeature {
        root: String,
    },
    GateUnjudged {
        paths: Vec<String>,
    },
    /// The review of its tip's changed tests is running, was sent back, gave no verdict, or has not begun.
    TestReview {
        why: String,
    },
    NotInForce {
        dep: String,
    },
    InForceUnread {
        dep: String,
        error: String,
    },
    /// The release lacks the commit the blocker's landing proof names.
    NotInForceAt {
        dep: String,
        commit: String,
    },
    /// A blocker's row names no commit to judge: only a claim admits the member. `also` holds
    /// every further such blocker.
    BlockerUnjudged {
        dep: String,
        error: String,
        also: Vec<String>,
    },
    Uncertified,
    /// It was in `round`, which ended unjudged, and is cut only alone.
    UnjudgedSolo {
        round: String,
    },
    /// The round being cut tries `member` alone.
    SoloRound {
        member: String,
    },
    RoundHeld {
        key: String,
    },
    Partner {
        partner: String,
        partner_cause: String,
        via: String,
    },
    /// A faulted pass could not tell this member from `others`; `round` kept them all.
    KeptSuspect {
        others: Vec<String>,
        round: String,
    },
    /// The member's tip did not merge into the round, as git answered it.
    Conflicted {
        conflict: MergeConflict,
        /// Some of the members ahead are of an open round below this one.
        stacked: bool,
    },
    /// The testenv image of it and `first` together did not build; `first` is tried alone first.
    ImageTurn {
        first: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LeftOut {
    pub id: String,
    pub tip: String,
    pub cause: Cause,
}

impl LeftOut {
    pub fn tag(&self) -> String {
        match &self.cause {
            Cause::Held(kinds) => format!("held-{}", kinds.join(",")),
            Cause::EjectedRed => "ejected-red".into(),
            Cause::BatchRed => "batch-red".into(),
            Cause::RoundRed { .. } => "round-red".into(),
            Cause::TipMoved { .. } => "tip-moved".into(),
            Cause::Blocked { .. } => "blocked".into(),
            Cause::StackedOn { .. } => "stacked-on-barred".into(),
            Cause::NoContentRow => "no-content-row".into(),
            Cause::Refused { kind } => format!("refused-{kind}"),
            Cause::NoSift => "no-sift".into(),
            Cause::RoundFull { .. } => "round-full".into(),
            Cause::OutsideFeature { .. } => "outside-feature".into(),
            Cause::GateUnjudged { .. } => "gate-unjudged".into(),
            Cause::TestReview { .. } => "test-review".into(),
            Cause::NotInForce { .. } | Cause::NotInForceAt { .. } => "blocked-not-in-force".into(),
            Cause::InForceUnread { .. } | Cause::BlockerUnjudged { .. } => "in-force-unread".into(),
            Cause::Uncertified => "uncertified".into(),
            Cause::UnjudgedSolo { .. } => "unjudged-solo".into(),
            Cause::SoloRound { .. } => "solo-round".into(),
            Cause::RoundHeld { .. } => "round-held".into(),
            Cause::Partner { .. } => "conflict-partner".into(),
            Cause::KeptSuspect { .. } => "kept-suspect".into(),
            Cause::Conflicted { .. } => "merge-conflict".into(),
            Cause::ImageTurn { .. } => "image-turn".into(),
        }
    }

    /// What makes one announcement differ from the last: the tag, and for a claim the blockers
    /// it is owed for.
    pub fn key(&self) -> String {
        match &self.cause {
            Cause::BlockerUnjudged { dep, also, .. } => {
                let mut deps = vec![dep.as_str()];
                deps.extend(also.iter().map(String::as_str));
                format!("{}:{}", self.tag(), deps.join(","))
            }
            Cause::Conflicted { conflict, .. } => format!(
                "{}:{}:{}:{}",
                self.tag(),
                conflict.ahead.join(","),
                conflict.round_files.join(","),
                conflict.base_files.join(",")
            ),
            _ => self.tag(),
        }
    }

    pub fn line(&self, repo: &str) -> String {
        let (id, tip) = (&self.id, &self.tip);
        let (why, exit) = match &self.cause {
            Cause::Held(kinds) => (
                format!("it is held {}", kinds.join(",")),
                format!("spira-lc unhold {id} {} … readmits it", kinds.join("|")),
            ),
            Cause::EjectedRed => (
                format!("its tip {tip} is a recorded ejected-red tip"),
                format!("a new commit, or queue absolve {id} --evidence-tip {tip} (or an evidence resubmit at it) for a red that was not the tree's fault, readmits it"),
            ),
            Cause::BatchRed => (
                format!("its tip {tip} already went red in a batch"),
                format!("a new commit, or queue absolve {id} --evidence-tip {tip} for a red that was not the tree's fault, readmits it"),
            ),
            Cause::RoundRed { cause } => (
                format!("its tip {tip} carries a red from {cause}, which no member was ejected for"),
                format!("a new commit, or queue absolve {id} --evidence-tip {tip} with evidence for a red that was not the tree's fault, readmits it"),
            ),
            Cause::TipMoved { branch_tip } => (
                format!("its certified tip {tip} is no longer the tip of spira/{id}"),
                format!("its gate certifies spira/{id} at {branch_tip}"),
            ),
            Cause::Blocked { dep } => (
                format!("it depends on {dep}, which has not landed"),
                format!("{dep} landing, or the edge removed, readmits it"),
            ),
            Cause::StackedOn { prereq } => (
                format!("it stacks on {prereq}, which is held, ejected at its tip, or itself left out"),
                format!("{prereq} unheld or given a new tip, or the stack edge removed, readmits it"),
            ),
            Cause::NoContentRow => (
                "the content store returned no row for it".into(),
                "a readable content row for the bead readmits it".into(),
            ),
            Cause::ImageTurn { first } => (
                format!("the testenv image of it and {first} together did not build, so {first} is tried alone first"),
                format!("{first} landing or going back readmits it, and its image is asked for against the new base"),
            ),
            Cause::Refused { kind } => (
                format!("queue round open refused it ({kind}) at this tip and base"),
                if kind == "image-absent" {
                    "the host's store holding its testenv image, a new tip, or the base moving, readmits it".into()
                } else {
                    "a new tip, or the base moving, readmits it".into()
                },
            ),
            Cause::NoSift => (
                format!("its tip {tip} has no sift pass"),
                format!("a sift pass at {tip}, or a new commit that sifts, readmits it"),
            ),
            Cause::RoundFull { cap } => (
                format!("the round is full at {cap} members"),
                "a later round, once this one has landed, takes it".into(),
            ),
            Cause::OutsideFeature { root } => (
                format!("this round is feature {root} and it is not part of it"),
                format!("the {root} round landing lets the next cut take it"),
            ),
            Cause::GateUnjudged { paths } => {
                let shown = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
                let more = if paths.len() > 5 { format!(", +{} more", paths.len() - 5) } else { String::new() };
                (
                    format!("it changes the gate's own files ({shown}{more}) and its own gate has not certified {tip}"),
                    format!("a PASS from its gate at {tip} (state CERTIFIED) readmits it; a no-verdict or red keeps it out"),
                )
            }
            Cause::TestReview { why } => (
                format!("it changes a test and its test review does not stand at {tip}: {why}"),
                format!("a clean review at {tip}, or a new commit, readmits it"),
            ),
            Cause::NotInForce { dep } => (
                format!("it depends on {dep}, a change to the round machinery that the running release does not yet carry"),
                format!("a release carrying {dep} becoming active readmits it"),
            ),
            Cause::InForceUnread { dep, error } => (
                format!("it depends on {dep}, and whether the running release carries {dep} could not be read: {error}"),
                format!("a later cut that can read whether the release carries {dep} readmits it"),
            ),
            Cause::NotInForceAt { dep, commit } => (
                format!("it depends on {dep}, landed at {commit}, which the running release does not carry"),
                round_codes::unjudged_wait_exit(commit),
            ),
            Cause::BlockerUnjudged { dep, error, also } => (
                format!("it depends on {dep}, and whether the running release carries {dep} could not be read: {error}"),
                std::iter::once(dep)
                    .chain(also)
                    .map(|d| round_codes::unjudged_exit(d))
                    .collect::<Vec<_>>()
                    .join("; and "),
            ),
            Cause::Uncertified => (
                format!("it is SUBMITTED and not certified at {tip}, which a forge batch needs"),
                format!("a PASS from its gate at {tip}, or a gate verdict there that certifies nothing, readmits it"),
            ),
            Cause::UnjudgedSolo { round } => (
                format!("{round} ended unjudged with it, so it waits for a round of its own"),
                "a green round at this tip, or a new commit".into(),
            ),
            Cause::SoloRound { member } => (
                format!("this round tries {member} alone"),
                "the next cut takes it".into(),
            ),
            Cause::RoundHeld { key } => (
                format!("the round it would be cut in ({key}) is held: its last assemble merged nothing new"),
                "a new tip, or a change in the round's members, readmits it".into(),
            ),
            Cause::Partner { partner, partner_cause, via } => (
                format!("it conflicts with {partner} ({via}), which is waiting: {partner_cause}"),
                format!("{partner} joining a cut readmits both"),
            ),
            Cause::KeptSuspect { others, round } => (
                format!("round {round} kept it with {} as suspects a faulted pass could not tell apart, and no cut takes two of them together", others.join(", ")),
                format!("one of {} ejected, landed, gone from the queue, or in a pass that ends with a verdict readmits it", others.join(", ")),
            ),
            Cause::Conflicted { conflict, stacked } => (
                conflict.left_out_why(*stacked),
                conflict.left_out_exit(),
            ),
        };
        format!("batcher {repo}: {id} left out of the cut: {why} — {exit}")
    }
}

/// What a cut saw of a member that did not merge, as git answered it.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MergeConflict {
    pub tip: String,
    pub base: String,
    pub landing_ref: String,
    pub round: String,
    /// The paths that conflict with `base` alone.
    pub base_files: Vec<String>,
    /// The paths that conflict with the round tree as it stood when this member was merged.
    pub round_files: Vec<String>,
    /// The members in that tree that touched those paths.
    pub ahead: Vec<String>,
}

impl MergeConflict {
    fn left_out_why(&self, stacked: bool) -> String {
        let mut parts = Vec::new();
        if !self.base_files.is_empty() {
            parts.push(format!(
                "it does not merge with the base {} ({}), in {}",
                self.landing_ref,
                self.base,
                self.base_files.join(", ")
            ));
        }
        let with_round: Vec<&str> = self
            .round_files
            .iter()
            .filter(|f| !self.base_files.contains(f))
            .map(String::as_str)
            .collect();
        if !with_round.is_empty() {
            let ahead = if self.ahead.is_empty() {
                "the members merged ahead of it".to_string()
            } else {
                self.ahead.join(", ")
            };
            let below = if stacked {
                " or in an open round below it"
            } else {
                ""
            };
            parts.push(format!(
                "it does not merge with {ahead} taken in this cut{below}, in {}",
                with_round.join(", ")
            ));
        }
        if parts.is_empty() {
            return "it does not merge into this cut, and git gave no list of conflicting files"
                .into();
        }
        parts.join("; and ")
    }

    fn left_out_exit(&self) -> String {
        let rebase = if self.base_files.is_empty() {
            String::new()
        } else {
            format!(
                "; rebasing it onto {} resolves the base files",
                self.landing_ref
            )
        };
        format!(
            "the next cut tries it again, a second consecutive conflict at tip {} returns it to REWORK, and a new tip readmits it{rebase}",
            self.tip
        )
    }

    /// The send-back text; `why` says how long the member has conflicted.
    pub fn reason(&self, why: &str) -> String {
        let list =
            |files: &[&String]| -> String { files.iter().map(|f| format!("- {f}\n")).collect() };
        let mut out = format!(
            "Merge conflict: the branch {why}, and was returned from the round being cut, {}.\nTip: {}\nBase: {} ({})\n",
            self.round, self.tip, self.base, self.landing_ref
        );
        let with_base: Vec<&String> = self.base_files.iter().collect();
        if !with_base.is_empty() {
            out.push_str(&format!(
                "\nIt conflicts with the base itself, in:\n{}",
                list(&with_base)
            ));
        }
        let with_round: Vec<&String> = self
            .round_files
            .iter()
            .filter(|f| !self.base_files.contains(f))
            .collect();
        if !with_round.is_empty() {
            out.push_str(&format!(
                "\nIt conflicts with members merged ahead of it in the round ({}), in:\n{}",
                self.ahead.join(", "),
                list(&with_round)
            ));
        }
        let unlisted = with_base.is_empty() && with_round.is_empty();
        if unlisted {
            out.push_str(
                "\n`git merge` failed, and `git merge-tree` gave no list of conflicting files.\n",
            );
        }
        out.push_str(&format!(
            "\nRebase onto {}, resolve {}, run `work checks`, then `work submit`.",
            self.landing_ref,
            if unlisted {
                "whatever git reports there"
            } else {
                "the files named above"
            }
        ));
        if with_base.is_empty() && !with_round.is_empty() {
            out.push_str(" If the rebase is clean, the members named above have not landed yet: submit anyway, and a later round merges it again.");
        }
        out
    }
}

/// Whether the gate's mark (its reason, then any failing lines) names a red that bars the tip: a timeout or a no-rebase ejects nobody.
pub fn mark_bars_tip(mark: &str) -> bool {
    lifecycle::bead::mark_bars_tip(
        mark.split(|c: char| c.is_whitespace() || c == ';')
            .next()
            .unwrap_or(""),
    )
}

/// Starts the error of an eject that was held, not refused: what follows is a [`HeldEject`].
pub const EJECT_HELD: &str = "eject-held=";

/// An eject to issue again, verbatim, once no pass of the round is running.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HeldEject {
    pub id: String,
    pub reason: String,
    pub csv: String,
    pub said: String,
}

impl HeldEject {
    /// The held eject an error carries, wherever in the text its marker sits.
    pub fn parse(err: &str) -> Option<HeldEject> {
        let at = err.find(EJECT_HELD)?;
        serde_json::from_str(err[at + EJECT_HELD.len()..].lines().next()?).ok()
    }
}

/// The actor the batcher passes as `--by` to the queue verbs it acts with.
pub const BATCHER_ACTOR: &str = "batcher";

/// Drops every member whose recorded stack names a barred bead, or a member dropped for that
/// reason, and returns each drop with the prerequisite it stacks on.
pub fn drop_stacked_on_barred(
    members: Vec<Member>,
    mut barred: BTreeSet<String>,
) -> (Vec<Member>, Vec<LeftOut>) {
    let mut kept = members;
    let mut dropped = Vec::new();
    loop {
        let found = kept.iter().enumerate().find_map(|(i, m)| {
            let prereq = m.stack.keys().find(|p| barred.contains(*p))?;
            Some((i, prereq.clone()))
        });
        let Some((i, prereq)) = found else {
            return (kept, dropped);
        };
        let m = kept.remove(i);
        barred.insert(m.id.clone());
        dropped.push(LeftOut {
            id: m.id,
            tip: m.tip,
            cause: Cause::StackedOn { prereq },
        });
    }
}

/// The members whose current tip carries a pass. A bead with none is not yet screened and waits
/// for the next cut.
pub fn cut_pool(pool: Vec<Member>, sifted: &BTreeMap<String, String>) -> Vec<Member> {
    pool.into_iter()
        .filter(|m| sifted.get(&m.id).map(String::as_str) == Some(m.tip.as_str()))
        .collect()
}

/// Why each member of `want` cannot be cut at its tip, given the pool `have` and what was left
/// out of it; empty when all can.
pub fn absent(
    want: &[(String, String)],
    have: &[(String, String)],
    left: &[LeftOut],
) -> Vec<String> {
    want.iter()
        .filter(|w| !have.contains(w))
        .map(|(id, tip)| {
            if let Some((_, now)) = have.iter().find(|(h, _)| h == id) {
                return format!("{id}: its tip moved from {tip} to {now}");
            }
            let out = left.iter().find(|l| &l.id == id);
            match out.map(|l| &l.cause) {
                Some(Cause::GateUnjudged { paths }) => format!(
                    "{id}: it changes files its gate owns ({}) and its gate has not passed tip {tip}",
                    paths.join(", ")
                ),
                _ => match out {
                    Some(l) => format!("{id}: left out of the pool ({})", l.tag()),
                    None => format!("{id}: not in the pool"),
                },
            }
        })
        .collect()
}

/// Why the cut would not take each of `members`: not sifted at its tip, or blocked.
pub fn unselectable(members: Vec<Member>, sifted: &BTreeMap<String, String>) -> Vec<String> {
    let unsifted = members
        .iter()
        .filter(|m| sifted.get(&m.id) != Some(&m.tip))
        .map(|m| format!("{}: no sift pass yet at its tip {}", m.id, m.tip))
        .collect::<Vec<_>>();
    let (_, blocked) = crate::core::refuse_blocked(members);
    unsifted
        .into_iter()
        .chain(blocked.iter().map(|r| r.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(conflict: MergeConflict) -> LeftOut {
        LeftOut {
            id: "b2".into(),
            tip: conflict.tip.clone(),
            cause: Cause::Conflicted {
                conflict,
                stacked: false,
            },
        }
    }

    fn conflict() -> MergeConflict {
        MergeConflict {
            tip: "tip-b2".into(),
            base: "base0".into(),
            landing_ref: "local/main".into(),
            ..MergeConflict::default()
        }
    }

    #[test_id(tmjugrh)]
    #[test]
    fn a_base_conflict_line_names_the_landing_ref_and_the_base_files_and_ends_with_its_exit() {
        let line = left(MergeConflict {
            base_files: vec!["worker-git/Cargo.toml".into()],
            round_files: vec!["worker-git/Cargo.toml".into()],
            ..conflict()
        })
        .line("spira");
        assert!(
            line.starts_with(
                "batcher spira: b2 left out of the cut: it does not merge with the base local/main"
            ),
            "{line}"
        );
        assert!(line.contains("worker-git/Cargo.toml"), "{line}");
        assert!(
            line.ends_with("rebasing it onto local/main resolves the base files"),
            "{line}"
        );
        assert!(line.contains("a new tip readmits it"), "{line}");
    }

    #[test_id(tpvuslc)]
    #[test]
    fn a_conflict_with_members_ahead_names_them_and_the_files_and_ends_with_its_exit() {
        let line = left(MergeConflict {
            ahead: vec!["b1".into()],
            round_files: vec!["worker-git/Cargo.toml".into()],
            ..conflict()
        })
        .line("spira");
        assert!(
            line.contains(
                "it does not merge with b1 taken in this cut, in worker-git/Cargo.toml — "
            ),
            "{line}"
        );
        assert!(line.ends_with("a new tip readmits it"), "{line}");
        assert!(line.contains("returns it to REWORK"), "{line}");
    }

    #[test_id(tkyoi3i)]
    #[test]
    fn a_conflict_is_noted_again_only_when_its_members_or_files_differ() {
        let one = left(MergeConflict {
            ahead: vec!["b1".into()],
            round_files: vec!["a".into()],
            ..conflict()
        });
        let other = left(MergeConflict {
            ahead: vec!["b3".into()],
            round_files: vec!["a".into()],
            ..conflict()
        });
        assert_eq!(one.key(), one.clone().key());
        assert_ne!(one.key(), other.key());
        assert_eq!(one.tag(), "merge-conflict");
    }
}
