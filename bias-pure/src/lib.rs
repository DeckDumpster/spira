//! Which group of the operator's bias an item falls in.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

/// What the rules of a bias read of an item.
pub trait Facts {
    fn id(&self) -> &str;
    fn parent(&self) -> Option<&str>;
    fn labels(&self) -> &[String];
    /// The GitHub reference the item was filed from.
    fn external_ref(&self) -> Option<&str>;
    /// The Skuld request the item was drafted from.
    fn drafted_by(&self) -> Option<&str>;
}

/// The repository named by a `github:<owner>/<name>#<n>` reference.
fn issue_repo(external_ref: &str) -> Option<&str> {
    let (path, _) = external_ref.strip_prefix("github:")?.split_once('#')?;
    path.split_once('/').map(|(_, name)| name)
}

fn rule_matches(rule: &str, facts: &impl Facts) -> bool {
    match rule.split_once(':') {
        Some(("issues", repo)) => facts.external_ref().and_then(issue_repo) == Some(repo),
        Some(("request", id)) => facts.drafted_by() == Some(id),
        Some(("epic", id)) => facts.parent() == Some(id),
        Some(("label", l)) => facts.labels().iter().any(|x| x == l),
        _ => false,
    }
}

/// The place of `item`'s group in the order: the first rule `item` or its parent matches, else
/// one past the last rule (`rest`). `lookup` finds an item by id, for the parent.
pub fn position<'a, F: Facts + 'a>(
    rules: &[String],
    item: &F,
    lookup: impl Fn(&str) -> Option<&'a F>,
) -> usize {
    let parent = item.parent().and_then(lookup);
    rules
        .iter()
        .position(|rule| rule_matches(rule, item) || parent.is_some_and(|p| rule_matches(rule, p)))
        .unwrap_or(rules.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Item {
        id: String,
        parent: Option<String>,
        labels: Vec<String>,
        external_ref: Option<String>,
    }

    impl Facts for Item {
        fn id(&self) -> &str {
            &self.id
        }
        fn parent(&self) -> Option<&str> {
            self.parent.as_deref()
        }
        fn labels(&self) -> &[String] {
            &self.labels
        }
        fn external_ref(&self) -> Option<&str> {
            self.external_ref.as_deref()
        }
        fn drafted_by(&self) -> Option<&str> {
            None
        }
    }

    fn rules() -> Vec<String> {
        ["issues:spira", "label:a"].map(String::from).to_vec()
    }

    #[test_id(thc2out)]
    #[test]
    fn an_item_takes_the_first_rule_it_or_its_parent_matches_else_rest() {
        let issue = Item {
            external_ref: Some("github:o/spira#7".into()),
            labels: vec!["a".into()],
            ..Default::default()
        };
        let child = Item {
            id: "c".into(),
            parent: Some("e".into()),
            ..Default::default()
        };
        let epic = Item {
            id: "e".into(),
            labels: vec!["a".into()],
            ..Default::default()
        };
        let other = Item::default();
        let none = |_: &str| None::<&Item>;
        assert_eq!(position(&rules(), &issue, none), 0);
        assert_eq!(position(&rules(), &other, none), 2);
        assert_eq!(position(&rules(), &child, none), 2);
        assert_eq!(
            position(&rules(), &child, |id| (id == "e").then_some(&epic)),
            1
        );
    }
}
