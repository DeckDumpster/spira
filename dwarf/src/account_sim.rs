//! The account pick proven over random accounts, costs, noise and loads, and judged against the
//! rules it replaces.

use crate::account_pick::{choose, highest, Acct, Params, TEST_PARAMS};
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
        last: (r.next() < 0.8).then(|| r.below(4) as u64),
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
    let eligible = |a: &Acct| {
        let held = a.five.is_some_and(|f| f >= 0.9 || a.costs.five.is_none());
        a.week.is_some() && pays(a) && (a.running == 0 || !held)
    };
    let plenty = |a: &Acct| {
        let (cw, ch) = cost(a);
        let week = a
            .week
            .is_some_and(|w| 1.0 - w - a.running as f64 * cw >= (a.week_hours / WEEK).min(1.0));
        let five = a.five.is_none_or(|f| {
            1.0 - f - a.running as f64 * ch * (a.five_hours / 0.75).min(1.0) >= P.plenty_five
        });
        eligible(a) && week && five
    };
    let turn = (0..accts.len())
        .filter(|i| plenty(&accts[*i]))
        .min_by_key(|i| (accts[*i].running, accts[*i].last, *i));
    if turn.is_some() && picked != turn {
        v.push(format!("{picked:?} picked when it is the turn of {turn:?}"));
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
        last: None,
    };
    assert!(!violations(&[near], Some(0)).is_empty());
    let idle = Acct { running: 0, ..near };
    assert!(!violations(&[idle], None).is_empty());
    let fresh = Acct {
        week_hours: 100.0,
        five: Some(0.1),
        ..idle
    };
    let had = Acct {
        last: Some(1),
        ..fresh
    };
    assert!(
        !violations(&[had, fresh], Some(0)).is_empty(),
        "out of turn"
    );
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
            last: None,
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
    /// When each rune was last given a session here.
    last: [Option<u64>; 2],
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rule {
    Before,
    Room,
    FixedCosts,
    /// The highest score alone, with the averages.
    Score,
    /// The rule as shipped: turns among those with plenty, else the highest score.
    Turns,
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

fn choose_for(rule: Rule, accts: &[&SimAcct], now: f64, rune: usize) -> Option<usize> {
    let seen: Vec<Acct> = accts
        .iter()
        .map(|a| Acct {
            week: Some(quantised(a.wu)),
            week_hours: a.week_reset - now,
            five: a.five_reset.map(|_| quantised(a.fu)),
            five_hours: a.five_reset.map_or(0.0, |r| r - now),
            running: a.beads.len(),
            costs: match rule {
                Rule::Score | Rule::Turns => a.learned.costs,
                _ => Costs {
                    five: Some(0.07),
                    week: Some(0.01),
                    ..Costs::default()
                },
            },
            last: a.last[rune],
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
        Rule::FixedCosts | Rule::Score => highest(&choose(&seen, &P).1),
        Rule::Turns => choose(&seen, &P).0,
    }
}

/// Moves one account on by `dt` hours to `t`: its windows reset, its sessions use it and end.
fn advance(a: &mut SimAcct, t: f64, dt: f64, out: &mut Outcome) {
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
        a.wu += a.cw * b.2 * dt / b.1;
        if a.five_reset.is_some() {
            a.fu += a.ch * b.2 * dt / b.1;
        }
        b.0 -= dt;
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

fn start(a: &mut SimAcct, dur: f64, mult: f64) {
    let rd = reading(a);
    observe(&mut a.learned, &rd, P.samples);
    a.beads.push((dur, dur, mult));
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
                last: [None; 2],
            }
        })
        .collect();
    let load = 2 + r.below(7);
    let mut out = Outcome::default();
    let mut t = 0.0;
    let mut count = 0;
    while t < WEEK {
        for a in &mut accts {
            advance(a, t, DT, &mut out);
        }
        while accts.iter().map(|a| a.beads.len()).sum::<usize>() < load {
            let Some(i) = choose_for(rule, &accts.iter().collect::<Vec<_>>(), t, 0) else {
                break;
            };
            let dur = r.between(0.25, 1.25);
            let mult = r.between(0.7, 1.3);
            count += 1;
            accts[i].last[0] = Some(count);
            start(&mut accts[i], dur, mult);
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
fn the_shipped_rule_cuts_off_no_more_than_the_score_alone_and_beats_every_older_rule() {
    let figures: Vec<_> = [
        Rule::Before,
        Rule::Room,
        Rule::FixedCosts,
        Rule::Score,
        Rule::Turns,
    ]
    .into_iter()
    .map(|r| (r, judged(r)))
    .collect();
    eprintln!(
        "(cut off share, account-weeks expired unused, sessions finished) per world: {figures:#?}"
    );
    let of = |r: Rule| figures.iter().find(|f| f.0 == r).expect("judged").1;
    let (score, turns) = (of(Rule::Score), of(Rule::Turns));
    for new in [score, turns] {
        for old in [Rule::Before, Rule::Room, Rule::FixedCosts] {
            assert!(new.0 < of(old).0, "cut off vs {old:?}: {figures:?}");
        }
        for old in [Rule::Before, Rule::Room] {
            assert!(new.1 < of(old).1, "expired vs {old:?}: {figures:?}");
            assert!(new.2 > of(old).2, "finished vs {old:?}: {figures:?}");
        }
    }
    assert!(turns.0 <= score.0, "cut off: {figures:?}");
}

const BUILDER: usize = 0;
const OTHER: usize = 1;
/// builder, builder2, builder3 and agy, as they stood on the day turns were asked for.
const FOUR: usize = 4;
const AGY: usize = 3;
const STEP: f64 = 0.05;

fn four() -> Vec<SimAcct> {
    let acct = |wu: f64, week_reset: f64, cw: f64, ch: f64, five_reset: Option<f64>| SimAcct {
        week_reset,
        five_reset,
        cw,
        ch,
        wu,
        fu: 0.0,
        beads: vec![],
        learned: State::default(),
        last: [None; 2],
    };
    vec![
        acct(0.12, 58.0, 0.002, 0.0, None),
        acct(0.0, 164.0, 0.002, 0.0, None),
        acct(0.0, 168.0, 0.002, 0.0, None),
        acct(0.0, 131.0, 0.03, 0.22, Some(FIVE)),
    ]
}

#[derive(Default, Debug)]
struct Balance {
    /// Per rune, the longest any account it may use went without one of its sessions, in hours,
    /// averaged over the runs.
    gap: [f64; 2],
    /// Most sessions in a row on one account.
    row: usize,
    share: [f64; FOUR],
    agy_gap: f64,
    cut: f64,
}

/// A week on the four accounts: `rate` sessions asked for an hour, or `None` for six at once and
/// a queue that is never empty. Half are the builder's, which alone may use agy.
fn balance(rule: Rule, rate: Option<f64>) -> Balance {
    const RUNS: u64 = 24;
    let mut sum = Balance::default();
    let mut shares = [0usize; FOUR];
    let mut out = Outcome::default();
    for seed in 0..RUNS {
        let mut r = Rng(seed);
        let mut accts = four();
        let mut waiting: Vec<usize> = vec![];
        let (mut count, mut row, mut prev) = (0, 0, FOUR);
        let mut since = [[0.0f64; FOUR]; 2];
        let mut gap = [[0.0f64; FOUR]; 2];
        let (mut agy_since, mut agy_gap) = (0.0f64, 0.0f64);
        let mut t = 0.0;
        let kind = |r: &mut Rng| if r.next() < 0.5 { BUILDER } else { OTHER };
        while t < WEEK {
            for a in &mut accts {
                advance(a, t, STEP, &mut out);
            }
            if let Some(rate) = rate {
                if r.next() < rate * STEP {
                    waiting.push(kind(&mut r));
                }
            }
            while accts.iter().map(|a| a.beads.len()).sum::<usize>() < 6 {
                if rate.is_none() && waiting.is_empty() {
                    waiting.push(kind(&mut r));
                }
                let Some(&rune) = waiting.first() else {
                    break;
                };
                let may: Vec<usize> = (0..FOUR).filter(|i| rune == BUILDER || *i != AGY).collect();
                let seen: Vec<&SimAcct> = may.iter().map(|i| &accts[*i]).collect();
                let Some(i) = choose_for(rule, &seen, t, rune).map(|i| may[i]) else {
                    break;
                };
                waiting.remove(0);
                count += 1;
                accts[i].last[rune] = Some(count);
                shares[i] += 1;
                row = if prev == i { row + 1 } else { 1 };
                prev = i;
                sum.row = sum.row.max(row);
                gap[rune][i] = gap[rune][i].max(t - since[rune][i]);
                since[rune][i] = t;
                if i == AGY {
                    agy_gap = agy_gap.max(t - agy_since);
                    agy_since = t;
                }
                let dur = r.between(0.375, 1.35);
                let mult = r.between(0.5, 1.5);
                start(&mut accts[i], dur, mult);
            }
            t += STEP;
        }
        for rune in [BUILDER, OTHER] {
            let longest = (0..FOUR)
                .filter(|i| rune == BUILDER || *i != AGY)
                .map(|i| gap[rune][i].max(WEEK - since[rune][i]))
                .fold(0.0, f64::max);
            sum.gap[rune] += longest / RUNS as f64;
        }
        sum.agy_gap += agy_gap.max(WEEK - agy_since) / RUNS as f64;
    }
    let total: usize = shares.iter().sum();
    sum.share = shares.map(|n| n as f64 / total as f64);
    sum.cut = out.cut / (out.cut + out.finished);
    sum
}

fn unbalanced(b: &Balance) -> Vec<String> {
    let mut v = vec![];
    for rune in [BUILDER, OTHER] {
        if b.gap[rune] > 24.0 {
            v.push(format!(
                "rune {rune} left an account out for {} h",
                b.gap[rune]
            ));
        }
    }
    if b.row > 10 {
        v.push(format!("{} sessions in a row on one account", b.row));
    }
    v
}

#[test_id(tas0005)]
#[test]
fn with_room_everywhere_no_account_is_left_out_for_long_nor_takes_a_long_run_of_sessions() {
    for (load, rate) in [("quiet", Some(1.5)), ("busy", None)] {
        let before = balance(Rule::Score, rate);
        let now = balance(Rule::Turns, rate);
        eprintln!("{load}, score alone: {before:?}\n{load}, turns: {now:?}");
        assert!(
            !unbalanced(&before).is_empty(),
            "the check finds nothing in the score alone: {before:?}"
        );
        assert_eq!(unbalanced(&now), Vec::<String>::new(), "{load}: {now:?}");
    }
}
