//! What goes wrong in the pretend world, and when. Chance is drawn from the run's seed: whether
//! an ask fails depends only on the seed, the name asked and how often it was asked, never on the
//! order other asks came in, so the same seed plays the same run.

use std::sync::Mutex;

use crate::Rng;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Failure {
    StepEndsBadly,
    NoAnswer,
    Refused,
    AnswerLost,
    LateAnswer,
    Twice,
    Restart,
}

pub const ALL: [Failure; 7] = [
    Failure::StepEndsBadly,
    Failure::NoAnswer,
    Failure::Refused,
    Failure::AnswerLost,
    Failure::LateAnswer,
    Failure::Twice,
    Failure::Restart,
];

impl Failure {
    pub fn name(self) -> &'static str {
        match self {
            Failure::StepEndsBadly => "step-ends-badly",
            Failure::NoAnswer => "no-answer",
            Failure::Refused => "refused",
            Failure::AnswerLost => "answer-lost",
            Failure::LateAnswer => "late-answer",
            Failure::Twice => "twice",
            Failure::Restart => "restart",
        }
    }

    pub fn parse(s: &str) -> Result<Failure, String> {
        ALL.into_iter().find(|f| f.name() == s).ok_or_else(|| {
            let known: Vec<&str> = ALL.iter().map(|f| f.name()).collect();
            format!("no failure named {s:?}; they are {known:?}")
        })
    }
}

/// A bad spell: for `service`, every ask in `from..to` gets `failure` (refused or no answer).
#[derive(Clone, Debug)]
pub struct Spell {
    pub service: String,
    pub from: u64,
    pub to: u64,
    pub failure: Failure,
}

/// One exact failure: the first thing named `on` (an effect, a unit's task, a topic) at or after
/// `at`. A restart names nothing.
#[derive(Clone, Debug)]
pub struct Moment {
    pub on: String,
    pub at: u64,
    pub failure: Failure,
}

/// How a step that ends badly ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Failed,
    Killed,
}

/// The one service an effect belongs to: the first word of its name.
pub fn service_of(effect: &str) -> &str {
    effect.split('.').next().unwrap_or(effect)
}

const ASK_ONE_IN: u64 = 40;
const LEG_ONE_IN: u64 = 4;
const TWICE_ONE_IN: u64 = 25;

#[derive(Default)]
struct Book {
    asked: std::collections::BTreeMap<String, u64>,
    fired: Vec<bool>,
    stale: std::collections::BTreeMap<String, String>,
    seen: Vec<(u64, Failure, String)>,
}

#[derive(Default)]
pub struct Weather {
    seed: u64,
    chance: bool,
    /// Nothing chancy happens at or after this time; a run goes on past it.
    until: u64,
    spells: Vec<Spell>,
    moments: Vec<Moment>,
    restarts: Vec<u64>,
    book: Mutex<Book>,
}

fn mixed(seed: u64, name: &str, ordinal: u64) -> u64 {
    let h = name.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    Rng::new(seed ^ h ^ ordinal.wrapping_mul(0x9E37_79B9)).next_u64()
}

impl Weather {
    /// No failure, ever.
    pub fn calm() -> Weather {
        Weather::default()
    }

    /// Chance from `seed`: a few bad spells, single failures, and perhaps one restart, all over
    /// before `until`.
    pub fn from_seed(seed: u64, until: u64, services: &[&str]) -> Weather {
        let mut rng = Rng::new(seed ^ 0x5eed_0f_5ea5);
        let mut spells = vec![];
        if !services.is_empty() && until > 0 {
            for _ in 0..rng.range(0, 2) {
                let service = services[rng.range(0, services.len() as u64 - 1) as usize];
                let from = rng.range(0, until.saturating_sub(1));
                let to = (from + rng.range(60_000, 360_000)).min(until);
                let failure = [Failure::Refused, Failure::NoAnswer][rng.range(0, 1) as usize];
                spells.push(Spell {
                    service: service.into(),
                    from,
                    to,
                    failure,
                });
            }
        }
        let restarts = if until > 0 && rng.range(0, 3) == 0 {
            vec![rng.range(1, until)]
        } else {
            vec![]
        };
        Weather {
            seed,
            chance: true,
            until,
            spells,
            restarts,
            ..Weather::default()
        }
    }

