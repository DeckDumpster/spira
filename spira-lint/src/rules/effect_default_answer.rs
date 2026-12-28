//! `effect-default-answer` — every effect a `program.json` declares has a default answer: the
//! simulator's double answers from it, and a seeded run that asks one without it is red.

use crate::{Finding, LintError, Rule, Tree};

pub struct EffectDefaultAnswer;

const NAME: &str = "effect-default-answer";
const DECLARATION: &str = "program.json";

impl Rule for EffectDefaultAnswer {
    fn name(&self) -> &'static str {
        NAME
    }

    fn applies_to(&self, e: &crate::Entry) -> bool {
        e.path
            .split_once('/')
            .is_some_and(|(_, file)| file == DECLARATION)
    }

    fn check(&self, tree: &Tree) -> Result<Vec<Finding>, LintError> {
        let mut out = Vec::new();
        for entry in crate::scope(tree, self)? {
            let declared: serde_json::Value = serde_json::from_str(&tree.read_text(&entry.path))
                .map_err(|e| LintError::Refused(format!("{}: {e}", entry.path)))?;
            let effects = declared["effects"].as_array();
            for effect in effects.into_iter().flatten().filter_map(|e| e.as_str()) {
                if declared["default_answers"].get(effect).is_none() {
                    out.push(Finding {
                        rule: NAME,
                        path: entry.path.clone(),
                        line: None,
                        message: format!("effect {effect} has no default answer"),
                    });
                }
            }
        }
        Ok(out)
    }

    fn hint(&self) -> &'static str {
        "Add the effect to the declaration's `default_answers` (`\"{}\"` when its answer carries nothing)."
    }
}

pub fn rules() -> Vec<Box<dyn crate::Rule>> {
    vec![Box::new(EffectDefaultAnswer)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test_id(tz4awf9)]
    #[test]
    fn a_declared_effect_with_no_default_answer_is_named() {
        let t = TempDir::new("effect-default");
        let path = "worker-x/program.json";
        t.write(
            path,
            r#"{"program":"x","effects":["x.answered","x.bare"],"default_answers":{"x.answered":"{}"}}"#,
        );
        let tree = Tree::from_paths(t.path(), [path], std::iter::empty::<&str>());
        let found = EffectDefaultAnswer.check(&tree).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].message.contains("x.bare"), "{found:?}");
    }
}
