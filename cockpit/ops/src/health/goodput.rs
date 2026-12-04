//! The goodput view: the pane's top line and its section rows, and loom's page, from one
//! function over the snapshot keys the collector's goodput probe writes.
//!
//! An absent key renders `?`, never 0 (law-absence-needs-a-positive-control). `-` on the floor or a
//! section's distance is a declared none, rendered `no floor` / `no distance`, not a fault.

use super::colors::*;
use super::model::Snapshot;

/// Loom's page width: its lines wrap here, where a phone shows them without scrolling.
pub const PHONE_COLS: i64 = 40;

pub struct View {
    pub stale: bool,
    pub top: Vec<String>,
    pub rows: Vec<String>,
    /// Per entry of `rows`: the section it belongs to is stale.
    pub row_stale: Vec<bool>,
}

/// `SPIRA_RECONCILER_DEADMAN_SECS`. Unreadable reads as zero: any overdue wake is then shown stale.
pub fn deadman_secs() -> i64 {
    spira_config::process::cfg_parse::<i64>("SPIRA_RECONCILER_DEADMAN_SECS").unwrap_or(0)
}

/// Seconds since the goodput task last observed, from its epoch `SP_GP_PASS_AT` and the clock at render, so a
/// collector that stopped cannot leave a small age behind. A value below the epoch floor is not a time.
fn pass_age(snap: &Snapshot, now: i64) -> Option<i64> {
    snap.get("SP_GP_PASS_AT")?.parse::<i64>().ok().filter(|at| *at >= super::ages::EPOCH_FLOOR).map(|at| (now - at).max(0))
}

