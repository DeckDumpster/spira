//! DESIGN WITHOUT ASK: a design page in draft or in-review that no open ask names. The open asks
//! and the held asks arrive as store reads; the pages, the mail of held asks and the end of a
//! store restart as the host program's `design-asks.observe`. A condition on `watch/design-asks/all`
//! holds each such page, or that the pages cannot be listed.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{resend, Change, Standing, Watching};
use decider::{
    Arg, Ask, Asked, Decider, Decision, Effect, Event, Input, Outcome, Request, Root, Row, Values,
    Watch, PUBLISH,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "design-asks";
/// The effect the host program answers with the design pages, the mail of held asks and the end
/// of a store restart.
pub const OBSERVE: &str = "design-asks.observe";
pub const ASKS: &str = "asks";
pub const HELD: &str = "held";
const INTERVAL_SECS: &str = "SPIRA_RUNTIME_DESIGN_ASKS_SECS";
const LABEL_KEY: &str = "SPIRA_ASK_LABEL";
const MAIL_KEY: &str = "SPIRA_MAIL";
const DEADLINE_MS: u64 = 5_000;
const FAILED: &str = "failed/";
const SUBJECT: &str = "all";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub rel: String,
    pub status: String,
    pub writer: String,
    pub urls: Vec<String>,
}

impl Page {
    /// Whether `text` names the page by its path, its slug or an artifact URL it carries.
    pub fn named_in(&self, text: &str) -> bool {
        let slug = self.rel.rsplit('/').next().unwrap_or("");
        let slug = slug.strip_suffix(".md").unwrap_or(slug);
        text.contains(&self.rel)
            || text.contains(slug)
            || self.urls.iter().any(|u| text.contains(u.as_str()))
    }
}

/// The claude.ai artifact URLs a page carries.
pub fn artifact_urls(text: &str) -> Vec<String> {
    const PREFIX: &str = "https://claude.ai/artifact/";
    text.match_indices(PREFIX)
        .map(|(i, _)| {
            let id: String = text[i + PREFIX.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                .collect();
            format!("{PREFIX}{id}")
        })
        .filter(|u| u.len() > PREFIX.len())
        .collect()
}

/// What the host program is asked: whether the answer carries the mail.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wanted {
    pub mail: bool,
}

impl Default for Wanted {
    fn default() -> Self {
        Wanted { mail: true }
    }
}

/// What the host program reads outside the store. `failure` is set when the wiki's designs
/// cannot be listed; `restart_ends_at` is the epoch second a restart of the ask store now under
/// way is over; `mailed` is, by work bead, the path of each draft or in-review page a mail naming
/// that bead names.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Observed {
    pub failure: Option<String>,
    pub restart_ends_at: Option<u64>,
    pub pages: Vec<Page>,
    pub mailed: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub interval_ms: u64,
    pub ask_label: String,
}

/// Carried between turns: what is held on the broker, and the ask label the open-asks read
/// names, which only a turn can hand that read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watching,
    pub label: String,
}

/// The `items` of a `{watermark, items}` object the store printed, skipping notice lines before it.
pub fn plan_items(printed: &str) -> Option<Vec<Value>> {
    printed
        .char_indices()
        .filter(|&(i, c)| c == '{' && (i == 0 || printed.as_bytes()[i - 1] == b'\n'))
        .find_map(|(i, _)| match serde_json::from_str::<Value>(&printed[i..]).ok()?.get_mut("items")?.take() {
            Value::Array(list) => Some(list),
            _ => None,
        })
}

/// The asks read, as every open ask's JSON; why it cannot be read otherwise.
pub fn open_asks(printed: &str) -> Result<Vec<Value>, String> {
    plan_items(printed).ok_or_else(|| {
        format!(
            "the open asks printed no item list: {:?}",
            printed.chars().take(200).collect::<String>()
        )
    })
}

fn held_asks(printed: &str) -> Result<Vec<String>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(printed).map_err(|e| format!("held asks unparsed: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
        .collect())
}

fn uncovered_line(p: &Page) -> String {
    let writer = if p.writer.is_empty() {
        "unknown"
    } else {
        p.writer.as_str()
    };
    format!("DESIGN WITHOUT ASK: {} is {} and no open ask names it (written by {writer}); post one with work ask --class design", p.rel, p.status)
}

fn failed_line(why: &str) -> String {
    format!("DESIGN-ASKS FAILED: {why}; designs without an ask cannot be listed")
}

/// What one pass learned.
enum Pass {
    /// The ask store's read was refused inside a restart: nothing changes until it is over.
    Restarting(u64),
    Failed(String),
    Pages {
        asks: String,
        mailed: BTreeSet<String>,
        pages: Vec<Page>,
    },
}

