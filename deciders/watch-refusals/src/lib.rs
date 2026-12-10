//! What `watch.refusals` decides: from the store's refused lifecycle events over a trailing
//! window (a declared read), which classes of refusal to file as incidents. A class is filed when
//! its count is over the baseline and it was not filed inside the repeat window, worst first and
//! at most a bound per turn; it is recorded only when its filing succeeded.

use std::collections::BTreeMap;

use decider::{Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "watch.refusals";
pub const STREAM: &str = "watch.refusals";
pub const TICK: &str = "watch.refusals.tick";
pub const STATE: &str = "watch.refusals.state";
/// An unreadable answer: "could not check", never a green pass.
pub const BLIND: &str = "watch.refusals.blind";
pub const FILE: &str = "watch.refusals.file";
pub const EFFECTS: &[&str] = &[FILE];
pub const KEYS: &[&str] = &[];

/// The store's refused events over the window, as the decider declares the read.
pub const REFUSALS: &str = "refusals";

pub const WINDOW_SECS: u64 = 86_400;
pub const BASELINE: u64 = 5;
pub const REPEAT_SECS: u64 = 86_400;
pub const MAX_FILES: usize = 10;
/// How long after an unreadable answer the store is asked again.
pub const CADENCE_MS: u64 = 3_600_000;
pub const FILE_DEADLINE_MS: u64 = 120_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub window_secs: u64,
    pub baseline: u64,
    pub repeat_secs: u64,
    pub max_files: usize,
}

impl Config {
    pub fn pinned() -> Config {
        Config {
            window_secs: WINDOW_SECS,
            baseline: BASELINE,
            repeat_secs: REPEAT_SECS,
            max_files: MAX_FILES,
        }
    }
}

/// One class of refusal: who had which event refused from which state, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct Class {
    pub actor: String,
    pub event: String,
    pub from_state: String,
    pub refusal: String,
    pub n: u64,
    pub first_at: i64,
    pub last_at: i64,
    pub examples: Vec<(String, i64)>,
}

impl Class {
    pub fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.actor, self.event, self.from_state, self.refusal
        )
    }

    pub fn title(&self) -> String {
        format!(
            "refused {} from {} ({}) by {}",
            self.event, self.from_state, self.refusal, self.actor
        )
    }
}

/// Class key → when its filing succeeded, epoch seconds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub filed: BTreeMap<String, u64>,
}

/// What `watch.refusals.file` is handed: the class key the carry records on success, and the
/// incident's title and body.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub key: String,
    pub title: String,
    pub body: String,
}

