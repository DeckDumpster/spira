//! The live dwarf lines `dwarves.sh status` prints: the split the scheduler's call pass counted.

use unit_model::fleet::{Class, Split};

/// The total, each class's count and the pass age, then a line per class naming its beads; or,
/// when the scheduler gave no split, why, with no count. `unrecorded` shows only when it is not 0.
pub fn live_lines(split: Result<Split, String>, now_ms: u64) -> Vec<String> {
    let split = match split {
        Ok(split) => split,
        Err(why) => return vec![format!("  live now          ?   ({why})")],
    };
    let mut classes: Vec<(&str, &Class)> = vec![
        ("pool", &split.pool),
        ("directed", &split.directed),
        ("lane", &split.lane),
        ("other", &split.other),
    ];
    if split.unrecorded.count > 0 {
        classes.push(("unrecorded", &split.unrecorded));
    }
    let counts: Vec<String> = classes
        .iter()
        .map(|(label, c)| format!("{} {label}", c.count))
        .collect();
    let mut lines = vec![format!(
        "  live now          {}   ({}; counted {}s ago)",
        split.total(),
        counts.join(" + "),
        now_ms.saturating_sub(split.at_ms) / 1000
    )];
    lines.extend(classes.iter().map(|(label, c)| {
        let beads = if c.beads.is_empty() {
            "-".to_string()
        } else {
            c.beads.join(", ")
        };
        format!("      {label:<14}{beads}")
    }));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tef1ulh)]
    #[test]
    fn unrecorded_dwarves_are_counted_and_named_under_their_own_label_so_the_classes_add_up() {
        let split = Split {
            at_ms: 1_000,
            pool: Class {
                count: 1,
                beads: vec!["sp-a".into()],
            },
            unrecorded: Class {
                count: 2,
                beads: vec!["sp-old".into()],
            },
            ..Split::default()
        };
        let lines = live_lines(Ok(split), 6_000);
        assert_eq!(
            lines[0],
            "  live now          3   (1 pool + 0 directed + 0 lane + 0 other + 2 unrecorded; counted 5s ago)"
        );
        assert_eq!(lines.len(), 6, "{lines:?}");
        assert_eq!(
            lines[5].split_whitespace().collect::<Vec<_>>(),
            ["unrecorded", "sp-old"]
        );
    }
}
