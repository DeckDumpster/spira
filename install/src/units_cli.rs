//! `units-install`'s argument parser and `--drift` verdict, apart from the program so they are
//! tested without running it.

use crate::unit_drift::UnitDrift;

/// What `--drift` prints on stdout and stderr, and its exit code.
#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub stdout: String,
    pub stderr: String,
    pub exit: u8,
}

pub fn drift_report(drift: UnitDrift) -> Report {
    let (stdout, stderr, exit) = match drift {
        UnitDrift::Clean => ("units: clean\n".to_string(), String::new(), 0),
        UnitDrift::Drift(text) => (text, String::new(), 1),
        UnitDrift::Unreadable => (String::new(), "units-install: --drift: the config, the unit directory or this box's unit manifest could not be read\n".to_string(), 3),
    };
    Report {
        stdout,
        stderr,
        exit,
    }
}

pub const USAGE: &str = "usage: units-install [<instance>] [--diff | --render | --drift | --list-manifest | --list-enable | --list-optional | --list-templates | --list-union | --list-manifest-union]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Diff,
    Render,
    Drift,
    ListManifest,
    ListEnable,
    ListOptional,
    ListTemplates,
    ListUnion,
    ListManifestUnion,
}

const MODES: [(&str, Mode); 9] = [
    ("--diff", Mode::Diff),
    ("--render", Mode::Render),
    ("--drift", Mode::Drift),
    ("--list-manifest", Mode::ListManifest),
    ("--list-enable", Mode::ListEnable),
    ("--list-optional", Mode::ListOptional),
    ("--list-templates", Mode::ListTemplates),
    ("--list-union", Mode::ListUnion),
    ("--list-manifest-union", Mode::ListManifestUnion),
];

/// Refuses an install (no mode) while the deployment adapter `adapter` owns the units; a mode
/// that only reads is left alone.
pub fn guard(mode: Option<Mode>, adapter: &str) -> Result<(), String> {
    match mode {
        None => crate::adapter::refuse("units-install", adapter),
        Some(_) => Ok(()),
    }
}

/// The instance and the mode; no mode is an install. A flag that is not a mode is refused,
/// because ignoring it would run that install.
pub fn parse(args: &[String]) -> Result<(Option<String>, Option<Mode>), String> {
    let mut instance = None;
    let mut mode = None;
    for a in args {
        match MODES.iter().find(|(flag, _)| flag == a) {
            Some((_, m)) => mode = Some(*m),
            None if a.starts_with('-') => return Err(USAGE.to_string()),
            None => {
                instance.get_or_insert_with(|| a.clone());
            }
        }
    }
    Ok((instance, mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<(Option<String>, Option<Mode>), String> {
        parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test_id(t9c6zoo)]
    #[test]
    fn every_mode_flag_parses_to_its_mode_beside_an_instance() {
        for (flag, mode) in [
            ("--diff", Mode::Diff),
            ("--render", Mode::Render),
            ("--drift", Mode::Drift),
            ("--list-manifest", Mode::ListManifest),
            ("--list-enable", Mode::ListEnable),
            ("--list-optional", Mode::ListOptional),
            ("--list-templates", Mode::ListTemplates),
            ("--list-union", Mode::ListUnion),
            ("--list-manifest-union", Mode::ListManifestUnion),
        ] {
            assert_eq!(parsed(&[flag]), Ok((None, Some(mode))), "{flag}");
            assert_eq!(
                parsed(&["t1", flag]),
                Ok((Some("t1".into()), Some(mode))),
                "{flag}"
            );
            assert!(USAGE.contains(flag), "the usage line omits {flag}");
        }
    }

    #[test_id(tw13sz4)]
    #[test]
    fn a_bare_word_is_the_instance_and_no_mode_is_an_install() {
        assert_eq!(parsed(&["t1"]), Ok((Some("t1".into()), None)));
        assert_eq!(parsed(&[]), Ok((None, None)));
    }

    #[test_id(tcssdc7)]
    #[test]
    fn an_unknown_flag_is_refused_with_the_usage_line_rather_than_installing() {
        for args in [
            &["--check"][..],
            &["--bogus"],
            &["t1", "--check"],
            &["--diff", "--bogus"],
            &["-n"],
        ] {
            assert_eq!(parsed(args), Err(USAGE.to_string()), "{args:?}");
        }
    }

    #[test_id(t3lwkua)]
    #[test]
    fn drift_prints_the_checks_lines_and_exits_by_verdict() {
        let r = drift_report(UnitDrift::Clean);
        assert_eq!(
            (r.stdout.as_str(), r.stderr.as_str(), r.exit),
            ("units: clean\n", "", 0)
        );
        let r = drift_report(UnitDrift::Drift("UNSHIPPED /u/a.service (x)\n".into()));
        assert_eq!(
            (r.stdout.as_str(), r.stderr.as_str(), r.exit),
            ("UNSHIPPED /u/a.service (x)\n", "", 1)
        );
        let r = drift_report(UnitDrift::Unreadable);
        assert_eq!((r.stdout.as_str(), r.exit), ("", 3));
        assert!(!r.stderr.is_empty());
    }
}
