//! The goodput view: the pane's top line and its section rows, and loom's page, from one
//! function over the snapshot keys the collector's goodput probe writes.
//!
//! An absent key renders `?`, never 0 (law-absence-needs-a-positive-control). `-` on the floor is a
//! declared none, rendered `no floor`, not a fault.

use super::colors::*;
use super::model::Snapshot;

/// Loom's page width: its lines wrap here, where a phone shows them without scrolling.
pub const PHONE_COLS: i64 = 40;

pub struct View {
    pub top: Vec<String>,
    pub rows: Vec<String>,
    /// Per entry of `rows`: the section it belongs to is stale.
    pub row_stale: Vec<bool>,
}

fn or_q(v: Option<&str>) -> &str {
    v.filter(|s| !s.is_empty()).unwrap_or("?")
}

/// Cuts `text` at spaces into lines of at most `width` characters; a continuation is indented.
fn wrap(text: &str, width: i64, indent: &str) -> Vec<String> {
    let width = width.max(8) as usize;
    let mut lines: Vec<String> = Vec::new();
    let mut line = indent.to_string();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        let word: String = word
            .chars()
            .take(width.saturating_sub(indent.len() + 2))
            .collect();
        let fresh = line.trim().is_empty();
        if !fresh && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::replace(&mut line, format!("{indent}  ")));
        } else if !fresh {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.trim().is_empty() {
        lines.push(line);
    }
    lines
}

fn top_text(snap: &Snapshot) -> Vec<String> {
    let rate = or_q(snap.get("SP_GP_RATE"));
    vec![match snap.get("SP_GP_TARGET") {
        Some("-") => format!("GOODPUT {rate}/day, no floor"),
        target => format!("GOODPUT {rate}/day of {}", or_q(target)),
    }]
}

fn row_text(snap: &Snapshot, i: usize, now: i64) -> String {
    let k = |f: &str| {
        snap.get(&format!("SP_GP_SEC{i}_{f}"))
            .filter(|s| !s.is_empty())
    };
    let observed = k("AT")
        .and_then(|a| a.parse::<i64>().ok())
        .filter(|at| *at >= super::ages::EPOCH_FLOOR);
    let age = observed.map_or("age ?".to_string(), |at| {
        format!("age {}s", (now - at).max(0))
    });
    format!("{} {age} {}", or_q(k("REF")), or_q(k("FRESH")))
}

/// The plain lines, shared by the pane (which styles them) and loom (which prints them).
pub fn view(snap: &Snapshot, cols: i64, now: i64) -> View {
    let top = top_text(snap)
        .iter()
        .flat_map(|l| wrap(l, cols, ""))
        .collect();
    let mut rows = vec!["SECTIONS".to_string()];
    let mut row_stale = vec![false];
    match snap
        .get("SP_GP_SEC_N")
        .and_then(|n| n.parse::<usize>().ok())
    {
        Some(n) => {
            for i in 0..n {
                let lines = wrap(&row_text(snap, i, now), cols, "  ");
                row_stale.extend(std::iter::repeat_n(
                    snap.get(&format!("SP_GP_SEC{i}_FRESH")) == Some("stale"),
                    lines.len(),
                ));
                rows.extend(lines);
            }
        }
        None => rows[0].push_str(" ?"),
    }
    View {
        top,
        rows,
        row_stale,
    }
}

pub fn top_lines(snap: &Snapshot, cols: i64, now: i64) -> Vec<String> {
    view(snap, cols, now)
        .top
        .into_iter()
        .map(|l| format!("{B}{l}{RST}"))
        .collect()
}

