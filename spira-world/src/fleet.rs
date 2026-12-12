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
