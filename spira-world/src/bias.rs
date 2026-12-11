//! The `bias` program over the lifecycle store's `bias` verb: the operator's order of groups.

use spira_store::bias::Bias;
use spira_store::lc_call::LcClient;

use crate::clock::utc_iso;

pub const USAGE: &str = "usage: bias set <rule>... | show | clear   (rules: issues:<repo>, request:<id>, epic:<id>, label:<label>)";

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Set(Vec<String>),
    Show,
    Clear,
}

/// The command `args` name; a flag is refused, because the setter is never named by the caller.
pub fn parse(args: &[String]) -> Result<Cmd, String> {
    let (verb, rest) = args.split_first().ok_or(USAGE)?;
    if let Some(flag) = rest.iter().find(|a| a.starts_with('-')) {
        return Err(format!(
            "unknown flag {flag:?}; nothing was changed\n{USAGE}"
        ));
    }
    match (verb.as_str(), rest) {
        ("set", rules) => Ok(Cmd::Set(rules.to_vec())),
        ("show", []) => Ok(Cmd::Show),
        ("clear", []) => Ok(Cmd::Clear),
        _ => Err(USAGE.into()),
    }
}

/// What `show` prints: a line per rule in order, then `rest`, then who set it and when.
pub fn render(bias: Option<&Bias>) -> Vec<String> {
    let Some(b) = bias else {
        return vec!["no bias".into()];
    };
    let mut lines = b.rules.clone();
    lines.push("rest".into());
    lines.push(format!("set by {} at {}", b.set_by, utc_iso(b.set_at)));
    lines
}

/// Why a call failed, with the exit code the program ends on: the store's own for a refusal.
pub type Failed = (i32, String);

fn ask(client: &LcClient, argv: &[&str]) -> Result<String, Failed> {
    let reply = client.call(argv).map_err(|e| (1, e.to_string()))?;
    if reply.code != 0 {
        return Err((reply.code, reply.text().to_string()));
    }
    Ok(reply.out.trim().to_string())
}

pub fn show(client: &LcClient) -> Result<Vec<String>, Failed> {
    let out = ask(client, &["bias", "show"])?;
    let bias: Option<Bias> =
        serde_json::from_str(&out).map_err(|e| (1, format!("spira-lc answered no JSON: {e}")))?;
    Ok(render(bias.as_ref()))
}

pub fn set(client: &LcClient, rules: &[String], actor: &str) -> Result<(), Failed> {
    let mut argv = vec!["bias", "set"];
    argv.extend(rules.iter().map(String::as_str));
    argv.extend(["--actor", actor]);
    ask(client, &argv).map(drop)
}

pub fn clear(client: &LcClient, actor: &str) -> Result<(), Failed> {
    ask(client, &["bias", "clear", "--actor", actor]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(tbf1f53)]
    #[test]
    fn show_prints_the_rules_in_order_then_rest_then_the_setter() {
        let b = Bias {
            rules: words(&["issues:spira", "request:sp-6w66a7"]),
            set_by: "op".into(),
            set_at: 0,
        };
        assert_eq!(
            render(Some(&b)),
            [
                "issues:spira",
                "request:sp-6w66a7",
                "rest",
                "set by op at 1970-01-01T00:00:00Z"
            ]
        );
        assert_eq!(render(None), ["no bias"]);
    }

    #[test_id(t7lq6fj)]
    #[test]
    fn a_flag_that_names_the_setter_is_an_unknown_flag() {
        let err = parse(&words(&["set", "--owner", "x", "label:a"])).unwrap_err();
        assert!(err.contains("unknown flag \"--owner\""), "{err}");
        assert_eq!(
            parse(&words(&["set", "label:a"])),
            Ok(Cmd::Set(words(&["label:a"])))
        );
        let line = |l: &str| words(&l.split(' ').collect::<Vec<_>>());
        assert_eq!(parse(&line("show")), Ok(Cmd::Show));
        assert_eq!(parse(&line("clear")), Ok(Cmd::Clear));
        assert!(parse(&line("show x")).is_err());
    }
}
