//! The Goodput page: the ops pane's top line and section rows, from the same functions.

use crate::shell::shell;
use crate::stuck::esc;
use cockpit_ops::health::goodput::{view, PHONE_COLS};
use cockpit_ops::health::model::Snapshot;
use serde_json::{json, Value};

pub fn render_json(snap: &Snapshot, now: i64) -> Value {
    let v = view(snap, PHONE_COLS, now);
    json!({ "top": v.top, "sections": v.rows })
}

pub fn render_page(snap: &Snapshot, now: i64) -> String {
    let v = view(snap, PHONE_COLS, now);
    let block = |lines: &[String]| format!("<pre>{}</pre>", esc(&lines.join("\n")));
    shell(
        "goodput",
        "Goodput",
        15,
        &format!(
            "<header><h1>Goodput</h1></header><main>{}{}</main>",
            block(&v.top),
            block(&v.rows)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cockpit_ops::health::goodput::{sections_section, top_lines};

    const NOW: i64 = 1_800_000_000;

    const FIXTURE: &str = "SP_GP_RATE='3.2'\nSP_GP_TARGET='5'\n\
        SP_GP_SEC_N='3'\nSP_GP_SEC0_REF='dwarf-fleet/pokebot'\nSP_GP_SEC0_AT='1799999988'\nSP_GP_SEC0_FRESH='fresh'\n\
        SP_GP_SEC1_REF='lifecycle/all'\nSP_GP_SEC1_AT='1799999960'\nSP_GP_SEC1_FRESH='fresh'\n\
        SP_GP_SEC2_REF='alarms/all'\nSP_GP_SEC2_AT='1799999993'\nSP_GP_SEC2_FRESH='fresh'\n";

    fn strip_ansi(s: &str) -> String {
        let mut it = s.chars();
        let mut out = String::new();
        while let Some(c) = it.next() {
            match c {
                '\x1b' => it
                    .by_ref()
                    .take_while(|n| !n.is_ascii_alphabetic())
                    .for_each(drop),
                c => out.push(c),
            }
        }
        out
    }

    fn lines(v: &Value, key: &str) -> Vec<String> {
        v[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect()
    }

    #[test_id(tuissq8)]
    #[test]
    fn the_page_serves_the_lines_the_pane_prints() {
        let snap = Snapshot::parse(FIXTURE);
        let v = render_json(&snap, NOW);
        let pane = |f: fn(&Snapshot, i64, i64) -> Vec<String>| {
            f(&snap, PHONE_COLS, NOW)
                .iter()
                .map(|l| strip_ansi(l))
                .collect::<Vec<_>>()
        };
        assert_eq!(lines(&v, "top"), pane(top_lines));
        assert_eq!(lines(&v, "sections"), pane(sections_section));
    }

    #[test_id(toall3e)]
    #[test]
    fn a_declared_none_floor_reads_no_floor_on_the_page() {
        let v = render_json(
            &Snapshot::parse(&FIXTURE.replace("TARGET='5'", "TARGET='-'")),
            NOW,
        );
        assert!(lines(&v, "top")[0].contains("no floor"), "{v}");
    }

    #[test_id(t6guy3t)]
    #[test]
    fn with_nothing_read_the_page_reads_question_marks_never_zero() {
        let none = render_json(&Snapshot::parse(""), NOW);
        let text = lines(&none, "top").join(" ") + &lines(&none, "sections").join(" ");
        assert!(
            text.contains("GOODPUT ?/day of ?") && !text.contains('0'),
            "{text}"
        );
    }

    #[test_id(t84d41b)]
    #[test]
    fn no_line_on_the_page_is_wider_than_a_phone() {
        let v = render_json(&Snapshot::parse(FIXTURE), NOW);
        let all: Vec<String> = lines(&v, "top")
            .into_iter()
            .chain(lines(&v, "sections"))
            .collect();
        assert!(all.len() > 4, "{all:?}");
        assert!(
            all.iter().all(|l| l.chars().count() as i64 <= PHONE_COLS),
            "{all:?}"
        );
    }
}
