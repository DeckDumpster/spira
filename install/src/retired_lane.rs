//! Names the repo rows of the operator's config that still list a lane value this release does
//! not know. Reports only: the operator's config and the generated repo map are never written.

use std::path::Path;

/// One line per unknown lane value, in spira-config's own form (`repo.<name>.lanes[i]: unknown
/// value "x" …`). A config that cannot be read reports nothing here; the config phase refuses it.
pub fn report(toml: &Path) -> Vec<String> {
    match spira_config::load_with_warnings(toml) {
        Ok((_, warnings)) => warnings
            .into_iter()
            .filter(|w| w.starts_with("repo.") && w.contains(".lanes["))
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: &str = "[repo.spira]\npath = \"/tmp/x\"\nmode = \"push\"\nlanes = [\"plan\", \"groom\", \"spike\", \"incident\"]\n";

    #[test_id(tr7l4ne)]
    #[test]
    fn a_row_listing_an_unknown_lane_is_named_and_the_file_is_left_alone() {
        let d = testkit::TempDir::new("retired-lane");
        let f = d.join(spira_config::FILE_NAME);
        std::fs::write(&f, ROW).unwrap();
        let lines = report(&f);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("repo.spira.lanes[1]") && lines[0].contains("groom"));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), ROW);
    }

    #[test_id(tr7l4nf)]
    #[test]
    fn a_row_of_known_lanes_reports_nothing() {
        let d = testkit::TempDir::new("retired-lane-none");
        let f = d.join(spira_config::FILE_NAME);
        std::fs::write(&f, ROW.replace("\"groom\", ", "")).unwrap();
        assert!(report(&f).is_empty());
    }
}
