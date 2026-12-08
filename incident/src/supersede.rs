//! A round that lands green on a repo proves the red its earlier rounds filed is over: the
//! "local round red … nothing can land" incidents still open for that repo are closed with the
//! landing as evidence. One whose last recurrence is after the landing is a newer red and stays.

/// The prefix `batcher` gives a local-red incident's external_ref (`basefail-local:<repo>:…`).
pub fn red_ref_prefix(repo: &str) -> String {
    format!("basefail-local:{repo}:")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRed {
    pub id: String,
    pub external_ref: Option<String>,
    /// The latest of its filing and `recurrence:N@<time>` stamps, in epoch seconds; `None` if it cannot be read.
    /// A claim or a note moves `updated_at`, which is not a new red.
    pub last_seen: Option<i64>,
}

pub trait Superseder {
    fn open_incidents(&self) -> Result<Vec<OpenRed>, String>;
    /// Withdraw `id` from the claim offer until `until`, so a close that is refused leaves it unoffered.
    fn park(&self, id: &str, until: i64, why: &str) -> Result<(), String>;
    fn close(&self, id: &str, evidence: &str) -> Result<(), String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Closed(String),
    Kept { id: String, why: &'static str },
    Refused { id: String, why: String },
}

/// How long a red a later round cleared stays out of the claim offer while its close is retried.
pub const PARK_SECS: i64 = 3600;

/// The suites a local-red `external_ref` names (`basefail-local:<repo>:<suites>:<kind>:<hash>`).
fn red_suites<'a>(external_ref: &'a str, prefix: &str) -> &'a str {
    external_ref
        .strip_prefix(prefix)
        .and_then(|r| r.split(':').next())
        .unwrap_or("")
}

/// The close reason: its first line is the outcome the lifecycle accepts for an external bead.
fn evidence(repo: &str, round: &str, landing: &str, suites: &str) -> String {
    let ran = if suites.is_empty() {
        String::new()
    } else {
        format!(" with {suites} green")
    };
    format!("already-fixed-by {landing}\nround {round} landed green on {repo} at {landing}{ran}; the red this reported is over")
}

pub fn supersede(
    s: &dyn Superseder,
    repo: &str,
    round: &str,
    landing: &str,
    landed_at: i64,
) -> Result<Vec<Outcome>, String> {
    let prefix = red_ref_prefix(repo);
    Ok(s.open_incidents()?
        .into_iter()
        .filter_map(|b| {
            let suites = red_suites(
                b.external_ref
                    .as_deref()
                    .filter(|r| r.starts_with(&prefix))?,
                &prefix,
            )
            .to_string();
            Some((b, suites))
        })
        .map(|(b, suites)| match b.last_seen {
            Some(t) if t <= landed_at => {
                let reason = evidence(repo, round, landing, &suites);
                let parked = s.park(&b.id, landed_at + PARK_SECS, &reason.replace('\n', "; "));
                match s.close(&b.id, &reason) {
                    Ok(()) => Outcome::Closed(b.id),
                    Err(why) => Outcome::Refused {
                        id: b.id,
                        why: parked
                            .err()
                            .map_or(why.clone(), |p| format!("{why} (not parked: {p})")),
                    },
                }
            }
            Some(_) => Outcome::Kept {
                id: b.id,
                why: "recurred after the landing",
            },
            None => Outcome::Kept {
                id: b.id,
                why: "its last recurrence cannot be read",
            },
        })
        .collect())
}

/// The store as [`Superseder`]: the unfinished incidents, closed through the lifecycle row.
pub struct RealSuperseder<'a> {
    pub bd: &'a crate::real::RealBd,
    /// A red is filed under the incident label or, on a product repo, the plan label.
    pub labels: Vec<String>,
}

/// When the red was last filed: its creation or its latest `recurrence:N@<time>` stamp.
fn last_filed(bead: &serde_json::Value, labels: &[String]) -> Option<i64> {
    let created = bead
        .get("created_at")
        .and_then(|v| v.as_str())
        .and_then(crate::run::parse_iso8601);
    let bumped = labels
        .iter()
        .filter_map(|l| l.strip_prefix("recurrence:")?.split_once('@'))
        .filter_map(|(_, at)| crate::run::parse_iso8601(at));
    bumped.chain(created).max()
}