/// Seconds the goodput task's earliest owed wake is overdue (`SP_GP_OVERDUE`); `None` is unknown.
fn overdue(snap: &Snapshot) -> Option<i64> {
    snap.get("SP_GP_OVERDUE")?.parse::<i64>().ok()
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
        let word: String = word.chars().take(width.saturating_sub(indent.len() + 2)).collect();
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

fn top_text(snap: &Snapshot, stale: bool, age: Option<i64>, overdue: Option<i64>) -> Vec<String> {
    let pass = match (stale, overdue, age) {
        (true, Some(o), _) => format!("stale pass, {o}s overdue"),
        (_, Some(_), Some(a)) => format!("pass {a}s"),
        (_, Some(_), None) => "pass ?".to_string(),
        (_, None, Some(a)) => format!("pass {a}s, wake ?"),
        (_, None, None) => "pass ?, wake ?".to_string(),
    };
    let rate = or_q(snap.get("SP_GP_RATE"));
    let goodput = match snap.get("SP_GP_TARGET") {
        Some("-") => format!("GOODPUT {rate}/day, no floor"),
        target => format!("GOODPUT {rate}/day of {}", or_q(target)),
    };
    let binding = match snap.get("SP_GP_BINDING") {
        Some("-") => "no gap open".to_string(),
        Some(b) if !b.is_empty() => {
            let mut s = format!("{b}: {}", or_q(snap.get("SP_GP_DISTANCE")));
            if let Some(step) = snap.get("SP_GP_STEP").filter(|s| !s.is_empty()) {
                let ack = snap.get("SP_GP_STEP_ACK").filter(|s| !s.is_empty()).map_or("unacked".to_string(), |a| format!("acked {a}"));
                s += &format!("; step `{step}` {ack}, horizon {}", or_q(snap.get("SP_GP_STEP_HORIZON")));
            }
            s
        }
        _ => "binding ?".to_string(),
    };
    let head = if stale { format!("{pass} \u{b7} {goodput}") } else { format!("{goodput} \u{b7} {pass}") };
    vec![head, binding]
}

fn row_text(snap: &Snapshot, i: usize, now: i64) -> String {
    let k = |f: &str| snap.get(&format!("SP_GP_SEC{i}_{f}")).filter(|s| !s.is_empty());
    let observed = k("AT").and_then(|a| a.parse::<i64>().ok()).filter(|at| *at >= super::ages::EPOCH_FLOOR);
    let age = observed.map_or("age ?".to_string(), |at| format!("age {}s", (now - at).max(0)));
    let distance = match k("DIST") {
        Some("-") => "no distance".to_string(),
        d => format!("distance {}", or_q(d)),
    };
    format!("{} {distance} {age} {}", or_q(k("REF")), or_q(k("FRESH")))
}

/// The plain lines, shared by the pane (which styles them) and loom (which prints them).
pub fn view(snap: &Snapshot, cols: i64, deadman_secs: i64, now: i64) -> View {
    let overdue = overdue(snap);
    let stale = overdue.is_some_and(|o| o > deadman_secs);
    let top = top_text(snap, stale, pass_age(snap, now), overdue).iter().flat_map(|l| wrap(l, cols, "")).collect();
    let mut rows = vec!["SECTIONS".to_string()];
    let mut row_stale = vec![false];
    match snap.get("SP_GP_SEC_N").and_then(|n| n.parse::<usize>().ok()) {
        Some(n) => {
            for i in 0..n {
                let lines = wrap(&row_text(snap, i, now), cols, "  ");
                row_stale.extend(std::iter::repeat_n(snap.get(&format!("SP_GP_SEC{i}_FRESH")) == Some("stale"), lines.len()));
                rows.extend(lines);
            }
        }
        None => rows[0].push_str(" ?"),
    }
    View { stale, top, rows, row_stale }
}

pub fn top_lines(snap: &Snapshot, cols: i64, deadman_secs: i64, now: i64) -> Vec<String> {
    let v = view(snap, cols, deadman_secs, now);
    let style = if v.stale { DIM } else { B };
    v.top.into_iter().map(|l| format!("{style}{l}{RST}")).collect()
}

pub fn sections_section(snap: &Snapshot, cols: i64, deadman_secs: i64, now: i64) -> Vec<String> {
    let v = view(snap, cols, deadman_secs, now);
    v.rows.into_iter().zip(v.row_stale).map(|(l, stale)| format!("{}{l}{RST}", if stale { WARN } else { DIM })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEADMAN: i64 = 300;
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

    fn snap(age: i64) -> Snapshot {
        Snapshot::parse(&format!(
            "SP_GP_RATE='3.2'\nSP_GP_TARGET='5'\nSP_GP_OVERDUE='{age}'\nSP_GP_PASS_AT='{}'\n\
             SP_GP_BINDING='dwarf-fleet/pokebot'\nSP_GP_DISTANCE='1 repeat identity open'\n\
             SP_GP_STEP='hold-member b-17@3f2a'\nSP_GP_STEP_ACK='14:02'\nSP_GP_STEP_HORIZON='10m'\n\
             SP_GP_SEC_N='3'\n\
             SP_GP_SEC0_REF='dwarf-fleet/pokebot'\nSP_GP_SEC0_DIST='1'\nSP_GP_SEC0_AT='{}'\nSP_GP_SEC0_FRESH='fresh'\n\
             SP_GP_SEC1_REF='lifecycle/all'\nSP_GP_SEC1_DIST='0'\nSP_GP_SEC1_AT='{}'\nSP_GP_SEC1_FRESH='fresh'\n\
             SP_GP_SEC2_REF='alarms/all'\nSP_GP_SEC2_FRESH='stale'\n",
            NOW - age,
            NOW - 12,
            NOW - 40
        ))
    }

    #[test_id(tpup4h2)]
    #[test]
    fn the_top_line_names_goodput_the_binding_condition_and_the_step_in_flight() {
        let top = strip(&top_lines(&snap(14), 200, DEADMAN, NOW).join("\n"));
        assert!(top.contains("3.2/day of 5"), "{top}");
        assert!(top.contains("pass 14s"), "{top}");
        assert!(
            top.contains("dwarf-fleet/pokebot: 1 repeat identity open; step `hold-member b-17@3f2a` acked 14:02, horizon 10m"),
            "{top}"
        );
    }

    #[test_id(t14liw1)]
    #[test]
    fn each_section_has_one_row_with_its_distance_age_and_freshness() {
        let rows = sections_section(&snap(14), 120, DEADMAN, NOW).iter().map(|r| strip(r)).collect::<Vec<_>>();
        for (r, want) in [("dwarf-fleet/pokebot", "12s"), ("lifecycle/all", "40s")] {
            assert_eq!(rows.iter().filter(|l| l.contains(r)).count(), 1, "{rows:?}");
            assert!(rows.iter().any(|l| l.contains(r) && l.contains(want)), "{rows:?}");
        }
        let stale = rows.iter().find(|l| l.contains("alarms/all")).expect("a row for alarms/all");
        assert!(stale.contains("stale") && stale.contains("age ?") && stale.contains("distance ?"), "{stale}");
    }

    #[test_id(tldhsky)]
    #[test]
    fn a_declared_none_floor_and_distance_read_no_floor_and_no_distance_not_a_question_mark() {
        let head = view(&Snapshot::parse("SP_GP_RATE='74'\nSP_GP_TARGET='-'\n"), 200, DEADMAN, NOW).top[0].clone();
        let goodput = head.split(" \u{b7} ").find(|p| p.starts_with("GOODPUT")).unwrap();
        assert_eq!(goodput, "GOODPUT 74/day, no floor");
        let row = view(&Snapshot::parse("SP_GP_SEC_N='1'\nSP_GP_SEC0_REF='Lifecycle/all'\nSP_GP_SEC0_DIST='-'\nSP_GP_SEC0_AT='1799999997'\nSP_GP_SEC0_FRESH='fresh'\n"), 200, DEADMAN, NOW).rows;
        assert!(row.iter().any(|l| l.contains("Lifecycle/all no distance age 3s fresh")), "{row:?}");
    }

    #[test_id(tthnrsm)]
    #[test]
    fn a_wake_overdue_past_the_dead_man_threshold_renders_dim_with_how_late_it_is() {
        let fresh = top_lines(&snap(300), 120, DEADMAN, NOW).join("\n");
        assert!(!fresh.contains(DIM) && !strip(&fresh).contains("stale pass"), "{fresh}");
        let old = top_lines(&snap(901), 120, DEADMAN, NOW);
        assert!(old.iter().all(|l| l.starts_with(DIM)), "{old:?}");
        assert!(strip(&old.join("\n")).contains("stale pass, 901s overdue"), "{old:?}");
        assert!(view(&snap(901), 120, DEADMAN, NOW).stale && !view(&snap(300), 120, DEADMAN, NOW).stale);
    }

    fn with_keys(pass_at: &str, overdue: &str) -> Snapshot {
        Snapshot::parse(&format!("SP_GP_PASS_AT='{pass_at}'\nSP_GP_OVERDUE='{overdue}'\nSP_GP_BINDING='-'\n"))
    }

    #[test_id(t5eo7q9)]
    #[test]
    fn an_old_record_with_no_wake_owed_is_not_stale() {
        let v = view(&with_keys(&(NOW - 3600).to_string(), "0"), 120, DEADMAN, NOW);
        let head = v.top.join(" ");
        assert!(!v.stale && head.contains("pass 3600s") && !head.contains("stale"), "{head}");
    }

    #[test_id(tt1b120)]
    #[test]
    fn only_an_overdue_wake_past_the_bound_is_stale_and_an_unknown_wake_is_neither() {
        let at = (NOW - 5).to_string();
        let v = view(&with_keys(&at, "181"), 120, 180, NOW);
        assert!(v.stale && v.top.join(" ").contains("stale pass, 181s overdue"), "{:?}", v.top);
        assert!(!view(&with_keys(&at, "180"), 120, 180, NOW).stale);
        let v = view(&with_keys(&at, "?"), 120, 180, NOW);
        assert!(!v.stale && v.top.join(" ").contains("wake ?"), "{:?}", v.top);
        let v = view(&Snapshot::parse(&format!("SP_GP_PASS_AT='{at}'\n")), 120, 180, NOW);
        assert!(!v.stale && v.top.join(" ").contains("wake ?"), "{:?}", v.top);
    }

    #[test_id(t3862lj)]
    #[test]
    fn a_pass_time_that_is_not_a_time_renders_a_question_mark_never_an_age() {
        for at in ["0", "999999999", ""] {
            let head = view(&with_keys(at, "0"), 120, DEADMAN, NOW).top.join(" ");
            assert!(head.contains("pass ?") && !head.contains("pass 0"), "{at}: {head}");
            assert!(!head.split(|c: char| !c.is_ascii_digit()).any(|d| d.len() >= 10), "{at}: {head}");
        }
    }

    #[test_id(tlk1a5t)]
    #[test]
    fn with_the_pass_record_absent_everything_reads_a_question_mark_and_nothing_reads_zero() {
        let none = Snapshot::parse("SP_GP_SEC_N='0'\n");
        let top = strip(&top_lines(&none, 120, DEADMAN, NOW).join("\n"));
        assert!(top.contains("GOODPUT ?/day of ?") && top.contains("pass ?") && top.contains("binding ?"), "{top}");
        assert!(!top.contains('0') && !top.contains("stale"), "{top}");
        let nothing = Snapshot::parse("");
        let rows = sections_section(&nothing, 120, DEADMAN, NOW).iter().map(|r| strip(r)).collect::<Vec<_>>().join("\n");
        assert!(rows.contains('?') && !rows.contains('0'), "{rows}");
    }

    #[test_id(tbuxfqy)]
    #[test]
    fn no_line_is_wider_than_the_page() {
        for cols in [30, 40, 60] {
            let v = view(&snap(901), cols, DEADMAN, NOW);
            let all: Vec<_> = v.top.iter().chain(&v.rows).collect();
            assert!(all.len() > 4, "{all:?}");
            for l in all {
                assert!(l.chars().count() as i64 <= cols, "{cols}: {l:?}");
            }
        }
        assert!(view(&snap(14), 40, DEADMAN, NOW).top.len() > 1, "a long top line wraps instead of being cut");
    }

    #[test_id(ts8uefh)]
    #[test]
    fn a_step_not_yet_acked_says_so_and_a_pass_with_no_open_gap_names_none() {
        let unacked = Snapshot::parse("SP_GP_PASS_AT='1799999999'\nSP_GP_BINDING='a/b'\nSP_GP_DISTANCE='2 x'\nSP_GP_STEP='hold t'\nSP_GP_STEP_HORIZON='5m'\n");
        let top = strip(&top_lines(&unacked, 200, DEADMAN, NOW).join("\n"));
        assert!(top.contains("a/b: 2 x; step `hold t` unacked, horizon 5m"), "{top}");
        let idle = strip(&top_lines(&Snapshot::parse("SP_GP_PASS_AT='1799999999'\nSP_GP_BINDING='-'\n"), 200, DEADMAN, NOW).join("\n"));
        assert!(idle.contains("no gap open") && !idle.contains("binding ?"), "{idle}");
        let unread = strip(&top_lines(&Snapshot::parse("SP_GP_PASS_AT='1799999999'\nSP_GP_BINDING='a/b'\n"), 200, DEADMAN, NOW).join("\n"));
        assert!(unread.contains("a/b: ?") && !unread.contains("step"), "{unread}");
    }

    #[test_id(tw6wk66)]
    #[test]
    fn a_word_longer_than_the_page_is_cut_rather_than_overflowing() {
        let long = format!("SP_GP_PASS_AT='1799999999'\nSP_GP_BINDING='{}/x'\n", "k".repeat(80));
        for l in view(&Snapshot::parse(&long), 30, DEADMAN, NOW).top {
            assert!(l.chars().count() <= 30, "{l:?}");
        }
    }

    #[test_id(tvi263k)]
    #[test]
    fn a_collector_that_stopped_cannot_leave_the_pass_age_small() {
        let written_at_14s_old = snap(14);
        assert!(view(&written_at_14s_old, 120, DEADMAN, NOW).top.join(" ").contains("pass 14s"));
        let later = view(&written_at_14s_old, 120, DEADMAN, NOW + 10_000);
        assert!(later.top.join(" ").contains("pass 10014s"), "{:?}", later.top);
    }

    #[test_id(t8c6dcw)]
    #[test]
    fn only_the_rows_of_a_stale_section_take_the_warning_colour() {
        let rows = sections_section(&snap(14), 30, DEADMAN, NOW);
        let warned: Vec<&String> = rows.iter().filter(|r| r.starts_with(WARN)).collect();
        assert!(!warned.is_empty() && warned.iter().all(|r| strip(r).contains("alarms") || strip(r).starts_with("    ")), "{rows:?}");
        assert!(rows.iter().filter(|r| strip(r).contains("dwarf-fleet")).all(|r| r.starts_with(DIM)), "{rows:?}");
    }
}
