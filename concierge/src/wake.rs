//! One try to type a prompt into the session.

use crate::tmux::Tmux;
use crate::{lock, seconds, stop, Said, Site};

const BUSY: i32 = 75;
const PROMPT: char = '❯';

pub fn wake(s: &Site, text: &str) -> Said<()> {
    if text.is_empty() {
        return Err(stop(2, "usage: concierge.sh wake \"<text>\""));
    }
    let t = Tmux::of(s);
    if !t.has_session() {
        return Err(stop(1, "not running"));
    }
    if t.pane_dead() {
        return Err(stop(1, format!(
            "refusing to wake — the session exists but its pane process has exited\n  tmux -L {} attach -t {}   # see what is left, then: {} start",
            s.socket, s.session, s.script()
        )));
    }
    // Two callers never interleave their keystrokes.
    let _one = lock(&s.run.join("concierge-wake.lock"), None)
        .map_err(|e| stop(1, format!("concierge-wake.lock: {e}")))?;
    let before = t.look();
    // waits-on: the pane's cursor — one settle between two looks shows whether it moved
    std::thread::sleep(seconds("CONCIERGE_WAKE_SETTLE_SECS", 1.0));
    let still = match (before, t.look()) {
        (Some((_, was)), Some((pane, is))) => was == is && !typed(&pane),
        _ => false,
    };
    if !still {
        return Err(stop(
            BUSY,
            format!(
                "wake not delivered — the input line of {} holds text or is moving",
                s.session
            ),
        ));
    }
    match t.type_line(text) {
        true => Ok(()),
        false => Err(stop(1, "wake not delivered — tmux would not type it")),
    }
}

/// Whether the input line of `pane` holds something a person typed. The client's own example is
/// faint, but for the cell under the cursor, which is reversed.
fn typed(pane: &str) -> bool {
    // The last one: what was sent before stands above it, behind the same mark.
    let mut lines = pane.lines().filter_map(input_line);
    let Some(cells) = lines.next_back() else {
        return false;
    };
    let shown = |c: &&Cell| !c.glyph.is_whitespace();
    let example = cells.iter().filter(shown).any(|c| c.faint);
    cells
        .iter()
        .filter(shown)
        .any(|c| !(c.faint || c.reversed && example))
}

struct Cell {
    glyph: char,
    faint: bool,
    reversed: bool,
}

/// What stands after the prompt mark, when the line begins with one.
fn input_line(line: &str) -> Option<Vec<Cell>> {
    let mut cells = Vec::new();
    let (mut faint, mut reversed) = (false, false);
    let mut rest = line.chars();
    while let Some(glyph) = rest.next() {
        if glyph != '\u{1b}' {
            cells.push(Cell {
                glyph,
                faint,
                reversed,
            });
            continue;
        }
        if rest.next() != Some('[') {
            continue;
        }
        let mut codes = String::new();
        let end = rest.by_ref().find(|c| {
            let last = ('@'..='~').contains(c);
            if !last {
                codes.push(*c);
            }
            last
        });
        if end == Some('m') {
            style(&codes, &mut faint, &mut reversed);
        }
    }
    let mark = cells.iter().position(|c| !c.glyph.is_whitespace())?;
    (cells[mark].glyph == PROMPT).then(|| cells.split_off(mark + 1))
}

fn style(codes: &str, faint: &mut bool, reversed: &mut bool) {
    let mut codes = codes.split(';');
    while let Some(code) = codes.next() {
        match code {
            "" | "0" => (*faint, *reversed) = (false, false),
            "2" => *faint = true,
            "22" => *faint = false,
            "7" => *reversed = true,
            "27" => *reversed = false,
            // A colour's own numbers are no styles.
            "38" | "48" | "58" => match codes.next() {
                Some("5") => drop(codes.next()),
                Some("2") => drop(codes.nth(2)),
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENT: &str = "\u{1b}[38;5;248m❯\u{a0}\u{1b}[38;5;231mread the handoff\u{1b}[39m\n\n";

    #[test_id(tt1u3wf)]
    #[test]
    fn the_clients_faint_example_is_not_typed_text() {
        for example in [
            "❯\u{a0}\u{1b}[2mTry \"write a test for <filepath>\"\u{1b}[0m",
            "❯\u{a0}\u{1b}[7mT\u{1b}[27;2mry \"write a test\"\u{1b}[22m",
            "❯\u{a0}",
            "❯\u{a0}\u{1b}[7m \u{1b}[27m",
        ] {
            assert!(!typed(&format!("{SENT}{example}\n───")), "{example:?}");
        }
    }

    #[test_id(tfyl8mi)]
    #[test]
    fn what_a_person_typed_is_whatever_its_colour() {
        for text in [
            "❯\u{a0}hello",
            "❯\u{a0}\u{1b}[38;5;2mhello\u{1b}[39m",
            "❯\u{a0}\u{1b}[38;2;2;2;2mhello\u{1b}[39m",
            "❯\u{a0}\u{1b}[7mh\u{1b}[27m",
            "❯\u{a0}hi \u{1b}[2mfinished for you\u{1b}[22m",
        ] {
            assert!(typed(&format!("{SENT}{text}\n───")), "{text:?}");
        }
    }
}
