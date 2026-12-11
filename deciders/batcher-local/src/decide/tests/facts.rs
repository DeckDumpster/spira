use super::kit::*;
use super::*;

/// The argv of each read `Decide` declares, its carried arguments taken from `carried` as the scheduler takes them.
fn declared(carried: &Kept) -> BTreeMap<String, Vec<String>> {
    let carry = serde_json::to_value(carried).unwrap();
    Decide::default()
        .declares()
        .iter()
        .filter_map(|ask| match ask {
            decider::Ask::Read { fact, argv } => Some((
                fact.clone(),
                argv.iter()
                    .map(|a| match a {
                        Arg::Text(t) => t.clone(),
                        Arg::Carried { pointer, initially } => carry
                            .pointer(pointer)
                            .and_then(|v| v.as_str())
                            .unwrap_or(initially)
                            .to_string(),
                        Arg::Ids(_) => String::new(),
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect()
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| p.to_string()).collect()
}

fn asking_for(repo: Repo, asked: &[&str], covered: &[&str]) -> Event {
    snapshot_answer(Snapshot {
        repos: [(R.to_string(), repo)].into(),
        now_ms: NOW,
        rows_asked: asked.iter().map(|i| i.to_string()).collect(),
        rows_covered: covered.iter().map(|i| i.to_string()).collect(),
        ..Snapshot::default()
    })
}

#[test_id(tuqlpbr)]
#[test]
fn a_carried_open_round_is_read_by_id_and_a_fresh_carry_reads_none() {
    let (carry, _) = certifying_b1();
    let reads = declared(&carry);
    assert_eq!(
        reads[&round_fact(0)],
        argv(&["list", "--batches", "--batch", "B1"])
    );
    assert_eq!(
        reads[&round_fact(1)],
        argv(&["list", "--batches", "--batch", NONE])
    );
    assert_eq!(reads[BATCHES], argv(&["list", "--batches", "--window", "1"]));
    let fresh = declared(&Kept::default());
    assert_eq!(fresh[&round_fact(0)][3], NONE);
    assert_eq!(fresh[ROWS_FACT], argv(&["list", "--ids", NONE]));
}

#[test_id(tjdlm4b)]
#[test]
fn the_beads_an_observe_asked_after_are_read_by_id_on_the_next_turn() {
    let wait = turn(
        asking_for(pooled(&[]), &["sp-b", "sp-a", "sp-b"], &[]),
        &Kept::default(),
        &quiet(),
    );
    assert_eq!(declared(&wait.carry)[ROWS_FACT], argv(&["list", "--ids", "sp-a,sp-b"]));
}

#[test_id(tmsgs1y)]
#[test]
fn an_observe_that_asked_after_a_bead_the_facts_did_not_hold_decides_nothing_and_looks_again_at_once() {
    let open = Repo {
        open_round: Some(Round {
            id: "B1".into(),
            members: vec!["b1".into()],
            tips: vec!["tip-b1".into()],
            head: "head0".into(),
            base: "base0".into(),
            worktree: "wt0".into(),
            phase: "opened".into(),
            age_secs: UNDRIVEN_GRACE_S,
            gate_red: vec![("b1".into(), "tip-b1".into(), "red".into())],
            ..Round::default()
        }),
        ..pooled(&[])
    };
    let unseen = turn(
        asking_for(open.clone(), &["b1"], &[]),
        &Kept::default(),
        &quiet(),
    );
    assert!(unseen.effects.is_empty(), "{:?}", names(&unseen));
    assert!(rc_is_idle(&unseen.carry));
    assert_eq!(unseen.next_wake_ms, Some(NOW));
    let seen = turn(
        asking_for(open.clone(), &["b1"], &["b1"]),
        &unseen.carry,
        &quiet(),
    );
    assert!(!seen.effects.is_empty(), "{:?}", names(&seen));
    let still = turn(asking_for(open, &["b1"], &[]), &unseen.carry, &quiet());
    assert_eq!(
        still.next_wake_ms,
        Some(NOW + CADENCE_MS),
        "the same ask is not looked at again at once"
    );
}

fn rc_is_idle(k: &Kept) -> bool {
    k.carry.repos.is_empty()
}

#[test_id(t57fe0z)]
#[test]
fn a_round_carried_this_turn_whose_fact_is_still_empty_is_neither_certified_landed_nor_forgotten() {
    let (carry, unit) = certifying_b1();
    let reads = declared(&carry);
    assert_eq!(reads[&round_fact(0)][3], "B1");
    let empty = Repo {
        live_legs: Some(vec![unit]),
        ..super::carried::unlisted()
    };
    let d = observed(&carry, empty);
    let asked = names(&d);
    for effect in [CERTIFY, LC_CERTIFY, LAND] {
        assert!(!asked.contains(&effect.to_string()), "{asked:?}");
    }
    assert!(!no_batch(&d.carry), "the round is still the carry's");
}

#[test_id(tf8u2ag)]
#[test]
fn a_turn_whose_facts_could_not_be_fetched_asks_no_observe_and_names_the_reason_it_logs_and_looks_again_a_cadence_later() {
    let why = "rows: /want/rows of the carry is None, not a scalar";
    for event in [
        Event::Woke,
        Event::Heard {
            tag: WORK_SUBMITTED.into(),
            body: String::new(),
        },
    ] {
        let decision = Decide::default().decide(&Input {
            event: &event,
            now_ms: NOW,
            facts: Err(why),
            delivered: &[],
            carried: &Kept::default(),
            config: &config_with(Policy::default()),
        });
        assert!(
            !names(&decision).contains(&OBSERVE.to_string()),
            "{:?}",
            names(&decision)
        );
        assert_eq!(decision.next_wake_ms, Some(NOW + CADENCE_MS));
    }
    let line = unavailable_line(why);
    assert!(line.contains(why) && line.contains(NAME), "{line}");
}