fn num(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn text(row: &Value, k: &str) -> String {
    row.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

fn examples(raw: &str) -> Vec<(String, i64)> {
    raw.split(',')
        .filter_map(|e| e.rsplit_once('@'))
        .filter_map(|(b, at)| Some((b.to_string(), at.parse().ok()?)))
        .collect()
}

/// `spira-lc ops-refusals` output: the clock it was measured against and the classes.
pub fn parse(json: &str) -> Result<(i64, Vec<Class>), String> {
    let doc: Value = serde_json::from_str(json.trim()).map_err(|e| format!("not JSON: {e}"))?;
    let now = doc
        .get("now")
        .and_then(num)
        .ok_or("no clock in the answer")?;
    let rows = doc
        .get("classes")
        .and_then(Value::as_array)
        .ok_or("no classes in the answer")?;
    let mut out = Vec::new();
    for r in rows {
        let n = r.get("n").and_then(num).ok_or("a class has no count")?;
        out.push(Class {
            actor: text(r, "actor"),
            event: text(r, "event"),
            from_state: text(r, "from_state"),
            refusal: text(r, "refusal"),
            n: u64::try_from(n).map_err(|_| "a class has a negative count")?,
            first_at: r.get("first_at").and_then(num).unwrap_or(0),
            last_at: r.get("last_at").and_then(num).unwrap_or(0),
            examples: examples(&text(r, "examples")),
        });
    }
    Ok((now, out))
}

fn signed(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Classes over baseline that were not filed within the repeat window, worst first.
fn due<'a>(classes: &'a [Class], cfg: &Config, carry: &Carry, now: i64) -> Vec<&'a Class> {
    let mut d: Vec<&Class> = classes
        .iter()
        .filter(|c| c.n > cfg.baseline)
        .filter(|c| {
            carry
                .filed
                .get(&c.key())
                .is_none_or(|t| now - signed(*t) >= signed(cfg.repeat_secs))
        })
        .collect();
    d.sort_by(|a, b| b.n.cmp(&a.n).then_with(|| a.key().cmp(&b.key())));
    d
}

fn iso(epoch: i64) -> String {
    let (days, rem) = (epoch.div_euclid(86400), epoch.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn body(c: &Class, cfg: &Config) -> String {
    let mut b = format!(
        "{} refused `{}` events from state {} with refusal `{}` in the last {}s (baseline {}).\n\nCaller: {}\nFirst: {}\nLast: {}\n\nExamples (newest first):\n",
        c.n, c.event, c.from_state, c.refusal, cfg.window_secs, cfg.baseline, c.actor, iso(c.first_at), iso(c.last_at)
    );
    for (bead, at) in &c.examples {
        b.push_str(&format!("- {bead} at {}\n", iso(*at)));
    }
    b.push_str("\nFind why the caller repeats a move the machine refuses and fix the caller or the machine; `spira-lc ops-bead <bead>` shows the whole timeline.\n");
    b
}

/// The carry without keys older than 7 × repeat.
fn pruned(carry: &Carry, now: u64, cfg: &Config) -> Carry {
    let keep = cfg.repeat_secs.saturating_mul(7);
    Carry {
        filed: carry
            .filed
            .iter()
            .filter(|(_, t)| now.saturating_sub(**t) < keep)
            .map(|(k, t)| (k.clone(), *t))
            .collect(),
    }
}

/// The filings to request, worst first, at most `max_files`; the carry changes here only by
/// pruning, since a class is recorded only once its filing succeeded.
fn filings(carry: &Carry, classes: &[Class], now_ms: u64, cfg: &Config) -> (Carry, Vec<Effect>) {
    let now = now_ms / 1000;
    let acts = due(classes, cfg, carry, signed(now))
        .into_iter()
        .take(cfg.max_files)
        .map(|c| {
            let f = Filing {
                key: c.key(),
                title: c.title(),
                body: body(c, cfg),
            };
            Effect::Request(Request {
                name: FILE.into(),
                key: format!("watch.refusals:{}:{}", f.key, now / cfg.repeat_secs.max(1)),
                input: serde_json::to_string(&f).unwrap_or_default(),
                deadline_ms: FILE_DEADLINE_MS,
            })
        })
        .collect();
    (pruned(carry, now, cfg), acts)
}

/// The carry once the filing asked with `input` succeeded at `now_ms`.
fn filed(carry: &Carry, input: &str, now_ms: u64) -> Carry {
    let mut next = carry.clone();
    if let Ok(f) = serde_json::from_str::<Filing>(input) {
        next.filed.insert(f.key, now_ms / 1000);
    }
    next
}

/// When the earliest class filed and still inside its repeat window may be filed again, in ms.
pub fn next_repeat(carry: &Carry, now_ms: u64, cfg: &Config) -> Option<u64> {
    carry
        .filed
        .values()
        .map(|t| t.saturating_add(cfg.repeat_secs).saturating_mul(1000))
        .filter(|at| *at > now_ms)
        .min()
}

fn woke(carry: &Carry, facts: Result<&Facts, &str>, now_ms: u64, cfg: &Config) -> Decision<Carry> {
    let read = facts
        .map_err(str::to_string)
        .and_then(|f| f.read(REFUSALS).map(str::to_string))
        .and_then(|out| parse(&out));
    match read {
        Ok((_, classes)) => {
            let (next, effects) = filings(carry, &classes, now_ms, cfg);
            let next_wake_ms = next_repeat(&next, now_ms, cfg);
            Decision {
                effects,
                carry: next,
                next_wake_ms,
            }
        }
        Err(why) => Decision {
            effects: vec![Effect::Emit {
                stream: STREAM.into(),
                tag: BLIND.into(),
                body: why,
            }],
            carry: carry.clone(),
            next_wake_ms: Some(now_ms + CADENCE_MS),
        },
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                REFUSALS,
                vec![
                    Arg::text("ops-refusals"),
                    Arg::text(&WINDOW_SECS.to_string()),
                ],
            )],
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn configure(_: &Values) -> Result<Config, String> {
        Ok(Config::pinned())
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (carry, now_ms, cfg) = (input.carried, input.now_ms, input.config);
        match input.event {
            Event::Woke => woke(carry, input.facts, now_ms, cfg),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(_),
            } if asked.name == FILE => {
                let next = filed(carry, &asked.input, now_ms);
                let next_wake_ms = next_repeat(&next, now_ms, cfg);
                Decision {
                    effects: vec![],
                    carry: next,
                    next_wake_ms,
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => Decision {
                effects: vec![],
                carry: carry.clone(),
                next_wake_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests;
