//! `bias set <rule>… --actor A | show | clear`: the operator's order of groups, one row.

use spira_store::bias::Bias;
use state_store::{Backend, Request};

use super::{cannot_tell, Call};
use crate::control::store::Store;
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &["bias"];

const USAGE: &str = "usage: bias set <rule>... --actor A | show | clear --actor A";
const KINDS: [&str; 4] = ["issues", "request", "epic", "label"];
const FORMS: &str = "issues:<repo>, request:<id>, epic:<id>, label:<label>";

/// Why `rule` is not a rule, or `None` when it is well formed.
fn malformed(rule: &str) -> Option<String> {
    if rule == "rest" {
        return Some("`rest` is always last and cannot be named".into());
    }
    let Some((kind, value)) = rule.split_once(':') else {
        return Some("it has no `<kind>:<value>` form".into());
    };
    if !KINDS.contains(&kind) {
        return Some(format!("{kind:?} is not a kind"));
    }
    if value.is_empty() {
        return Some("it has no value".into());
    }
    if value.chars().any(char::is_whitespace) {
        return Some("its value holds whitespace".into());
    }
    None
}

fn refusal(why: String) -> (i32, String) {
    (
        REFUSED,
        format!("refused: {why}; valid rules are {FORMS}; nothing was set"),
    )
}

fn check(rules: &[String]) -> Result<(), (i32, String)> {
    if rules.is_empty() {
        return Err((
            REFUSED,
            "refused: no rules given; to remove the bias run: bias clear".into(),
        ));
    }
    for (i, rule) in rules.iter().enumerate() {
        if let Some(why) = malformed(rule) {
            return Err(refusal(format!("bias rule {rule:?}: {why}")));
        }
        if rules[..i].contains(rule) {
            return Err(refusal(format!("bias rule {rule:?} is given twice")));
        }
    }
    Ok(())
}

/// The arguments after `set` that are not `--actor` and its value.
fn rules_of(rest: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = rest.iter();
    while let Some(w) = words.next() {
        if w == "--actor" {
            words.next();
        } else {
            out.push(w.clone());
        }
    }
    out
}

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = args.get(2..).unwrap_or_default();
    let req = |actor: &str| Request::new(call.request, actor, "lc.bias");
    match args.get(1).map(String::as_str) {
        Some("set") => {
            let Some(actor) = flag(rest, "--actor").filter(|a| !a.trim().is_empty()) else {
                return (CANNOT_TELL, USAGE.into());
            };
            let rules = rules_of(rest);
            if let Err(refused) = check(&rules) {
                return refused;
            }
            let bias = Bias {
                rules,
                set_by: actor.clone(),
                set_at: call.now,
            };
            match store.set_bias(&bias, &req(&actor)) {
                Ok(_) => (0, serde_json::json!(bias).to_string()),
                Err(e) => cannot_tell(e),
            }
        }
        Some("show") => match store.bias() {
            Ok(b) => (0, serde_json::json!(b.map(|b| b.value)).to_string()),
            Err(e) => cannot_tell(e),
        },
        Some("clear") => {
            let Some(actor) = flag(rest, "--actor").filter(|a| !a.trim().is_empty()) else {
                return (CANNOT_TELL, USAGE.into());
            };
            match store.clear_bias(&req(&actor)) {
                Ok(was) => (0, serde_json::json!(was).to_string()),
                Err(e) => cannot_tell(e),
            }
        }
        _ => (CANNOT_TELL, USAGE.into()),
    }
}

#[cfg(test)]
mod tests;
