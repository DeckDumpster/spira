use std::collections::BTreeMap;
use std::path::Path;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "mail.wake";
/// The task's own stream; the arrivals it hears are on `mail/<mailbox>`.
pub const STREAM: &str = "task.mail.wake";
pub const TICK: &str = "mail.wake.boot";
pub const STATE: &str = "mail.wake.state";
pub const HEARD: &str = "mail.wake.heard";
pub const OBSERVE: &str = "mail.wake.observe";
pub const WAKE: &str = "mail.wake.wake";
/// The event a mailbox receiving mail is announced by, with the body [`Arrived`].
pub const ARRIVED: &str = "mail.arrived";
pub const READERS_KEY: &str = "SPIRA_MAIL_READERS";
pub const MAIL_KEY: &str = "SPIRA_MAIL";
pub const SETTLE_KEY: &str = "SPIRA_MAIL_SETTLE";
pub const SETTLE_EVENT_KEY: &str = "SPIRA_MAIL_SETTLE_EVENT";
pub const BACKOFF_KEY: &str = "SPIRA_MAIL_WAKE_BACKOFF";
pub const OBSERVE_DEADLINE_MS: u64 = 5_000;
/// A reader's wake is one try: it delivers or refuses at once.
pub const WAKE_DEADLINE_MS: u64 = 30_000;

/// The body of [`ARRIVED`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arrived {
    pub mailbox: String,
    pub kind_event: bool,
}

/// The observe's input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub mailbox: String,
    pub attempt: usize,
    pub mailbox_dir: String,
}

/// The observe's answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub count: usize,
    pub oldest_age_s: u64,
}

/// The wake's input: the argv to run, and for which attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    pub mailbox: String,
    pub attempt: usize,
    pub argv: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Mailbox → its reader's wake command; a reader with no command registers none.
    pub readers: BTreeMap<String, String>,
    pub mail_root: String,
    pub settle_ms: u64,
    pub settle_event_ms: u64,
    /// The wait before each next attempt, in milliseconds; the last step repeats.
    pub backoff_ms: Vec<u64>,
}

/// A look at a mailbox that is waiting for its time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub at_ms: u64,
    pub attempt: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Carry {
    /// The looks waiting, by mailbox.
    pub due: BTreeMap<String, Pending>,
    /// The wakes in flight, by mailbox, with the attempt each is.
    pub flying: BTreeMap<String, usize>,
}

/// Each mailbox with a wake command to run: one `<mailbox>=<command>` per line, `#` comments, the
/// first line for a mailbox winning; a mailbox with no command registers no wake.
pub fn readers(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let Some((mailbox, command)) = line.split_once('=') else {
            continue;
        };
        let (mailbox, command) = (mailbox.trim(), command.trim());
        if !mailbox.is_empty() && !command.is_empty() {
            out.entry(mailbox.to_string())
                .or_insert_with(|| command.to_string());
        }
    }
    out
}

fn secs(key: &str, v: &str) -> Result<u64, String> {
    v.trim()
        .parse::<u64>()
        .map(|s| s * 1000)
        .map_err(|_| format!("{key}={v:?} is not a whole number of seconds — refusing"))
}

/// The line the reader's wake carries.
pub fn line(mailbox: &str, u: Unread) -> String {
    format!(
        "You have {} unread messages in {mailbox}, oldest {}s old — mail list {mailbox} --unread",
        u.count, u.oldest_age_s
    )
}

impl Config {
    /// The shortest time between two turns: the settle window, at least a second.
    pub fn gap_ms(&self) -> u64 {
        self.settle_ms.max(1_000)
    }

    /// The wait before attempt `attempt + 1`, the last step repeating.
    pub fn backoff(&self, attempt: usize) -> u64 {
        self.backoff_ms
            .get(attempt)
            .or(self.backoff_ms.last())
            .copied()
            .unwrap_or_default()
    }
}

