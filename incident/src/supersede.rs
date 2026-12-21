//! A round that lands green on a repo proves the red its earlier rounds filed is over: the
//! "local round red … nothing can land" incidents still open for that repo are closed with the
//! landing as evidence. One whose last recurrence is after the landing, whose mender judged it
//! flaky, or that a builder currently holds (`WORKING`) stays open untouched.

/// The prefix `batcher` gives a local-red incident's external_ref (`basefail-local:<repo>:…`).
pub fn red_ref_prefix(repo: &str) -> String {
    format!("basefail-local:{repo}:")
}

/// Put on an item by any filing that carries a flaky verdict: a recurrence keeps the original text.
pub const FLAKY_LABEL: &str = "mender-flaky";

/// Whether a round-red item's text carries a flaky mender verdict (direct or deadline-settled).
pub fn mender_said_flaky(text: &str) -> bool {
    use lifecycle::mending::{mender_said, settled_at_deadline};
    [mender_said("Flaky"), settled_at_deadline("flaky")]
        .iter()
        .any(|said| text.contains(&format!("red: {said}")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRed {
    pub id: String,
    pub external_ref: Option<String>,
    /// The latest of its filing and `recurrence:N@<time>` stamps, in epoch seconds; `None` if it cannot be read.
    /// A claim or a note moves `updated_at`, which is not a new red.
    pub last_seen: Option<i64>,
    /// A builder holds a live claim (`WORKING` on its lifecycle row).
    pub claimed: bool,
    /// Filed from a round red whose mender judged it flaky; `None` if that cannot be read.
    pub flaky: Option<bool>,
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
        .map(|(b, suites)| {
            let held = match b.flaky {
                Some(true) => Some("mender judged it flaky"),
                None => Some("its mender's verdict cannot be read"),
                Some(false) => None,
            };
            if let Some(why) = held {
                return Outcome::Kept { id: b.id, why };
            }
            if b.claimed {
                return Outcome::Kept {
                    id: b.id,
                    why: "claimed by a builder",
                };
            }
            match b.last_seen {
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
            }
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
                    let claimed = row.status == crate::decide::BeadStatus::InProgress;
                    let is_local_red = row
                        .external_ref
                        .as_deref()
                        .is_some_and(|r| r.starts_with("basefail-local:"));
                    let said = row.labels.iter().any(|l| l == FLAKY_LABEL)
                        || bead
                            .get("title")
                            .and_then(|v| v.as_str())
                            .is_some_and(mender_said_flaky);
                    // The list is brief: only `show` carries the description.
                    let flaky = if said || claimed || !is_local_red {
                        Some(said)
                    } else {
                        self.bd.show(&row.id).map(|shown| {
                            shown
                                .get("description")
                                .and_then(|v| v.as_str())
                                .is_some_and(mender_said_flaky)
                        })
                    };
                    OpenRed {
                        id: row.id,
                        external_ref: row.external_ref,
                        last_seen,
                        claimed,
                        flaky,
                    }
                })
                .collect::<Vec<_>>())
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
            claimed: false,
            flaky: Some(false),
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
            claimed: false,
            flaky: Some(false),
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

    #[test_id(t4br3wt)]
    #[test]
    fn a_flaky_verdict_round_red_stays_open_across_a_later_green_round() {
        let named_cause =
            "fx: local round red (unattributed) on unit-tests red: its mender said Flaky: race in src/store.rs, with no test the registry can disable — nothing can land";
        let bare_flaky =
            "fx: local round red (unattributed) on unit-tests red: its mender said Flaky: , with no test the registry can disable — nothing can land";
        let provisional_flaky = format!(
            "fx: local round red (unattributed) on unit-tests red: {}: timing, with no test the registry can disable — nothing can land",
            lifecycle::mending::settled_at_deadline("flaky")
        );
        let unsure_mentioning_flaky =
            "fx: local round red (unattributed) on unit-tests red: its mender said Unsure: might be flaky or a real bug — nothing can land";
        assert!(mender_said_flaky(named_cause));
        assert!(mender_said_flaky(bare_flaky));
        assert!(mender_said_flaky(&provisional_flaky));
        assert!(!mender_said_flaky(unsure_mentioning_flaky));

        let with_cause = OpenRed {
            flaky: Some(mender_said_flaky(named_cause)),
            ..red("sp-flaky-cause", "fx", "unit-tests", Some(100))
        };
        let without_cause = OpenRed {
            flaky: Some(mender_said_flaky(bare_flaky)),
            ..red("sp-flaky-bare", "fx", "unit-tests", Some(100))
        };
        let provisional = OpenRed {
            flaky: Some(mender_said_flaky(&provisional_flaky)),
            ..red("sp-flaky-prov", "fx", "unit-tests", Some(100))
        };
        let unsure = OpenRed {
            flaky: Some(mender_said_flaky(unsure_mentioning_flaky)),
            ..red("sp-unsure", "fx", "unit-tests", Some(100))
        };
        let f = Fake::of(vec![with_cause, without_cause, provisional, unsure]);
        let out = supersede(&f, "fx", "round-8", "deadbeef", 300).unwrap();
        assert_eq!(
            out,
            vec![
                Outcome::Kept {
                    id: "sp-flaky-cause".into(),
                    why: "mender judged it flaky"
                },
                Outcome::Kept {
                    id: "sp-flaky-bare".into(),
                    why: "mender judged it flaky"
                },
                Outcome::Kept {
                    id: "sp-flaky-prov".into(),
                    why: "mender judged it flaky"
                },
                Outcome::Closed("sp-unsure".into()),
            ]
        );
        assert_eq!(*f.parked.borrow(), ["sp-unsure"]);
        assert_eq!(
            f.closed
                .borrow()
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["sp-unsure"]
        );
    }

    #[test_id(titpa94)]
    #[test]
    fn a_claimed_round_red_is_neither_dropped_nor_held_and_closes_once_released_unless_flaky() {
        let mut held = red("sp-held", "fx", "t1.sh", Some(100));
        held.claimed = true;
        let mut held_flaky = red("sp-held-flaky", "fx", "t2.sh", Some(100));
        held_flaky.claimed = true;
        held_flaky.flaky = Some(true);

        let f = Fake::of(vec![held.clone(), held_flaky.clone()]);
        let out = supersede(&f, "fx", "round-8", "deadbeef", 300).unwrap();
        assert_eq!(
            out,
            vec![
                Outcome::Kept {
                    id: "sp-held".into(),
                    why: "claimed by a builder"
                },
                Outcome::Kept {
                    id: "sp-held-flaky".into(),
                    why: "mender judged it flaky"
                },
            ]
        );
        assert!(f.parked.borrow().is_empty());
        assert!(f.closed.borrow().is_empty());

        // Once the builders release unfinished, the next green round closes the non-flaky one
        // and still keeps the flaky one open.
        held.claimed = false;
        held_flaky.claimed = false;
        let f2 = Fake::of(vec![held, held_flaky]);
        let out2 = supersede(&f2, "fx", "round-9", "cafebabe", 400).unwrap();
        assert_eq!(
            out2,
            vec![
                Outcome::Closed("sp-held".into()),
                Outcome::Kept {
                    id: "sp-held-flaky".into(),
                    why: "mender judged it flaky"
                },
            ]
        );
        assert_eq!(*f2.parked.borrow(), ["sp-held"]);
        assert_eq!(
            f2.closed
                .borrow()
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>(),
            ["sp-held"]
        );
    }

    #[test_id(t8waqmb)]
    #[test]
    fn real_superseder_reads_claims_and_flaky_verdicts_from_the_store() {
        /// `fake::Content`, except that `content show sp-unreadable` fails.
        struct Unreadable(spira_store::lc_call::fake::Content);
        impl spira_store::lc_call::Transport for Unreadable {
            fn exchange(
                &self,
                argv: &[String],
                stdin: Option<&str>,
                timeout: std::time::Duration,
            ) -> Result<spira_store::lc_call::Reply, String> {
                if argv.get(..3)
                    == Some(&["content", "show", "sp-unreadable"].map(String::from)[..])
                {
                    return Err("store away".into());
                }
                self.0.exchange(argv, stdin, timeout)
            }
        }

        let live = vec![
            serde_json::json!({"bead_id": "sp-working", "state": "WORKING", "version": 2}),
            serde_json::json!({"bead_id": "sp-flaky-title", "state": "READY", "version": 1}),
            serde_json::json!({"bead_id": "sp-flaky-body", "state": "READY", "version": 1}),
            serde_json::json!({"bead_id": "sp-plain", "state": "READY", "version": 1}),
            serde_json::json!({"bead_id": "sp-unreadable", "state": "READY", "version": 1}),
        ];
        let rows = vec![
            serde_json::json!({
                "id": "sp-working",
                "title": "fx: local round red (unattributed) on t1 — nothing can land",
                "external_ref": "basefail-local:fx:t1:unattributed:11111111",
                "labels": ["plan"],
                "created_at": "2026-12-05T10:00:00Z",
            }),
            serde_json::json!({
                "id": "sp-flaky-title",
                "title": "fx: local round red (unattributed) on t2 red: its mender said Flaky: race in store.rs, with no test the registry can disable — nothing can land",
                "external_ref": "basefail-local:fx:t2:unattributed:22222222",
                "labels": ["plan"],
                "created_at": "2026-12-05T10:00:00Z",
            }),
            serde_json::json!({
                "id": "sp-flaky-body",
                "title": "fx: local round red (unattributed) on t1,t3 — nothing can land",
                "description": "Repo: fx\nEvidence: t1 red: mend refused; t3 red: its mender said Flaky: shared tmpdir",
                "external_ref": "basefail-local:fx:t1,t3:unattributed:33333333",
                "labels": ["plan"],
                "created_at": "2026-12-05T10:00:00Z",
            }),
            serde_json::json!({
                "id": "sp-plain",
                "title": "fx: local round red (unattributed) on t4 — nothing can land",
                "description": "Repo: fx\nEvidence: t4 red: its mender said Unsure: unknown failure",
                "external_ref": "basefail-local:fx:t4:unattributed:44444444",
                "labels": ["plan"],
                "created_at": "2026-12-05T10:00:00Z",
            }),
            serde_json::json!({
                "id": "sp-unreadable",
                "title": "fx: local round red (unattributed) on t5 — nothing can land",
                "external_ref": "basefail-local:fx:t5:unattributed:55555555",
                "labels": ["plan"],
                "created_at": "2026-12-05T10:00:00Z",
            }),
        ];
        let fake = std::sync::Arc::new(Unreadable(
            spira_store::lc_call::fake::Content::new(rows).with_live(live),
        ));
        let bd = crate::real::RealBd {
            lc: Some(spira_store::lc_call::LcClient::over(fake.clone(), true)),
        };
        let s = RealSuperseder {
            bd: &bd,
            labels: vec!["plan".into()],
        };
        let open = s.open_incidents().unwrap();
        let by = |id: &str| open.iter().find(|r| r.id == id).unwrap().clone();
        assert!(by("sp-working").claimed && by("sp-working").flaky == Some(false));
        assert!(!by("sp-flaky-title").claimed && by("sp-flaky-title").flaky == Some(true));
        assert!(!by("sp-flaky-body").claimed && by("sp-flaky-body").flaky == Some(true));
        assert!(!by("sp-plain").claimed && by("sp-plain").flaky == Some(false));

        assert_eq!(by("sp-unreadable").flaky, None);
        let out = supersede(
            &Fake::of(vec![by("sp-unreadable")]),
            "fx",
            "r",
            "abc",
            i64::MAX,
        );
        assert_eq!(
            out.unwrap(),
            [Outcome::Kept {
                id: "sp-unreadable".into(),
                why: "its mender's verdict cannot be read"
            }]
        );

        // `content show` was only called for the unclaimed local reds whose title did not already say flaky.
        let shown: Vec<String> = fake
            .0
            .requests()
            .into_iter()
            .filter(|a| a.get(..2) == Some(&["content".to_string(), "show".to_string()][..]))
            .filter_map(|a| a.get(2).cloned())
            .collect();
        assert_eq!(shown, ["sp-flaky-body", "sp-plain"]);
    }
}