/// Each red once, however many of the lists hold it.
fn merge_open(lists: Vec<Vec<OpenRed>>) -> Vec<OpenRed> {
    let mut seen = std::collections::HashSet::new();
    lists
        .into_iter()
        .flatten()
        .filter(|b| seen.insert(b.id.clone()))
        .collect()
}

impl Superseder for RealSuperseder<'_> {
    fn open_incidents(&self) -> Result<Vec<OpenRed>, String> {
        let lists = self.labels.iter().map(|label| {
            let rows =
                self.bd
                    .list_beads(crate::decide::Scope::Unfinished, Some(label), None, None)?;
            Ok(rows
                .into_iter()
                .map(|(row, bead)| {
                    let last_seen = last_filed(&bead, &row.labels);
                    OpenRed {
                        id: row.id,
                        external_ref: row.external_ref,
                        last_seen,
                    }
                })
                .collect())
        });
        Ok(merge_open(lists.collect::<Result<_, String>>()?))
    }

    fn park(&self, id: &str, until: i64, why: &str) -> Result<(), String> {
        self.bd
            .with_client(|c| spira_store::lifecycle_row::snooze_on(c, id, until, why, "incident"))
    }

    fn close(&self, id: &str, evidence: &str) -> Result<(), String> {
        spira_store::lifecycle_row::close(id, evidence, "incident", None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        open: Vec<OpenRed>,
        closed: RefCell<Vec<(String, String)>>,
        parked: RefCell<Vec<String>>,
        refuse_unnamed_outcome: bool,
    }

    impl Fake {
        fn of(open: Vec<OpenRed>) -> Fake {
            Fake {
                open,
                closed: Default::default(),
                parked: Default::default(),
                refuse_unnamed_outcome: false,
            }
        }
        fn under_the_lifecycles_close_rule(mut self) -> Fake {
            self.refuse_unnamed_outcome = true;
            self
        }
    }

    impl Superseder for Fake {
        fn open_incidents(&self) -> Result<Vec<OpenRed>, String> {
            Ok(self.open.clone())
        }
        fn park(&self, id: &str, _: i64, _: &str) -> Result<(), String> {
            self.parked.borrow_mut().push(id.into());
            Ok(())
        }
        fn close(&self, id: &str, evidence: &str) -> Result<(), String> {
            if self.refuse_unnamed_outcome {
                let drop = lifecycle::bead::BeadEventKind::Drop {
                    reason: lifecycle::reason::DropReason::ClosedNoBranch,
                };
                if let Some(why) = lifecycle::provenance::refuse_external(&drop, evidence) {
                    return Err(why);
                }
            }
            self.closed.borrow_mut().push((id.into(), evidence.into()));
            Ok(())
        }
    }

    fn red(id: &str, repo: &str, suite: &str, last_seen: Option<i64>) -> OpenRed {
        OpenRed {
            id: id.into(),
            external_ref: Some(format!("basefail-local:{repo}:{suite}:local-tier:1234abcd")),
            last_seen,
        }
    }

    #[test_id(tsxn5ly)]
    #[test]
    fn a_green_landing_closes_every_earlier_round_red_of_its_repo_naming_the_landing() {
        let f = Fake::of(vec![
            red("sp-a", "fx", "t1.sh", Some(100)),
            red("sp-b", "fx", "t2.sh", Some(200)),
        ]);
        let out = supersede(&f, "fx", "round-7", "deadbeef", 300).unwrap();
        assert_eq!(
            out,
            vec![
                Outcome::Closed("sp-a".into()),
                Outcome::Closed("sp-b".into())
            ]
        );
        let closed = f.closed.borrow();
        assert_eq!(closed.len(), 2);
        assert!(
            closed.iter().all(|(_, e)| e.contains("deadbeef")),
            "{closed:?}"
        );
    }

    #[test_id(trbr70j)]
    #[test]
    fn a_red_in_the_plan_lane_is_closed_with_the_incident_lanes_and_one_in_both_lists_once() {
        let incident = vec![
            red("sp-i", "fx", "t1.sh", Some(100)),
            red("sp-both", "fx", "t2.sh", Some(100)),
        ];
        let plan = vec![
            red("sp-both", "fx", "t2.sh", Some(100)),
            red("sp-plan", "fx", "t3.sh", Some(100)),
        ];
        let f = Fake::of(merge_open(vec![incident, plan]));
        let out = supersede(&f, "fx", "round-7", "deadbeef", 300).unwrap();
        assert_eq!(
            out,
            ["sp-i", "sp-both", "sp-plan"].map(|i| Outcome::Closed(i.into()))
        );
    }

    #[test_id(ty0dti9)]
    #[test]
    fn a_red_of_another_repo_a_newer_red_and_one_with_no_readable_time_stay_open() {
        let mut other = red("sp-o", "other", "t.sh", Some(1));
        other.external_ref = Some("basefail-local:other:t.sh:x:1".into());
        let plain = OpenRed {
            id: "sp-p".into(),
            external_ref: Some("land-deploy-fault:fx:abc".into()),
            last_seen: Some(1),
        };
        let f = Fake::of(vec![
            other,
            plain,
            red("sp-new", "fx", "t.sh", Some(301)),
            red("sp-nil", "fx", "t.sh", None),
        ]);
        let out = supersede(&f, "fx", "round-7", "deadbeef", 300).unwrap();
        assert_eq!(
            out,
            vec![
                Outcome::Kept {
                    id: "sp-new".into(),
                    why: "recurred after the landing"
                },
                Outcome::Kept {
                    id: "sp-nil".into(),
                    why: "its last recurrence cannot be read"
                },
            ]
        );
        assert!(f.closed.borrow().is_empty());
    }

    #[test_id(tnwsgoh)]
    #[test]
    fn a_later_green_landing_closes_a_red_under_the_lifecycles_rule_for_external_beads_naming_round_head_and_suites(
    ) {
        let f = Fake::of(vec![red("sp-a", "fx", "workspace-build,t2", Some(100))])
            .under_the_lifecycles_close_rule();
        let out = supersede(&f, "fx", "round-7", "deadbeef", 300).unwrap();
        assert_eq!(out, vec![Outcome::Closed("sp-a".into())]);
        let closed = f.closed.borrow();
        let reason = &closed[0].1;
        assert!(
            ["round-7", "deadbeef", "workspace-build,t2"]
                .iter()
                .all(|n| reason.contains(n)),
            "{reason}"
        );
        assert_eq!(
            lifecycle::provenance::parse_close_reason(reason),
            Some(lifecycle::provenance::ExternalOutcome::AlreadyFixedBy(
                "deadbeef".into()
            ))
        );
    }

    #[test_id(t2fbn7s)]
    #[test]
    fn a_red_is_withdrawn_from_the_claim_offer_before_its_close_is_attempted_and_stays_so_when_refused(
    ) {
        let f = Fake::of(vec![
            red("sp-a", "fx", "t1.sh", Some(100)),
            red("sp-new", "fx", "t1.sh", Some(301)),
        ]);
        let mut refused = Fake::of(f.open.clone());
        refused.refuse_unnamed_outcome = true;
        let out = supersede(&refused, "fx", "round-7", "deadbeef", 300).unwrap();
        assert!(matches!(out[0], Outcome::Closed(_)));
        assert_eq!(
            *refused.parked.borrow(),
            ["sp-a"],
            "only the cleared red is parked; the re-filed one stays offered"
        );
    }

    #[test_id(tt9tahh)]
    #[test]
    fn a_claim_or_note_after_the_red_does_not_move_when_it_was_last_filed_but_a_recurrence_does() {
        let at = |t: &str| crate::run::parse_iso8601(t).unwrap();
        let bead = serde_json::json!({ "created_at": "2026-12-05T10:00:00Z", "updated_at": "2026-12-05T12:00:00Z" });
        assert_eq!(
            last_filed(&bead, &["spira".into()]),
            Some(at("2026-12-05T10:00:00Z"))
        );
        let refiled = ["recurrence:2@2026-12-05T14:00:00Z".to_string()];
        assert_eq!(
            last_filed(&bead, &refiled),
            Some(at("2026-12-05T14:00:00Z"))
        );
    }
}