pub fn sections_section(snap: &Snapshot, cols: i64, now: i64) -> Vec<String> {
    let v = view(snap, cols, now);
    v.rows
        .into_iter()
        .zip(v.row_stale)
        .map(|(l, stale)| format!("{}{l}{RST}", if stale { WARN } else { DIM }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            if c == '\x1b' {
                for n in it.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn snap() -> Snapshot {
        Snapshot::parse(&format!(
            "SP_GP_RATE='3.2'\nSP_GP_TARGET='5'\nSP_GP_SEC_N='3'\n\
             SP_GP_SEC0_REF='dwarf-fleet/pokebot'\nSP_GP_SEC0_AT='{}'\nSP_GP_SEC0_FRESH='fresh'\n\
             SP_GP_SEC1_REF='lifecycle/all'\nSP_GP_SEC1_AT='{}'\nSP_GP_SEC1_FRESH='fresh'\n\
             SP_GP_SEC2_REF='alarms/all'\nSP_GP_SEC2_FRESH='stale'\n",
            NOW - 12,
            NOW - 40
        ))
    }

    #[test_id(tea6clv)]
    #[test]
    fn the_top_line_names_goodput_against_its_floor() {
        let top = strip(&top_lines(&snap(), 200, NOW).join("\n"));
        assert!(top.contains("GOODPUT 3.2/day of 5"), "{top}");
    }

    #[test_id(tn4qt0l)]
    #[test]
    fn each_section_has_one_row_with_its_age_and_freshness() {
        let rows = sections_section(&snap(), 120, NOW)
            .iter()
            .map(|r| strip(r))
            .collect::<Vec<_>>();
        for (r, want) in [("dwarf-fleet/pokebot", "12s"), ("lifecycle/all", "40s")] {
            assert_eq!(rows.iter().filter(|l| l.contains(r)).count(), 1, "{rows:?}");
            assert!(
                rows.iter().any(|l| l.contains(r) && l.contains(want)),
                "{rows:?}"
            );
        }
        let stale = rows
            .iter()
            .find(|l| l.contains("alarms/all"))
            .expect("a row for alarms/all");
        assert!(
            stale.contains("stale") && stale.contains("age ?"),
            "{stale}"
        );
    }

    #[test_id(t7eybtu)]
    #[test]
    fn a_declared_none_floor_reads_no_floor_not_a_question_mark() {
        let head = view(
            &Snapshot::parse("SP_GP_RATE='74'\nSP_GP_TARGET='-'\n"),
            200,
            NOW,
        )
        .top[0]
            .clone();
        assert_eq!(head, "GOODPUT 74/day, no floor");
    }

    #[test_id(ty6ly4u)]
    #[test]
    fn with_nothing_read_everything_reads_a_question_mark_and_nothing_reads_zero() {
        let none = Snapshot::parse("SP_GP_SEC_N='0'\n");
        let top = strip(&top_lines(&none, 120, NOW).join("\n"));
        assert!(
            top.contains("GOODPUT ?/day of ?") && !top.contains('0'),
            "{top}"
        );
        let rows = sections_section(&Snapshot::parse(""), 120, NOW)
            .iter()
            .map(|r| strip(r))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rows.contains('?') && !rows.contains('0'), "{rows}");
    }

    #[test_id(tuegmm3)]
    #[test]
    fn no_line_is_wider_than_the_page() {
        for cols in [30, 40, 60] {
            let v = view(&snap(), cols, NOW);
            let all: Vec<_> = v.top.iter().chain(&v.rows).collect();
            assert!(all.len() > 4, "{all:?}");
            for l in all {
                assert!(l.chars().count() as i64 <= cols, "{cols}: {l:?}");
            }
        }
    }

    #[test_id(tw94qgf)]
    #[test]
    fn only_the_rows_of_a_stale_section_take_the_warning_colour() {
        let rows = sections_section(&snap(), 30, NOW);
        let warned: Vec<&String> = rows.iter().filter(|r| r.starts_with(WARN)).collect();
        assert!(
            !warned.is_empty()
                && warned
                    .iter()
                    .all(|r| strip(r).contains("alarms") || strip(r).starts_with("    ")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .filter(|r| strip(r).contains("dwarf-fleet"))
                .all(|r| r.starts_with(DIM)),
            "{rows:?}"
        );
    }
}
