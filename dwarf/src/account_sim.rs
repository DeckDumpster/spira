//! The account pick proven over random accounts, costs, noise and loads, and judged against the
//! rules it replaces.

use crate::account_pick::{choose, Acct, Params, TEST_PARAMS};
use crate::builder_load::{ended, observe, Costs, State};
use spira_config::claude_usage::{Held, Reading};
use spira_test_id::test_id;

const P: Params = TEST_PARAMS;
const DT: f64 = 0.25;
const WEEK: f64 = 168.0;
const FIVE: f64 = 5.0;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next()
    }
    fn below(&mut self, n: usize) -> usize {
        ((self.next() * n as f64) as usize).min(n - 1)
    }
}

fn random_acct(r: &mut Rng) -> Acct {
    let seen = r.next() < 0.7;
    let hot = r.next() < 0.3;
    Acct {
        week: (r.next() < 0.95).then(|| r.between(0.0, 1.0)),
        week_hours: r.between(0.0, WEEK),
        five: (r.next() < 0.7).then(|| {
            if hot {
                r.between(0.85, 1.0)
            } else {
                r.between(0.0, 1.0)
            }
        }),
        five_hours: r.between(0.0, FIVE),
        running: r.below(4),
        costs: if seen {
            Costs {
                five: Some(r.between(0.02, 0.2)),
                week: Some(r.between(0.002, 0.04)),
                ..Costs::default()
            }
        } else {
            Costs::default()
        },
    }
}

fn violations(accts: &[Acct], picked: Option<usize>) -> Vec<String> {
    let mut v = vec![];
    let cost = |a: &Acct| {
        (
            a.costs.week.unwrap_or(P.week_cost),
            a.costs.five.unwrap_or(P.five_cost),
        )
    };
    let pays = |a: &Acct| {
        let (cw, ch) = cost(a);
        let week = a
            .week
            .is_some_and(|w| 1.0 - w - a.running as f64 * cw >= cw);
        let five = a.five.is_none_or(|f| {
            let c = ch * (a.five_hours / 0.75).min(1.0);
            1.0 - f - a.running as f64 * c >= c
        });
        week && five
    };
    if let Some(i) = picked {
        let a = &accts[i];
        if a.five.is_some_and(|f| f >= 0.9) && a.running >= 1 {
            v.push(format!("a second session on {i}, within 10% of its 5h cap"));
        }
        if !pays(a) {
            v.push(format!(
            "{i} cannot pay for a session by its averages, or the default cost where it has none"
        ));
        }
        if a.week.is_none() {
            v.push(format!("{i} has no reading"));
        }
    } else if let Some(i) = accts.iter().position(|a| {
        let held = a.five.is_some_and(|f| f >= 0.9 || a.costs.five.is_none());
        a.week.is_some() && pays(a) && (a.running == 0 || !held)
    }) {
        v.push(format!("none picked while {i} is eligible"));
    }
    v
}

#[test_id(tas0001)]
#[test]
fn a_check_of_the_invariants_finds_a_planted_offender() {
    let near = Acct {
        week: Some(0.1),
        week_hours: 50.0,
        five: Some(0.95),
        five_hours: 3.0,
        running: 1,
        costs: Costs {
            five: Some(0.01),
            week: Some(0.01),
            ..Costs::default()
        },
    };
    assert!(!violations(&[near], Some(0)).is_empty());
    let idle = Acct { running: 0, ..near };
    assert!(!violations(&[idle], None).is_empty());
}

#[test_id(tas0002)]
#[test]
fn for_every_seed_the_pick_keeps_its_invariants() {
    for seed in 0..6000u64 {
        let mut r = Rng(seed);
        let n = 1 + r.below(5);
        let accts: Vec<Acct> = (0..n).map(|_| random_acct(&mut r)).collect();
        let (picked, scores) = choose(&accts, &P);
        let shown = || format!("seed {seed}: picked {picked:?} of {accts:#?}");
        let bad = violations(&accts, picked);
        assert!(bad.is_empty(), "{bad:?} {}", shown());
        assert_eq!(
            (picked, scores),
            choose(&accts, &P),
            "not deterministic: {}",
            shown()
        );

        let later = accts[0];
        let sooner = Acct {
            week_hours: later.week_hours * r.next(),
            five_hours: later.five_hours * r.next(),
            ..later
        };
        let (_, v) = choose(&[later, sooner], &P);
        if let (Ok(l), Ok(s)) = (&v[0], &v[1]) {
            assert!(
                s.score >= l.score,
                "seed {seed}: sooner {s:?} below later {l:?}"
            );
        }
    }
}