/// What one look at a mailbox calls for: a wake (the argv to run), or nothing when the mailbox is
/// unregistered or has nothing unread.
pub fn wake_for(cfg: &Config, look: &Look, u: Unread) -> Option<Wake> {
    if u.count == 0 {
        return None;
    }
    let cmd = cfg.readers.get(&look.mailbox)?;
    let mut argv: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
    argv.push(line(&look.mailbox, u));
    Some(Wake {
        mailbox: look.mailbox.clone(),
        attempt: look.attempt,
        argv,
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

impl Decide {
    fn look(cfg: &Config, mailbox: &str, attempt: usize) -> Effect {
        Effect::Probe(Request {
            name: OBSERVE.to_string(),
            key: String::new(),
            input: json(&Look {
                mailbox: mailbox.to_string(),
                attempt,
                mailbox_dir: Path::new(&cfg.mail_root).join(mailbox).display().to_string(),
            }),
            deadline_ms: OBSERVE_DEADLINE_MS,
        })
    }

    fn deciding(carry: Carry, effects: Vec<Effect>) -> Decision<Carry> {
        let next_wake_ms = carry.due.values().map(|p| p.at_ms).min();
        Decision {
            effects,
            carry,
            next_wake_ms,
        }
    }

    fn woke(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let (cfg, now) = (input.config, input.now_ms);
        let mut carry = input.carried.clone();
        let ready: Vec<(String, usize)> = carry
            .due
            .iter()
            .filter(|(_, p)| p.at_ms <= now)
            .map(|(m, p)| (m.clone(), p.attempt))
            .collect();
        let looks: Vec<(String, usize)> = if ready.is_empty() {
            cfg.readers.keys().map(|m| (m.clone(), 0)).collect()
        } else {
            for (mailbox, _) in &ready {
                carry.due.remove(mailbox);
            }
            ready
        };
        let effects = looks
            .iter()
            .filter(|(m, _)| !carry.flying.contains_key(m))
            .map(|(m, attempt)| Self::look(cfg, m, *attempt))
            .collect();
        Self::deciding(carry, effects)
    }

    fn arrived(input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let cfg = input.config;
        let mut carry = input.carried.clone();
        if let Ok(a) = serde_json::from_str::<Arrived>(body) {
            if cfg.readers.contains_key(&a.mailbox) {
                let settle = if a.kind_event {
                    cfg.settle_event_ms
                } else {
                    cfg.settle_ms
                };
                carry.due.insert(
                    a.mailbox,
                    Pending {
                        at_ms: input.now_ms + settle,
                        attempt: 0,
                    },
                );
            }
        }
        Self::deciding(carry, vec![])
    }

    fn looked(input: &Input<'_, Carry, Config>, asked: &str, body: &str) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        let (Ok(look), Ok(unread)) = (
            serde_json::from_str::<Look>(asked),
            serde_json::from_str::<Unread>(body),
        ) else {
            return Self::deciding(carry, vec![]);
        };
        let Some(w) = wake_for(input.config, &look, unread) else {
            return Self::deciding(carry, vec![]);
        };
        if carry.flying.contains_key(&w.mailbox) {
            return Self::deciding(carry, vec![]);
        }
        carry.flying.insert(w.mailbox.clone(), w.attempt);
        let wake = Effect::Request(Request {
            name: WAKE.to_string(),
            key: format!("mail.wake/{}/{}", w.mailbox, w.attempt),
            input: json(&w),
            deadline_ms: WAKE_DEADLINE_MS,
        });
        Self::deciding(carry, vec![wake])
    }

    fn woken(input: &Input<'_, Carry, Config>, asked: &str) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        if let Ok(w) = serde_json::from_str::<Wake>(asked) {
            carry.flying.remove(&w.mailbox);
            carry.due.insert(
                w.mailbox,
                Pending {
                    at_ms: input.now_ms + input.config.backoff(w.attempt),
                    attempt: w.attempt + 1,
                },
            );
        }
        Self::deciding(carry, vec![])
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const HEARS: &'static [&'static str] = &[ARRIVED];

    fn watched_paths(config: &Config) -> Vec<std::path::PathBuf> {
        config
            .readers
            .keys()
            .flat_map(|m| ["new", "cur"].map(|d| Path::new(&config.mail_root).join(m).join(d)))
            .collect()
    }

    fn min_gap_ms(config: &Config) -> u64 {
        config.gap_ms()
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let backoff_ms = values
            .get(BACKOFF_KEY)?
            .split_whitespace()
            .map(|s| secs(BACKOFF_KEY, s))
            .collect::<Result<Vec<_>, _>>()?;
        if backoff_ms.is_empty() {
            return Err(format!(
                "{BACKOFF_KEY} is empty — a wake needs at least one retry step; refusing"
            ));
        }
        Ok(Config {
            readers: readers(values.get(READERS_KEY)?),
            mail_root: values.get(MAIL_KEY)?.to_string(),
            settle_ms: secs(SETTLE_KEY, values.get(SETTLE_KEY)?)?,
            settle_event_ms: secs(SETTLE_EVENT_KEY, values.get(SETTLE_EVENT_KEY)?)?,
            backoff_ms,
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => Self::woke(input),
            Event::Heard { tag, body } if tag == ARRIVED => Self::arrived(input, body),
            Event::Heard { .. } => Self::deciding(input.carried.clone(), vec![]),
            Event::Answered { asked, outcome } => match (asked.name.as_str(), outcome) {
                (OBSERVE, Outcome::Succeeded(body)) => Self::looked(input, &asked.input, body),
                (WAKE, _) => Self::woken(input, &asked.input),
                _ => Self::deciding(input.carried.clone(), vec![]),
            },
        }
    }
}

#[cfg(test)]
mod tests;
