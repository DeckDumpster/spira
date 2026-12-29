//! Which settings win: what a person or install wrote on this machine stays, everything else
//! comes from the old one, except the agent (the old one's) and the backup address (new). A
//! carried path that is not here is named, never guessed.

use spira_config::writers::{Records, Writer};

const AGENT: &str = "spira.agent";
const BACKUP_URL: &str = "spira.lc_backup_url";

/// A path under the old machine's home, under this one's. Lists joined by `:` too.
pub fn reroot(value: &str, old_home: &str, new_home: &str) -> String {
    if old_home.is_empty() || old_home == "/" {
        return value.to_string();
    }
    value
        .split(':')
        .map(|part| match part.strip_prefix(old_home) {
            Some("") => new_home.to_string(),
            Some(rest) if rest.starts_with('/') => format!("{new_home}{rest}"),
            _ => part.to_string(),
        })
        .collect::<Vec<_>>()
        .join(":")
}

fn reroot_value(v: &toml::Value, old_home: &str, new_home: &str) -> toml::Value {
    match v {
        toml::Value::String(s) => toml::Value::String(reroot(s, old_home, new_home)),
        toml::Value::Array(a) => toml::Value::Array(
            a.iter()
                .map(|v| reroot_value(v, old_home, new_home))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn leaves<'a>(
    at: &mut Vec<String>,
    t: &'a toml::Table,
    out: &mut Vec<(Vec<String>, &'a toml::Value)>,
) {
    for (k, v) in t {
        at.push(k.clone());
        match v {
            toml::Value::Table(inner) => leaves(at, inner, out),
            v => out.push((at.clone(), v)),
        }
        at.pop();
    }
}

fn get<'a>(t: &'a toml::Table, path: &[String]) -> Option<&'a toml::Value> {
    let (last, parents) = path.split_last()?;
    let mut at = t;
    for p in parents {
        at = at.get(p)?.as_table()?;
    }
    at.get(last)
}

fn set(t: &mut toml::Table, path: &[String], v: toml::Value) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut at = t;
    for p in parents {
        let next = at
            .entry(p.clone())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(next) = next.as_table_mut() else {
            return;
        };
        at = next;
    }
    at.insert(last.clone(), v);
}

/// Dotted paths, as their parts, with the value each is to take.
type Keys = Vec<(Vec<String>, toml::Value)>;

pub struct Merged {
    pub table: toml::Table,
    /// The dotted paths that changed.
    pub wrote: Vec<String>,
    /// Carried values that are not on this machine.
    pub named: Vec<String>,
}

pub struct Homes<'a> {
    pub old: &'a str,
    pub new: &'a str,
}

