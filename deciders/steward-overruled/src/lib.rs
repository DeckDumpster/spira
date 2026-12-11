//! STEWARD OVERRULED: a product whose steward returns are overruled more than one time in ten,
//! over the returns of the trailing 30 days, is one retained condition on
//! `watch/steward-overruled/<product>` until the share falls back. A product with fewer than
//! [`MIN_RETURNS`] returns in the window is not judged.
//!
//! The returns are facts: the turn is given the facts of the three kinds since a carried start,
//! and the lifecycle rows of the items they are on, and judges the whole window again.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{digest_id, resend, Change, Standing, Watching};
use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Pick, Values, PUBLISH,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "steward-overruled";
pub const WINDOW_SECS: u64 = 30 * 86_400;
pub const MIN_RETURNS: usize = 10;
/// The shortest gap between turns.
pub const CADENCE_MS: u64 = 60_000;

const VERDICT: &str = "steward-verdict";
const DRAFT_RETURN: &str = "steward-draft-return";
const OVERRULE: &str = "steward-overrule";
const RETURN_CALL: &str = "return";
const FACTS: &str = "facts";
const ITEMS: &str = "items";
const PROMPT_PATH: &str = "spira/runes/steward.md";
const BRIEF_PATH: &str = ".spira/product.md";
const DAY_SECS: u64 = 86_400;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watching,
    /// Where the next read of the facts starts, epoch seconds, on a day boundary.
    pub since: String,
}

/// One return in the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Return {
    pub product: String,
    pub item: String,
    /// Of a draft, not of a submitted change.
    pub draft: bool,
    pub overruled: bool,
    pub at_secs: u64,
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Every return since the window opened, each with its product and whether it was overruled.
/// A return said again of the same tip or draft is one; an item with no repository is left out.
pub fn returns(facts: &str, items: &str, now_secs: u64) -> Result<Vec<Return>, String> {
    let facts: Vec<Value> =
        serde_json::from_str(facts.trim()).map_err(|e| format!("{FACTS} unparsed: {e}"))?;
    let items: Vec<Value> =
        serde_json::from_str(items.trim()).map_err(|e| format!("{ITEMS} unparsed: {e}"))?;
    let product: BTreeMap<String, String> = items
        .iter()
        .filter_map(|row| {
            let repo = row["repo"].as_str().filter(|r| !r.is_empty())?;
            Some((text(&row["bead_id"]), repo.to_string()))
        })
        .collect();
    let opened = now_secs.saturating_sub(WINDOW_SECS);
    let mut returned: BTreeMap<(String, String), (bool, u64)> = BTreeMap::new();
    let mut overruled: BTreeSet<(String, String)> = BTreeSet::new();
    for fact in &facts {
        let (item, kind) = (text(&fact["issue_id"]), text(&fact["event_type"]));
        let cause = text(&fact["new_value"]);
        let mut words = cause.split_whitespace();
        let Some(subject) = words.next() else {
            continue;
        };
        let at: u64 = text(&fact["at"])
            .parse()
            .map_err(|e| format!("{FACTS}: at: {e}"))?;
        if at <= opened {
            continue;
        }
        let key = (item, subject.to_string());
        match kind.as_str() {
            OVERRULE => {
                overruled.insert(key);
            }
            DRAFT_RETURN => {
                returned.entry(key).or_insert((true, at));
            }
            VERDICT if words.next() == Some(RETURN_CALL) => {
                returned.entry(key).or_insert((false, at));
            }
            _ => {}
        }
    }
    Ok(returned
        .into_iter()
        .filter_map(|(key, (draft, at_secs))| {
            Some(Return {
                product: product.get(&key.0)?.clone(),
                overruled: overruled.contains(&key),
                item: key.0,
                draft,
                at_secs,
            })
        })
        .collect())
}

/// The remedy comes before the items, so a cut line still says what to fix.
fn line(product: &str, overruled: &[String], returns: usize) -> String {
    format!(
        "Product {product}: more than one in ten of the steward's returns is overruled ({} of {returns} returns in 30 days). Fix the steward's prompt ({PROMPT_PATH}) and {product}'s brief ({BRIEF_PATH}). Overruled returns: {}",
        overruled.len(),
        overruled.join(", ")
    )
}

/// The conditions `returns` hold, each kept with the line it was first said with.
pub fn held(watch: &Watching, returns: &[Return]) -> Vec<Standing> {
    let mut products: BTreeMap<&str, Vec<&Return>> = BTreeMap::new();
    for r in returns {
        products.entry(&r.product).or_default().push(r);
    }
    products
        .into_iter()
        .filter_map(|(product, returns)| {
            let overruled: Vec<String> = returns
                .iter()
                .filter(|r| r.overruled)
                .map(|r| format!("{} ({})", r.item, if r.draft { "draft" } else { "change" }))
                .collect();
            (returns.len() >= MIN_RETURNS && overruled.len() * 10 > returns.len()).then(|| {
                let id = digest_id("overruled/", &overruled.join(","));
                watch.kept(&id, product, || line(product, &overruled, returns.len()))
            })
        })
        .collect()
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let kinds = [VERDICT, DRAFT_RETURN, OVERRULE].join(",");
        let mut listed = ["fact", "list", "--raw", "--kinds", &kinds, "--since"]
            .map(Arg::text)
            .to_vec();
        listed.push(Arg::carried("/since", "0")); // not a path: a JSON pointer into the carry
        let mut items = ["list", "--ids"].map(Arg::text).to_vec();
        items.push(Arg::Ids(vec![(FACTS.into(), Pick::Issues)]));
        Decide {
            asks: vec![Ask::read(FACTS, listed), Ask::read(ITEMS, items)],
        }
    }
}

impl Decide {
    fn woke(
        &self,
        input: &Input<'_, Carry, Config>,
        facts: &Facts,
    ) -> Result<Decision<Carry>, String> {
        let now_secs = input.now_ms / 1000;
        let all = returns(facts.read(FACTS)?, facts.read(ITEMS)?, now_secs)?;
        let mut next = input.carried.clone();
        let standing = held(&next.watch, &all);
        let change = next.watch.pass(NAME, standing, input.now_ms);
        next.since = (now_secs.saturating_sub(WINDOW_SECS) / DAY_SECS * DAY_SECS).to_string();
        // A return leaving the window moves a share with no store change to say so.
        let wake = all
            .iter()
            .map(|r| (r.at_secs + WINDOW_SECS + 1) * 1000)
            .filter(|at| *at > input.now_ms)
            .min();
        Ok(Decision {
            effects: change.map(Effect::Publish).into_iter().collect(),
            carry: next,
            next_wake_ms: wake,
        })
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [decider::Row] =
        &[decider::Row::Field("watch"), decider::Row::Field("since")];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(_: &Values) -> Result<Config, String> {
        Ok(Config)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let unchanged = |effects: Vec<Effect>, wake| Decision {
            effects,
            carry: carry.clone(),
            next_wake_ms: wake,
        };
        match input.event {
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => unchanged(
                serde_json::from_str::<Change>(&asked.input)
                    .ok()
                    .and_then(|lost| resend(&lost, &carry.watch.published))
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                None,
            ),
            Event::Answered { .. } | Event::Heard { .. } => unchanged(vec![], None),
            Event::Woke => input
                .facts
                .map_err(str::to_string)
                .and_then(|f| self.woke(input, f))
                .unwrap_or_else(|_| unchanged(vec![], None)),
        }
    }
}

#[cfg(test)]
mod tests;