    pub fn with_spell(mut self, s: Spell) -> Weather {
        self.until = self.until.max(s.to);
        self.spells.push(s);
        self
    }

    pub fn with_moment(mut self, m: Moment) -> Weather {
        if m.failure == Failure::Restart {
            self.restarts.push(m.at);
        } else {
            self.moments.push(m);
        }
        self.restarts.sort_unstable();
        self
    }

    pub fn spells(&self) -> &[Spell] {
        &self.spells
    }

    pub fn restarts(&self) -> Vec<u64> {
        self.restarts.clone()
    }

    /// The last instant anything bad is scheduled or may be drawn.
    pub fn last_bad(&self) -> u64 {
        let moments = self.moments.iter().map(|m| m.at);
        self.spells
            .iter()
            .map(|s| s.to)
            .chain(moments)
            .chain(self.restarts.iter().copied())
            .chain(self.chance.then_some(self.until))
            .max()
            .unwrap_or(0)
    }

    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn scripted(&self, book: &mut Book, on: &str, now: u64, of: &[Failure]) -> Option<Failure> {
        book.fired.resize(self.moments.len(), false);
        let i = self.moments.iter().enumerate().position(|(i, m)| {
            !book.fired[i] && m.on == on && m.at <= now && of.contains(&m.failure)
        })?;
        book.fired[i] = true;
        Some(self.moments[i].failure)
    }

    fn note(book: &mut Book, now: u64, f: Failure, on: &str) -> Option<Failure> {
        book.seen.push((now, f, on.into()));
        Some(f)
    }

    fn ordinal(book: &mut Book, key: &str) -> u64 {
        let n = book.asked.entry(key.into()).or_insert(0);
        *n += 1;
        *n
    }

    /// What befalls this ask of `effect` at `now`: a refusal, no answer, a lost answer or a late one.
    pub fn effect(&self, effect: &str, now: u64) -> Option<Failure> {
        let mut book = self.book();
        let n = Self::ordinal(&mut book, effect);
        let of = [
            Failure::Refused,
            Failure::NoAnswer,
            Failure::AnswerLost,
            Failure::LateAnswer,
        ];
        if let Some(f) = self.scripted(&mut book, effect, now, &of) {
            return Self::note(&mut book, now, f, effect);
        }
        let service = service_of(effect);
        if let Some(s) = self
            .spells
            .iter()
            .find(|s| s.service == service && (s.from..s.to).contains(&now))
        {
            return Self::note(&mut book, now, s.failure, effect);
        }
        if !self.chance || now >= self.until {
            return None;
        }
        let draw = mixed(self.seed, effect, n);
        (draw % ASK_ONE_IN == 0).then(|| {
            let f = [
                Failure::NoAnswer,
                Failure::AnswerLost,
                Failure::LateAnswer,
                Failure::Refused,
            ][((draw / ASK_ONE_IN) % 4) as usize];
            Self::note(&mut book, now, f, effect)
        })?
    }

    /// How the leg of `task` that starts at `now` ends, when it ends badly.
    pub fn leg(&self, task: &str, now: u64) -> Option<Ending> {
        let mut book = self.book();
        let n = Self::ordinal(&mut book, &format!("leg:{task}"));
        let ending = |draw: u64| {
            if draw & 1 == 0 {
                Ending::Failed
            } else {
                Ending::Killed
            }
        };
        if self
            .scripted(&mut book, task, now, &[Failure::StepEndsBadly])
            .is_some()
        {
            Self::note(&mut book, now, Failure::StepEndsBadly, task);
            return Some(ending(n));
        }
        if !self.chance || now >= self.until {
            return None;
        }
        let draw = mixed(self.seed, task, n.wrapping_add(1 << 32));
        (draw % LEG_ONE_IN == 0).then(|| {
            Self::note(&mut book, now, Failure::StepEndsBadly, task);
            ending(draw / LEG_ONE_IN)
        })
    }

    /// Whether the message on `topic` published at `now` comes twice.
    pub fn twice(&self, topic: &str, now: u64) -> bool {
        let mut book = self.book();
        let n = Self::ordinal(&mut book, &format!("topic:{topic}"));
        if self
            .scripted(&mut book, topic, now, &[Failure::Twice])
            .is_some()
        {
            Self::note(&mut book, now, Failure::Twice, topic);
            return true;
        }
        if !self.chance || now >= self.until {
            return false;
        }
        let twice = mixed(self.seed, topic, n.wrapping_add(2 << 32)) % TWICE_ONE_IN == 0;
        if twice {
            Self::note(&mut book, now, Failure::Twice, topic);
        }
        twice
    }

