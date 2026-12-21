//! `health once [rows [cols]]` — the ops pane's own tree, printed once, drawn from the document
//! the scheduler keeps (`lcview::document_path`) with the operator's saved view state.
//! `health::{model, ages, inflight, goodput, sections}` are the readers Loom and the watchtower
//! share.

pub mod ages;
pub mod colors;
pub mod fmt;
pub mod goodput;
pub mod inflight;
pub mod model;
pub mod sections;
pub mod term;

use std::path::Path;

use crate::lcpane::{load_ui, read_view};
use crate::lctui::layout;

pub const USAGE: &str = "usage: health once [rows [cols]]";

/// The tree at `rows` × `cols`, or the line saying why there is no document to draw.
pub fn once_text(
    view_dir: &Path,
    ui_path: Option<&Path>,
    now: i64,
    rows: usize,
    cols: usize,
) -> String {
    let ui = load_ui(ui_path);
    match read_view(view_dir, now, ui.repo.as_deref()) {
        Ok(view) => layout(&view, &ui, cols, rows).lines.join("\n"),
        Err(e) => e,
    }
}

/// `TIOCGWINSZ` on whichever of stdout, stdin and stderr is a tty, then `$LINES`/`$COLUMNS`, then 24×80.
fn term_size() -> (usize, usize) {
    for fd in [libc::STDOUT_FILENO, libc::STDIN_FILENO, libc::STDERR_FILENO] {
        if let Some((r, c)) = term::winsize_of_fd(fd) {
            return (r as usize, c as usize);
        }
    }
    let var = |k: &str| {
        std::env::var(k)
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&v: &usize| v > 0)
    };
    (var("LINES").unwrap_or(24), var("COLUMNS").unwrap_or(80))
}

fn size(arg: Option<&String>, real: usize) -> Result<usize, String> {
    arg.map_or(Ok(real), |a| {
        a.parse()
            .map(|n: usize| if n == 0 { real } else { n })
            .map_err(|_| USAGE.to_string())
    })
}

/// What `health <args>` prints, or the refusal.
pub fn run(args: &[String]) -> Result<String, String> {
    match args.first().map(String::as_str) {
        Some("once") if args.len() <= 3 => {
            let (rows, cols) = term_size();
            let (rows, cols) = (size(args.get(1), rows)?, size(args.get(2), cols)?);
            let runtime = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).ok_or("health: XDG_RUNTIME_DIR is unset — there is no runtime directory to read the document from")?;
            let ui = spira_config::process::cfg("SPIRA_RUN")
                .ok()
                .map(|run| Path::new(run.trim()).join("lcview").join("ui.json"));
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            Ok(once_text(
                &spira_config::cockpit_view_dir(Path::new(&runtime)),
                ui.as_deref(),
                now,
                rows,
                cols,
            ))
        }
        _ => Err(USAGE.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lctui::{Mode, Ui};
    use crate::lcview::{document_path, Snapshot};

    const NOW: i64 = 1_800_000_000;

    const LIVE_CLAIM_VIEW: &str = include_str!("../tests/fixtures/live-claim-view.json");

    fn live_snapshot() -> Snapshot {
        let rows: Vec<serde_json::Value> = serde_json::from_str(LIVE_CLAIM_VIEW).unwrap();
        let mut doc = Snapshot {
            now: NOW,
            good_at: NOW,
            ..Default::default()
        };
        for r in &rows {
            let (row, meta) = crate::lcview::live_row(r).unwrap();
            doc.meta.insert(row.id.clone(), meta);
            doc.rows.push(row);
        }
        crate::lcview::apply_claim_views(&mut doc);
        doc
    }

    fn plant(dir: &Path) -> Snapshot {
        let doc = live_snapshot();
        std::fs::write(document_path(dir), serde_json::to_vec(&doc).unwrap()).unwrap();
        std::fs::File::open(document_path(dir))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW as u64))
            .unwrap();
        doc
    }

    #[test_id(t8taotc)]
    #[test]
    fn once_draws_the_pane_with_the_operators_saved_view_state() {
        let dir = testkit::TempDir::new("health-once-ui");
        let doc = plant(dir.path());
        let ui_path = dir.path().join("ui.json");
        let mut ui = Ui::default();
        ui.set("state/WORKING", Mode::Collapsed);
        std::fs::write(&ui_path, serde_json::to_vec(&ui).unwrap()).unwrap();
        let view = crate::lcview::view(&doc);

        let drawn = once_text(dir.path(), Some(&ui_path), NOW, 30, 100);
        assert!(
            drawn.contains("first claimable") || drawn.contains("claimable"),
            "the fixture's claim view is drawn: {drawn}"
        );
        assert_eq!(drawn, layout(&view, &ui, 100, 30).lines.join("\n"));
        assert_eq!(
            once_text(dir.path(), None, NOW, 30, 100),
            layout(&view, &Ui::default(), 100, 30).lines.join("\n"),
            "no saved state draws the default tree"
        );
        assert_ne!(
            once_text(dir.path(), Some(&ui_path), NOW, 30, 100),
            once_text(dir.path(), None, NOW, 30, 100),
            "the saved state is read"
        );
    }

    #[test_id(tg614uk)]
    #[test]
    fn once_says_why_there_is_nothing_to_draw_when_no_document_is_kept() {
        let dir = testkit::TempDir::new("health-once-none");
        assert!(once_text(dir.path(), None, NOW, 30, 100).contains("is the scheduler running?"));
    }

    #[test_id(topagjc)]
    #[test]
    fn only_once_is_a_verb_and_its_sizes_are_numbers() {
        for args in [
            &["render-many"][..],
            &["loop"],
            &[],
            &["once", "x"],
            &["once", "1", "2", "3"],
        ] {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            assert_eq!(run(&args), Err(USAGE.to_string()), "{args:?}");
        }
        assert_eq!(
            (
                size(Some(&"0".to_string()), 24),
                size(None, 24),
                size(Some(&"7".to_string()), 24)
            ),
            (Ok(24), Ok(24), Ok(7)),
            "0 and no value are the real size"
        );
    }
}
