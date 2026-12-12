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
    /// The item this one was filed as the fix, remainder or mender item of.
    fn came_from(&self) -> Option<&str>;
}

/// Where a bias puts an item: in no group when it is a repair, else in the group at `group`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Place {
    pub repair: bool,
    pub group: usize,
}

/// The configuration keys whose values are the labels that mark an item a repair.
pub const REPAIR_LABEL_KEYS: [&str; 3] = [
    "SPIRA_INCIDENT_LABEL",
    "SPIRA_RED_TRACKER_LABEL",
    "SPIRA_MENDER_LABEL",
];

/// Parent and origin links followed before an item is taken to have none further; the claim's
/// content read reaches as far.
pub const LINEAGE_HOPS: usize = 8;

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

/// What a bias reads of the items: its rules, the labels that mark a repair, and `lookup`, which
/// finds an item by id for a parent or an origin.
pub struct Bias<'a, F, L> {
    rules: &'a [String],
    repair_labels: &'a [String],
    lookup: L,
    item: std::marker::PhantomData<&'a F>,
}

impl<'a, F: Facts + 'a, L: Fn(&str) -> Option<&'a F>> Bias<'a, F, L> {
    pub fn new(rules: &'a [String], repair_labels: &'a [String], lookup: L) -> Self {
        Bias {
            rules,
            repair_labels,
            lookup,
            item: std::marker::PhantomData,
        }
    }

    fn is_repair(&self, r: &F, hops: usize) -> bool {
        r.labels().iter().any(|l| self.repair_labels.contains(l))
            || hops > 0
                && [r.parent(), r.came_from()]
                    .into_iter()
                    .flatten()
                    .filter_map(|id| (self.lookup)(id))
                    .any(|from| self.is_repair(from, hops - 1))
    }

    fn group_of(&self, r: &F, hops: usize) -> Option<usize> {
        let parent = r.parent().and_then(|p| (self.lookup)(p));
        self.rules
            .iter()
            .position(|rule| rule_matches(rule, r) || parent.is_some_and(|p| rule_matches(rule, p)))
            .or_else(|| {
                let origin = r.came_from().and_then(|o| (self.lookup)(o))?;
                self.group_of(origin, hops.checked_sub(1)?)
            })
    }

    /// `r`'s place in the bias: a repair is in no group; else the group of the first rule `r`
    /// or its parent matches, else of the item it came from, else one past the last rule
    /// (`rest`).
    pub fn place(&self, r: &F) -> Place {
        Place {
            repair: self.is_repair(r, LINEAGE_HOPS),
            group: self.group_of(r, LINEAGE_HOPS).unwrap_or(self.rules.len()),
        }
    }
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
        came_from: Option<String>,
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
        fn came_from(&self) -> Option<&str> {
            self.came_from.as_deref()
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
        let rules = rules();
        let none = Bias::new(&rules, &[], |_| None::<&Item>);
        assert_eq!(none.place(&issue).group, 0);
        assert_eq!(none.place(&other).group, 2);
        assert_eq!(none.place(&child).group, 2);
        let with_epic = Bias::new(&rules, &[], |id| (id == "e").then_some(&epic));
        assert_eq!(with_epic.place(&child).group, 1);
    }

    #[test_id(tfbo45s)]
    #[test]
    fn a_repair_is_the_item_labelled_so_or_descended_from_one_and_takes_its_origins_group() {
        let origin = Item {
            id: "o".into(),
            labels: vec!["a".into()],
            ..Default::default()
        };
        let fix = Item {
            id: "f".into(),
            came_from: Some("o".into()),
            labels: vec!["incident".into()],
            ..Default::default()
        };
        let child = Item {
            id: "c".into(),
            parent: Some("f".into()),
            ..Default::default()
        };
        let all = [&origin, &fix, &child];
        let rules = rules();
        let repairs = ["incident".to_string()];
        let bias = Bias::new(&rules, &repairs, |id| {
            all.iter().copied().find(|i| i.id == id)
        });
        assert_eq!(
            bias.place(&fix),
            Place {
                repair: true,
                group: 1
            }
        );
        assert!(bias.place(&child).repair);
        assert!(!bias.place(&origin).repair);
    }
}
