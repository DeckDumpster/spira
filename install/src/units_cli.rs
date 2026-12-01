//! `units-install`'s argument parser, apart from the program so it is tested without running it.

pub const USAGE: &str = "usage: units-install [<instance>] [--diff | --render | --laptop | --drift | --list-manifest | --list-enable | --list-optional | --list-templates | --list-union | --list-manifest-union]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Diff,
    Render,
    Laptop,
    Drift,
    ListManifest,
    ListEnable,
    ListOptional,
    ListTemplates,
    ListUnion,
    ListManifestUnion,
}

const MODES: [(&str, Mode); 10] = [
    ("--diff", Mode::Diff),
    ("--render", Mode::Render),
    ("--laptop", Mode::Laptop),
    ("--drift", Mode::Drift),
    ("--list-manifest", Mode::ListManifest),
    ("--list-enable", Mode::ListEnable),
    ("--list-optional", Mode::ListOptional),
    ("--list-templates", Mode::ListTemplates),
    ("--list-union", Mode::ListUnion),
    ("--list-manifest-union", Mode::ListManifestUnion),
];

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
            ("--laptop", Mode::Laptop),
            ("--drift", Mode::Drift),
            ("--list-manifest", Mode::ListManifest),
            ("--list-enable", Mode::ListEnable),
            ("--list-optional", Mode::ListOptional),
            ("--list-templates", Mode::ListTemplates),
            ("--list-union", Mode::ListUnion),
            ("--list-manifest-union", Mode::ListManifestUnion),
        ] {
            assert_eq!(parsed(&[flag]), Ok((None, Some(mode))), "{flag}");
            assert_eq!(parsed(&["t1", flag]), Ok((Some("t1".into()), Some(mode))), "{flag}");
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
        for args in [&["--check"][..], &["--bogus"], &["t1", "--check"], &["--diff", "--bogus"], &["-n"]] {
            assert_eq!(parsed(args), Err(USAGE.to_string()), "{args:?}");
        }
    }
}
