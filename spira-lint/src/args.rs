use std::path::PathBuf;

pub const USAGE: &str = "usage: spira-lint [--root <dir>] [--only <rule>] [--base <rev> | --diff <rev>] [--emit-allow] [--findings <file>] [--deny-list <file>] [--gate-bead <id>]… [--upgrade-item] [--upgrade-member <id>]…\n       spira-lint --only inventory --scan <file>";

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub root: Option<PathBuf>,
    pub only: Option<String>,
    pub base: Option<String>,
    pub scan: Option<PathBuf>,
    pub diff: bool,
    pub emit_allow: bool,
    pub findings_file: Option<PathBuf>,
    pub deny_list: Option<String>,
    pub registry_waived: bool,
    pub gate_bead: Vec<String>,
    pub upgrade_item: bool,
    pub upgrade_member: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Args),
    Help,
}

pub fn parse_args(
    argv: impl Iterator<Item = String>,
    default_base: Option<String>,
) -> Result<Parsed, String> {
    let mut out = Args {
        base: default_base.clone(),
        ..Args::default()
    };
    let argv: Vec<String> = argv.collect();
    let old_fast_tier = matches!(argv.as_slice(), [flag, base] if flag == "--diff" && default_base.as_ref() == Some(base));
    let mut args = argv.into_iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--root" => out.root = args.next().map(PathBuf::from),
            "--only" => out.only = args.next(),
            "--base" => out.base = args.next(),
            "--diff" => {
                out.base = args.next();
                out.diff = true;
            }
            "--emit-allow" => out.emit_allow = true,
            "--findings" => out.findings_file = args.next().map(PathBuf::from),
            "--scan" => out.scan = args.next().map(PathBuf::from),
            "--deny-list" => match args.next().filter(|v| !v.is_empty()) {
                Some(v) => out.deny_list = Some(v),
                None => {
                    return Err("spira-lint: --deny-list names no file — the caller handed no deny list (SPIRA_TEST_DENY_LIST); refusing to check test-id-row-orphan against none".into())
                }
            },
            "--gate-bead" => match args.next() {
                Some(v) => out.gate_bead.extend(Some(v).filter(|v| !v.is_empty())),
                None => return Err(format!("spira-lint: --gate-bead takes an item id, or an empty value for none\n{USAGE}")),
            },
            "--upgrade-item" => out.upgrade_item = true,
            "--upgrade-member" => match args.next().filter(|v| !v.is_empty()) {
                Some(v) => out.upgrade_member.push(v),
                None => return Err(format!("spira-lint: --upgrade-member takes an item id\n{USAGE}")),
            },
            "-h" | "--help" => return Ok(Parsed::Help),
            _ => return Err(format!("spira-lint: unknown argument {a}\n{USAGE}")),
        }
    }
    // Two callers in a release older than this refusal name no deny list, and refusing them reds
    // every branch they judge: a round (--findings) and the fast tier (`--diff <base>` alone, on
    // the base it also exports). The orphan rule then reports `checked 0`, which the gate reads as a failure.
    out.registry_waived = out.deny_list.is_none() && (out.findings_file.is_some() || old_fast_tier);
    Ok(Parsed::Run(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    fn argv(a: &[&str]) -> impl Iterator<Item = String> {
        a.iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test_id(tt5ti2m)]
    #[test]
    fn an_empty_deny_list_value_is_refused_naming_the_missing_input() {
        let e = parse_args(argv(&["--deny-list", ""]), None).unwrap_err();
        assert!(
            e.contains("--deny-list names no file") && e.contains("SPIRA_TEST_DENY_LIST"),
            "{e}"
        );
        assert!(parse_args(argv(&["--deny-list"]), None).is_err());
    }

    #[test_id(taz1kyq)]
    #[test]
    fn a_deny_list_path_is_carried_onto_the_arguments() {
        let Ok(Parsed::Run(a)) = parse_args(argv(&["--deny-list", "x/deny"]), None) else {
            panic!()
        };
        assert_eq!(a.deny_list.as_deref(), Some("x/deny"));
    }

    #[test_id(tkkonvj)]
    #[test]
    fn a_findings_run_waives_the_registry_only_when_it_names_no_deny_list() {
        let waived = |a: &[&str]| match parse_args(argv(a), None) {
            Ok(Parsed::Run(a)) => a.registry_waived,
            other => panic!("{other:?}"),
        };
        assert!(waived(&["--findings", "f"]));
        assert!(!waived(&["--findings", "f", "--deny-list", "d"]));
        assert!(!waived(&["--diff", "b"]));
    }

    #[test_id(tgkqx8l)]
    #[test]
    fn the_fast_tier_of_a_release_older_than_the_refusal_waives_the_registry() {
        let waived =
            |a: &[&str], env: Option<&str>| match parse_args(argv(a), env.map(String::from)) {
                Ok(Parsed::Run(a)) => a.registry_waived,
                other => panic!("{other:?}"),
            };
        assert!(waived(&["--diff", "b"], Some("b")));
        assert!(!waived(&["--diff", "b"], Some("other")));
        assert!(
            !waived(&["--diff", "b"], None),
            "a builder's reproduce line is refused"
        );
        assert!(!waived(&["--base", "b"], Some("b")));
        assert!(!waived(&["--diff", "b", "--deny-list", "d"], Some("b")));
        assert!(
            !waived(&["--diff", "b", "--only", "r"], Some("b")),
            "the old call has no other argument"
        );
    }

    #[test_id(tsd5s6w)]
    #[test]
    fn the_gated_item_is_carried_and_an_empty_value_names_none() {
        for (value, want) in [("sp-x", Some("sp-x")), ("", None)] {
            let Ok(Parsed::Run(a)) = parse_args(argv(&["--gate-bead", value]), None) else {
                panic!("{value:?}")
            };
            assert_eq!(a.gate_bead, want.into_iter().collect::<Vec<_>>());
        }
        let e = parse_args(argv(&["--gate-bead"]), None).unwrap_err();
        assert!(e.contains("--gate-bead"), "{e}");
        assert!(USAGE.contains("--gate-bead <id>"), "{USAGE}");
    }
}
