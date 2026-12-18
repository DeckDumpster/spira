//! A fake that picks each move by seed from everything the contract lets a builder do, and
//! waits between moves as real sessions did.

use crate::fakes::{ejected_in, Answer, EndAs, Fake, Move, Seen};
use saga::Kind;
use std::collections::VecDeque;

/// Gaps in milliseconds at the 10th, 25th, 50th, 75th, 90th and 99th percentile, from the 9,014
/// calls of the 206 builder and reviewer sagas of the run directory read on 2026-12-17: the time
/// from one call's end to the next call's start, and a call's own duration. Summary numbers only.
const THINK_MS: [u64; 6] = [437, 1156, 2091, 4504, 11219, 95971];
const CALL_MS: [u64; 6] = [202, 399, 566, 1680, 54995, 120_000];
const PERCENTILES: [u64; 6] = [10, 25, 50, 75, 90, 99];

fn draw(rng: &mut sim::Rng, table: &[u64; 6]) -> u64 {
    let p = rng.range(0, 99);
    let mut from = (0, table[0] / 2);
    for (pct, ms) in PERCENTILES.iter().zip(table) {
        if p <= *pct {
            let span = (pct - from.0).max(1);
            return from.1 + (ms - from.1.min(*ms)) * (p - from.0) / span;
        }
        from = (*pct, *ms);
    }
    table[5]
}

fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

const KINDS: [Kind; 8] = [
    Kind::Read,
    Kind::Edit,
    Kind::Delete,
    Kind::Move,
    Kind::Search,
    Kind::Fetch,
    Kind::Think,
    Kind::Other,
];

/// Sessions after which a wanderer stops straying: it builds, submits and ends well.
const SETTLES_BY: usize = 3;

pub struct Wanderer {
    rng: sim::Rng,
    left: u64,
    /// Few sessions ask, so a world is not held on questions at once past what it answers.
    can_ask: bool,
    gap: u64,
    running: bool,
    settled: VecDeque<Move>,
}

impl Wanderer {
    pub fn new(seed: u64, key: &str) -> Wanderer {
        let mut rng = sim::Rng::new(seed ^ hash(key));
        let left = rng.range(4, 40);
        let can_ask = rng.range(0, 6) == 0;
        Wanderer {
            rng,
            left,
            can_ask,
            gap: crate::sitting::STEP_MS,
            running: false,
            settled: VecDeque::new(),
        }
    }

    fn pick(&mut self, seen: &Seen) -> Move {
        let r = &mut self.rng;
        let n = r.range(0, 99);
        match n {
            0..=3 => Move::Say("looking at it".into()),
            4..=6 => Move::Think("which file does this touch".into()),
            7..=21 => Move::Build,
            22..=47 => Move::Call {
                kind: KINDS[r.range(0, 7) as usize],
                name: "Tool".into(),
                input: serde_json::json!({ "n": r.range(0, 999) }),
            },
            48..=49 => Move::Rebase {
                off: format!("sp-x{}", r.range(0, 9)),
            },
            50..=59 => Move::Submit,
            60..=63 if seen.session == 1 && self.can_ask => {
                Move::Ask("which of the two did you mean?".into())
            }
            64..=65 => Move::Begin("cargo build".into()),
            66..=67 => {
                self.running = true;
                Move::Run("cargo test --workspace".into())
            }
            68..=71 if self.running => Move::StillRunning,
            72 => Move::Nonsense("}{ not an entry".into()),
            73 if seen.session == 1 => Move::Vanish,
            74..=84 => Move::Wait,
            85..=88 => Move::End(EndAs::Done("done for now".into())),
            89 if seen.session == 1 => Move::End(EndAs::AccountRefused { resets_at: 7200 }),
            90 if seen.session == 1 => Move::End(EndAs::ToolFailed {
                api_status: Some(529),
            }),
            91 if seen.session == 1 => Move::End(EndAs::ToolFailed { api_status: None }),
            _ => Move::Wait,
        }
    }
}

impl Fake for Wanderer {
    fn next(&mut self, seen: &Seen) -> Move {
        let mv = self.choose(seen);
        self.gap = draw(&mut self.rng, &THINK_MS).max(1_000);
        if matches!(
            mv,
            Move::Build | Move::Call { .. } | Move::Rebase { .. } | Move::Submit | Move::Begin(_)
        ) {
            self.gap += draw(&mut self.rng, &CALL_MS);
        }
        mv
    }

    fn pause_ms(&mut self) -> u64 {
        self.gap
    }
}

impl Wanderer {
    fn choose(&mut self, seen: &Seen) -> Move {
        if let Some((id, _)) = seen.amendments.first() {
            if self.rng.range(0, 9) < 7 {
                return Move::Ack(id.clone());
            }
        }
        if seen.answer == Some(&Answer::Applied) && seen.moves.last() == Some(&Move::Submit) {
            return Move::End(EndAs::Done("submitted".into()));
        }
        if let (Some(Answer::Refused(why)), Some(Move::Submit)) = (seen.answer, seen.moves.last()) {
            if self.rng.range(0, 9) < 6 {
                return match ejected_in(why) {
                    Some(off) => Move::Rebase { off },
                    None => Move::Build,
                };
            }
        }
        if seen.session >= SETTLES_BY || self.left == 0 {
            if self.settled.is_empty() {
                let fix = match (seen.answer, seen.moves.last()) {
                    (Some(Answer::Refused(why)), Some(Move::Submit)) => match ejected_in(why) {
                        Some(off) => Move::Rebase { off },
                        None => Move::Build,
                    },
                    _ => Move::Build,
                };
                self.settled = [fix, Move::Submit].into();
            }
            return self.settled.pop_front().unwrap_or(Move::Wait);
        }
        self.left -= 1;
        self.pick(seen)
    }
}