/// `valid` judges a table: a value this release refuses is named and left as it was.
pub fn merge(
    new: &toml::Table,
    writers: &Records,
    old: &toml::Table,
    homes: &Homes,
    exists: &dyn Fn(&str) -> bool,
    valid: &dyn Fn(&toml::Table) -> Result<(), String>,
) -> Merged {
    let mut out = Merged {
        table: new.clone(),
        wrote: Vec::new(),
        named: Vec::new(),
    };
    let mut carried = Vec::new();
    leaves(&mut Vec::new(), old, &mut carried);
    // A table this machine lacks is judged whole: its first key alone would be refused.
    let mut groups: Vec<(Vec<String>, Keys)> = Vec::new();
    for (path, value) in carried {
        let dotted = path.join(".");
        let answered = matches!(
            writers.get(&dotted),
            Some(Writer::Install | Writer::Operator)
        );
        if dotted == BACKUP_URL || (answered && dotted != AGENT) {
            continue;
        }
        let value = reroot_value(value, homes.old, homes.new);
        let here = get(new, &path);
        if here == Some(&value) {
            continue;
        }
        let is_checkout =
            path.first().is_some_and(|p| p == "repo") && path.ends_with(&["path".into()]);
        if let Some(text) = value
            .as_str()
            .filter(|s| s.starts_with('/') && !s.contains(':'))
        {
            if !is_checkout && !exists(text) {
                // What stands here for the agent is the release's stand-in, which must not stay.
                let kept = here
                    .and_then(toml::Value::as_str)
                    .filter(|s| !s.is_empty() && dotted != AGENT);
                match kept {
                    Some(kept) => {
                        out.named.push(format!(
                            "{dotted}: the old machine's {text} is not here; this machine's {kept} stays"
                        ));
                        continue;
                    }
                    None => out.named.push(format!("{dotted}: {text} is not here yet")),
                }
            }
        }
        let group = match path.first().map(String::as_str) {
            Some("spira") | None => path.clone(),
            _ => path[..2.min(path.len())].to_vec(),
        };
        match groups.iter_mut().find(|(g, _)| *g == group) {
            Some((_, keys)) => keys.push((path, value)),
            None => groups.push((group, vec![(path, value)])),
        }
    }
    for (group, keys) in groups {
        let mut next = out.table.clone();
        for (path, value) in &keys {
            set(&mut next, path, value.clone());
        }
        match valid(&next) {
            Ok(()) => {
                out.table = next;
                out.wrote.extend(keys.iter().map(|(p, _)| p.join(".")));
            }
            Err(e) => out.named.push(format!(
                "{}: this release refuses the old machine's value: {e}",
                group.join(".")
            )),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqal4ax)]
    #[test]
    fn answered_stays_the_agent_and_defaults_come_from_the_old_and_a_missing_path_is_named() {
        let dir = testkit::TempDir::new("relocate-merge");
        let root = dir.path().display().to_string();
        let (o, n) = (format!("{root}/o"), format!("{root}/n"));
        let gone = format!("{root}/gone");
        let table = |s: &str| {
            let s = s
                .replace("O/", &format!("{o}/"))
                .replace("N/", &format!("{n}/"))
                .replace("GONE", &gone);
            spira_config::parse_foreign::<toml::Table>(&s).unwrap()
        };
        let new = table(
            "[spira]\ndb = \"N/db\"\nagent = \"N/stand-in\"\nlc_backup_url = \"\"\nlc_store_path = \"N/run/lc.db\"\nmax = \"1\"\n[persona.c]\nmodel = \"shipped\"\n",
        );
        let old = table(
            "[spira]\ndb = \"O/db\"\nagent = \"O/bin/claude\"\nlc_backup_url = \"s3://old/\"\nlc_store_path = \"O/elsewhere/lc.db\"\nwiki = \"O/brain\"\ngh_key = \"GONE\"\nmax = \"4\"\nbad = \"x\"\n[persona.c]\nmodel = \"newest\"\n[repo.a]\npath = \"O/a\"\n",
        );
        let writers: Records = [
            ("spira.db", Writer::Install),
            ("spira.agent", Writer::Install),
        ]
        .into_iter()
        .map(|(k, w)| (k.to_string(), w))
        .collect();
        let homes = Homes { old: &o, new: &n };
        let m = merge(
            &new,
            &writers,
            &old,
            &homes,
            &|p| p == format!("{n}/bin/claude"),
            &|t| match t["spira"].get("bad") {
                Some(_) => Err("unknown key".into()),
                None => Ok(()),
            },
        );
        let at = |p: &str| {
            let path: Vec<String> = p.split('.').map(String::from).collect();
            get(&m.table, &path)
                .and_then(|v| v.as_str())
                .unwrap_or("-")
                .to_string()
        };
        assert_eq!(at("spira.db"), format!("{n}/db"));
        assert_eq!(at("spira.agent"), format!("{n}/bin/claude"));
        assert_eq!(at("spira.lc_backup_url"), "");
        assert_eq!(at("spira.lc_store_path"), format!("{n}/run/lc.db"));
        assert_eq!(at("spira.wiki"), format!("{n}/brain"));
        assert_eq!(at("spira.gh_key"), gone);
        assert_eq!(at("spira.max"), "4");
        assert_eq!(at("persona.c.model"), "newest");
        assert_eq!(at("repo.a.path"), format!("{n}/a"));
        assert_eq!(at("spira.bad"), "-");
        let named = m.named.join("\n");
        for key in [
            "spira.lc_store_path",
            "spira.wiki",
            "spira.gh_key",
            "spira.bad",
        ] {
            assert!(named.contains(key), "{key}: {named}");
        }
        assert!(!named.contains("repo.a.path"), "{named}");
    }
}