    /// The answer a late ask of `effect` last left behind, taken once.
    pub fn take_stale(&self, effect: &str) -> Option<String> {
        self.book().stale.remove(effect)
    }

    pub fn leave_stale(&self, effect: &str, answer: String) {
        self.book().stale.insert(effect.into(), answer);
    }

    /// A restart took place at `now`.
    pub fn restarted(&self, now: u64) {
        Self::note(&mut self.book(), now, Failure::Restart, "");
    }

    /// Every failure that happened, with when and on what, in the order it happened.
    pub fn seen(&self) -> Vec<(u64, Failure, String)> {
        self.book().seen.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVICES: &[&str] = &["batcher", "queue", "publish"];

    fn tape(w: &Weather) -> Vec<String> {
        let mut out = vec![];
        for t in (0..3_600_000).step_by(30_000) {
            for e in ["batcher.local.observe", "queue.step.observe", "publish.pr"] {
                out.push(format!("{t} {e} {:?}", w.effect(e, t)));
            }
            out.push(format!("{t} {:?}", w.leg("queue.step", t)));
            out.push(format!("{t} {}", w.twice("bead/x/state", t)));
        }
        out
    }

    #[test_id(t7w1a01)]
    #[test]
    fn the_same_seed_gives_the_same_weather_and_another_gives_another() {
        let a = tape(&Weather::from_seed(7, 3_000_000, SERVICES));
        assert_eq!(a, tape(&Weather::from_seed(7, 3_000_000, SERVICES)));
        let others = (8..40).map(|s| tape(&Weather::from_seed(s, 3_000_000, SERVICES)));
        assert!(others.into_iter().any(|t| t != a));
    }

    #[test_id(t7w1a02)]
    #[test]
    fn across_seeds_every_failure_happens_and_nothing_chancy_happens_after_until() {
        let mut met = std::collections::BTreeSet::new();
        for seed in 0..300 {
            let w = Weather::from_seed(seed, 3_000_000, SERVICES);
            tape(&w);
            for t in (3_000_000..3_600_000).step_by(30_000) {
                assert_eq!(w.effect("queue.step.observe", t), None, "seed {seed}");
                assert_eq!(w.leg("queue.step", t), None, "seed {seed}");
                assert!(!w.twice("bead/x/state", t), "seed {seed}");
            }
            met.extend(w.seen().into_iter().map(|(_, f, _)| f));
            if !w.restarts().is_empty() {
                met.insert(Failure::Restart);
            }
        }
        assert_eq!(met.into_iter().collect::<Vec<_>>(), ALL.to_vec());
    }

    #[test_id(t7w1a03)]
    #[test]
    fn a_scripted_failure_happens_once_at_its_moment_and_a_spell_ends() {
        let w = Weather::calm()
            .with_moment(Moment {
                on: "batcher.local.observe".into(),
                at: 100,
                failure: Failure::AnswerLost,
            })
            .with_spell(Spell {
                service: "queue".into(),
                from: 500,
                to: 900,
                failure: Failure::Refused,
            });
        assert_eq!(w.effect("batcher.local.observe", 99), None);
        assert_eq!(
            w.effect("batcher.local.observe", 100),
            Some(Failure::AnswerLost)
        );
        assert_eq!(w.effect("batcher.local.observe", 101), None);
        assert_eq!(w.effect("queue.step.observe", 499), None);
        assert_eq!(w.effect("queue.step.land", 500), Some(Failure::Refused));
        assert_eq!(w.effect("queue.step.observe", 899), Some(Failure::Refused));
        assert_eq!(w.effect("queue.step.observe", 900), None);
        assert_eq!(w.last_bad(), 900);
    }

    #[test_id(t7w1a04)]
    #[test]
    fn calm_weather_fails_nothing_and_a_failure_is_named_and_parsed_back() {
        let w = Weather::calm();
        assert!(tape(&w)
            .iter()
            .all(|l| l.ends_with("None") || l.ends_with("false")));
        for f in ALL {
            assert_eq!(Failure::parse(f.name()), Ok(f));
        }
        assert!(Failure::parse("rain").is_err());
    }
}