/// Every open ask's JSON, and the pages the mail of a held ask names.
fn asks_text(
    printed: &str,
    held: &str,
    mailed: &BTreeMap<String, Vec<String>>,
) -> Result<(String, BTreeSet<String>), String> {
    let listed = Value::Array(open_asks(printed)?).to_string();
    let named = held_asks(held)?
        .iter()
        .flat_map(|id| mailed.get(id).into_iter().flatten().cloned())
        .collect();
    Ok((listed, named))
}

fn judged(input: &Input<'_, Carry, Config>, seen: Observed) -> Pass {
    if let Some(why) = seen.failure {
        return Pass::Failed(why);
    }
    let text = input
        .facts
        .map_err(str::to_string)
        .and_then(|f| asks_text(f.read(ASKS)?, f.read(HELD)?, &seen.mailed));
    match text {
        Ok((asks, mailed)) => Pass::Pages {
            asks,
            mailed,
            pages: seen.pages,
        },
        Err(why) => match seen.restart_ends_at {
            Some(end) => Pass::Restarting(end),
            None => Pass::Failed(format!("the ask store could not be read: {why}")),
        },
    }
}

/// What the topic holds after this pass. A pass that cannot list the pages ends none of their
/// conditions.
fn standing(watch: &Watching, pass: &Pass) -> Vec<Standing> {
    match pass {
        Pass::Restarting(_) => watch.held.clone(),
        Pass::Failed(why) => {
            let mut held: Vec<Standing> = watch
                .held
                .iter()
                .filter(|h| !h.id.starts_with(FAILED))
                .cloned()
                .collect();
            held.push(watch.kept(
                &conditions::digest_id(FAILED, why),
                SUBJECT,
                || failed_line(why),
            ));
            held
        }
        Pass::Pages {
            asks,
            mailed,
            pages,
        } => pages
            .iter()
            .filter(|p| {
                matches!(p.status.as_str(), "draft" | "in-review")
                    && !p.named_in(asks)
                    && !mailed.contains(&p.rel)
            })
            .map(|p| {
                watch.kept(&format!("{}/{}", p.rel, p.status), SUBJECT, || {
                    uncovered_line(p)
                })
            })
            .collect(),
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(
                    ASKS,
                    vec![
                        Arg::text("plan"),
                        Arg::text("items"),
                        Arg::text("--label"),
                        Arg::carried("/label", ""), // not a path: a JSON pointer into the carry
                        Arg::text("--status"),
                        Arg::text("open"),
                        Arg::text("--full"),
                    ],
                ),
                Ask::read(
                    HELD,
                    ["list", "--live", "--hold", "ask"].map(Arg::text).to_vec(),
                ),
            ],
        }
    }
}

fn unchanged(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
    Decision {
        effects: vec![],
        carry: input.carried.clone(),
        next_wake_ms: None,
    }
}

impl Decide {
    fn woke(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        if input.carried.label != input.config.ask_label {
            return Decision {
                effects: vec![],
                carry: Carry {
                    label: input.config.ask_label.clone(),
                    ..input.carried.clone()
                },
                next_wake_ms: Some(input.now_ms),
            };
        }
        Decision {
            effects: vec![Effect::Probe(Request {
                name: OBSERVE.into(),
                key: OBSERVE.into(),
                input: serde_json::to_string(&Wanted { mail: true }).unwrap_or_default(),
                deadline_ms: DEADLINE_MS,
            })],
            carry: input.carried.clone(),
            next_wake_ms: None,
        }
    }

    fn observed(&self, input: &Input<'_, Carry, Config>, body: &str) -> Decision<Carry> {
        let Ok(seen) = serde_json::from_str::<Observed>(body) else {
            return unchanged(input);
        };
        let pass = judged(input, seen);
        let carry = input.carried;
        let mut next = carry.clone();
        let change = next
            .watch
            .pass(NAME, standing(&carry.watch, &pass), input.now_ms);
        Decision {
            effects: change.map(Effect::Publish).into_iter().collect(),
            carry: next,
            next_wake_ms: match pass {
                Pass::Restarting(end) => Some((end * 1000).max(input.now_ms + 1)),
                _ => None,
            },
        }
    }

    fn lost_publish(&self, asked: &Asked, carry: &Carry) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.watch.published)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;
    const ROWS: &'static [Row] = &[Row::Field("watch"), Row::Field("label")];

    const WATCHES: &'static [Watch] = &[
        Watch::TreeTo(Root::Wiki, 4),
        Watch::PathTreeTo(MAIL_KEY, 2),
    ];

    fn min_gap_ms(config: &Config) -> u64 {
        config.interval_ms
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            interval_ms: values.positive::<u64>(INTERVAL_SECS)? * 1000,
            ask_label: values.get(LABEL_KEY)?.to_string(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        match input.event {
            Event::Woke => self.woke(input),
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => self.observed(input, body),
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => Decision {
                effects: self
                    .lost_publish(asked, input.carried)
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                carry: input.carried.clone(),
                next_wake_ms: None,
            },
            _ => unchanged(input),
        }
    }
}

#[cfg(test)]
mod tests;