/// Sessions a pool of five runs on three accounts with no cost seen, each with `five` as its
/// 5h window's use.
fn pooled(five: Option<f64>) -> Vec<usize> {
    let mut accts = vec![
        Acct {
            week: Some(0.1),
            week_hours: 100.0,
            five,
            five_hours: 3.0,
            running: 0,
            costs: Costs::default(),
        };
        3
    ];
    for _ in 0..5 {
        if let Some(i) = choose(&accts, &P).0 {
            accts[i].running += 1;
        }
    }
    accts.iter().map(|a| a.running).collect()
}

#[test_id(tas0004)]
#[test]
fn three_accounts_with_no_cost_carry_the_pool_of_five_unless_a_5h_cost_is_unseen() {
    assert_eq!(pooled(None).iter().sum::<usize>(), 5);
    assert_eq!(pooled(Some(0.1)), [1, 1, 1]);
}

struct SimAcct {
    week_reset: f64,
    five_reset: Option<f64>,
    cw: f64,
    ch: f64,
    wu: f64,
    fu: f64,
    beads: Vec<(f64, f64, f64)>,
    learned: State,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rule {
    Before,
    Room,
    FixedCosts,
    Averages,
}

#[derive(Default, Clone, Copy, Debug)]
struct Outcome {
    finished: f64,
    cut: f64,
    expired: f64,
}

fn quantised(u: f64) -> f64 {
    (u * 1000.0).round() / 1000.0
}

fn reading(a: &SimAcct) -> Reading {
    let held = |u: f64, reset: f64| Held {
        util: quantised(u),
        reset: (reset * 3600.0) as i64,
        observed_at: 0,
    };
    Reading {
        five_hour: a.five_reset.map(|r| held(a.fu, r)),
        seven_day: Some(held(a.wu, a.week_reset)),
        held_at: None,
    }
}

fn choose_for(rule: Rule, accts: &[SimAcct], now: f64) -> Option<usize> {
    let seen: Vec<Acct> = accts
        .iter()
        .map(|a| Acct {
            week: Some(quantised(a.wu)),
            week_hours: a.week_reset - now,
            five: a.five_reset.map(|_| quantised(a.fu)),
            five_hours: a.five_reset.map_or(0.0, |r| r - now),
            running: a.beads.len(),
            costs: match rule {
                Rule::Averages => a.learned.costs,
                _ => Costs {
                    five: Some(0.07),
                    week: Some(0.01),
                    ..Costs::default()
                },
            },
        })
        .collect();
    match rule {
        Rule::Before => {
            let room = |a: &Acct| 1.0 - a.week.unwrap_or(0.0).max(a.five.unwrap_or(0.0));
            let (i, best) = seen
                .iter()
                .enumerate()
                .map(|(i, a)| (i, room(a)))
                .fold((0, f64::MIN), |b, c| if c.1 > b.1 { c } else { b });
            (best > 0.0).then_some(i)
        }
        Rule::Room => {
            let free = |a: &Acct| {
                let sessions = [
                    a.five.map(|f| (1.0 - f) / 0.1),
                    a.week.map(|w| (1.0 - w) / 0.01),
                ]
                .into_iter()
                .flatten()
                .fold(f64::MAX, f64::min);
                sessions - a.running as f64
            };
            let mut best: Option<(usize, f64)> = None;
            for (i, a) in seen.iter().enumerate() {
                let f = free(a);
                if f >= 1.0 && best.is_none_or(|(_, b)| f > b) {
                    best = Some((i, f));
                }
            }
            best.map(|(i, _)| i)
        }
        Rule::FixedCosts | Rule::Averages => choose(&seen, &P).0,
    }
}

fn run_world(seed: u64, rule: Rule) -> Outcome {
    let mut r = Rng(seed.wrapping_mul(7919) + 1);
    let mut accts: Vec<SimAcct> = (0..2 + r.below(4))
        .map(|_| {
            let cw = r.between(0.004, 0.03);
            SimAcct {
                week_reset: r.between(6.0, WEEK),
                five_reset: (r.next() < 0.7).then(|| r.between(0.5, FIVE)),
                cw,
                ch: cw * r.between(4.0, 12.0),
                wu: r.between(0.0, 0.3),
                fu: r.between(0.0, 0.5),
                beads: vec![],
                learned: State::default(),
            }
        })
        .collect();
    let load = 2 + r.below(7);
    let mut out = Outcome::default();
    let mut t = 0.0;
    while t < WEEK {
        for a in &mut accts {
            if t >= a.week_reset {
                out.expired += 1.0 - a.wu;
                a.wu = 0.0;
                a.week_reset += WEEK;
            }
            if a.five_reset.is_some_and(|f| t >= f) {
                a.fu = 0.0;
                a.five_reset = a.five_reset.map(|f| f + FIVE);
            }
            for b in &mut a.beads {
                a.wu += a.cw * b.2 * DT / b.1;
                if a.five_reset.is_some() {
                    a.fu += a.ch * b.2 * DT / b.1;
                }
                b.0 -= DT;
            }
            if a.wu >= 1.0 || a.fu >= 1.0 {
                out.cut += a.beads.len() as f64;
                a.wu = a.wu.min(1.0);
                a.fu = a.fu.min(1.0);
                a.beads.clear();
            } else {
                let before = a.beads.len();
                a.beads.retain(|b| b.0 > 0.0);
                for _ in a.beads.len()..before {
                    out.finished += 1.0;
                    ended(&mut a.learned);
                }
                let rd = reading(a);
                observe(&mut a.learned, &rd, P.samples);
            }
        }
        while accts.iter().map(|a| a.beads.len()).sum::<usize>() < load {
            let Some(i) = choose_for(rule, &accts, t) else {
                break;
            };
            let dur = r.between(0.25, 1.25);
            let mult = r.between(0.7, 1.3);
            let a = &mut accts[i];
            let rd = reading(a);
            observe(&mut a.learned, &rd, P.samples);
            a.beads.push((dur, dur, mult));
        }
        t += DT;
    }
    out
}

fn judged(rule: Rule) -> (f64, f64, f64) {
    let mut sum = Outcome::default();
    for seed in 0..300 {
        let o = run_world(seed, rule);
        sum.finished += o.finished;
        sum.cut += o.cut;
        sum.expired += o.expired;
    }
    (
        sum.cut / (sum.cut + sum.finished),
        sum.expired / 300.0,
        sum.finished / 300.0,
    )
}

#[test_id(tas0003)]
#[test]
fn the_rule_with_averages_cuts_off_fewer_than_every_older_rule_and_expires_and_finishes_more_than_the_two_it_replaces(
) {
    let figures: Vec<_> = [Rule::Before, Rule::Room, Rule::FixedCosts, Rule::Averages]
        .into_iter()
        .map(|r| (r, judged(r)))
        .collect();
    eprintln!(
        "(cut off share, account-weeks expired unused, sessions finished) per world: {figures:#?}"
    );
    let of = |r: Rule| figures.iter().find(|f| f.0 == r).expect("judged").1;
    let new = of(Rule::Averages);
    for old in [Rule::Before, Rule::Room, Rule::FixedCosts] {
        assert!(new.0 < of(old).0, "cut off vs {old:?}: {figures:?}");
    }
    for old in [Rule::Before, Rule::Room] {
        assert!(new.1 < of(old).1, "expired vs {old:?}: {figures:?}");
        assert!(new.2 > of(old).2, "finished vs {old:?}: {figures:?}");
    }
}
