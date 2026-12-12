//! The install phase that gives the coding agent client the `spira-sub` channel plugin. It is
//! left disabled for the user; only the Concierge's own session settings enable it.

use spira_config::claude_channel::{marketplace_dir, PLUGIN_ID};
use std::path::Path;

/// `claude`'s arguments, in order. The client copies the plugin and keeps the marketplace path
/// as given, so the path goes through `current` and never names one release. A re-run succeeds:
/// `add` accepts a present marketplace, and `install` re-enables, so `disable` has work to do.
pub fn commands(releases: &Path) -> [Vec<String>; 3] {
    let marketplace = marketplace_dir(releases).display().to_string();
    let argv = |words: &[&str]| {
        words
            .iter()
            .chain(&["--scope", "user"])
            .map(|w| w.to_string())
            .collect::<Vec<_>>()
    };
    [
        argv(&["plugin", "marketplace", "add", &marketplace]),
        argv(&["plugin", "install", PLUGIN_ID]),
        argv(&["plugin", "disable", PLUGIN_ID]),
    ]
}

#[derive(Debug, Clone, Copy)]
pub enum Mode {
    Dry,
    Run { claude_on_path: bool },
}

pub const CLIENT_ABSENT: &str =
    "claude is not on PATH, so the spira-sub channel plugin cannot be installed";

fn client_absent(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::Run {
            claude_on_path: false
        }
    )
}

/// What an install says in place of the plugin, when `mode` has no client to give it to. The
/// command carries both variables `spira-install` refuses to run without.
pub fn absent_warning(mode: Mode, releases: &Path, toml: &str) -> Option<String> {
    let current = releases.join("current").display().to_string();
    client_absent(mode).then(|| {
        format!(
            "{CLIENT_ABSENT}; it was not installed. Once the agent client is installed, run: \
             SPIRA_TOML={toml} SPIRA_RELEASE={current} {current}/bin/spira-install --channel-plugin"
        )
    })
}

/// Runs [`commands`] through `claude`, which returns an exit code; whether anything ran. A dry
/// run hands each to `would` instead. With no client, nothing runs: see [`absent_warning`].
pub fn phase(
    releases: &Path,
    mode: Mode,
    would: &mut dyn FnMut(&str),
    claude: &mut dyn FnMut(&[String]) -> i32,
) -> Result<bool, String> {
    if client_absent(mode) {
        return Ok(false);
    }
    for argv in commands(releases) {
        let line = format!("claude {}", argv.join(" "));
        match mode {
            Mode::Dry => would(&format!("run: {line}")),
            Mode::Run { .. } => match claude(&argv) {
                0 => {}
                rc => return Err(format!("`{line}` exited {rc}")),
            },
        }
    }
    Ok(matches!(mode, Mode::Run { .. }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test_id(tlm21n4)]
    #[test]
    fn the_plugin_is_added_installed_and_left_disabled_from_the_current_release() {
        let td = testkit::TempDir::new("channel-argv");
        std::fs::create_dir_all(td.path().join(SHA)).unwrap();
        std::os::unix::fs::symlink(SHA, td.path().join("current")).unwrap();
        let marketplace = td
            .path()
            .join("current/spira/claude-plugins")
            .display()
            .to_string();
        let said: Vec<String> = commands(td.path())
            .iter()
            .map(|argv| argv.join(" "))
            .collect();
        assert_eq!(
            said,
            [
                format!("plugin marketplace add {marketplace} --scope user"),
                "plugin install spira-sub@spira --scope user".to_string(),
                "plugin disable spira-sub@spira --scope user".to_string(),
            ]
        );
        assert!(said.iter().all(|line| !line.contains(SHA)), "{said:?}");
    }

    #[test_id(t8xdxda)]
    #[test]
    fn a_dry_run_says_each_command_and_runs_none() {
        let mut said = Vec::new();
        let releases = Path::new("releases");
        let changed = phase(
            releases,
            Mode::Dry,
            &mut |line| said.push(line.to_string()),
            &mut |argv| panic!("a dry run ran {argv:?}"),
        );
        assert_eq!(changed, Ok(false));
        let want: Vec<String> = commands(releases)
            .iter()
            .map(|argv| format!("run: claude {}", argv.join(" ")))
            .collect();
        assert_eq!(said, want);
    }

    #[test_id(tlfh40f)]
    #[test]
    fn the_first_command_that_fails_ends_the_phase_naming_it() {
        let mut ran = 0;
        let why = phase(
            Path::new("releases"),
            Mode::Run {
                claude_on_path: true,
            },
            &mut |_| {},
            &mut |_| {
                ran += 1;
                if ran == 2 {
                    3
                } else {
                    0
                }
            },
        )
        .unwrap_err();
        assert_eq!(ran, 2);
        assert!(
            why.contains("claude plugin install spira-sub@spira --scope user") && why.contains('3'),
            "{why}"
        );
    }

    #[test_id(tn2pr8b)]
    #[test]
    fn without_claude_on_path_the_phase_succeeds_running_nothing_and_names_the_later_command() {
        let mode = Mode::Run {
            claude_on_path: false,
        };
        let changed = phase(
            Path::new("releases"),
            mode,
            &mut |line| panic!("said {line}"),
            &mut |argv| panic!("ran {argv:?}"),
        );
        assert_eq!(changed, Ok(false));
        let warning =
            absent_warning(mode, Path::new("releases"), "config.toml").expect("a warning");
        assert!(
            warning.contains(
                "SPIRA_TOML=config.toml SPIRA_RELEASE=releases/current \
                 releases/current/bin/spira-install --channel-plugin"
            ),
            "{warning}"
        );
    }
}
