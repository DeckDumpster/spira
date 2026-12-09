//! Which tasks act and which only observe: `SPIRA_TASK_MODES`, a `name=observe|act` list read
//! once at boot. Every registered task must be named and every name must be registered; there
//! is no default mode (law-a-config-value-has-no-fallback).

use std::collections::BTreeMap;

use runtime::{Mode, Registration};

pub const KEY: &str = "SPIRA_TASK_MODES";

/// Entries are separated by commas or whitespace.
pub fn parse(value: &str) -> Result<BTreeMap<String, Mode>, String> {
    let mut table = BTreeMap::new();
    for entry in value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|e| !e.is_empty())
    {
        let (name, mode) = entry
            .split_once('=')
            .ok_or_else(|| format!("{KEY}: {entry:?} is not name=observe|act"))?;
        let mode = match mode {
            "observe" => Mode::Observe,
            "act" => Mode::Act,
            _ => {
                return Err(format!(
                    "{KEY}: {entry:?} names mode {mode:?}; the modes are observe and act"
                ))
            }
        };
        if name.is_empty() {
            return Err(format!("{KEY}: {entry:?} names no task"));
        }
        if table.insert(name.to_string(), mode).is_some() {
            return Err(format!("{KEY}: {name} is named twice"));
        }
    }
    Ok(table)
}

/// Every registration with its configured mode, or the first way the table disagrees with them.
pub fn apply(
    regs: Vec<Registration>,
    table: &BTreeMap<String, Mode>,
) -> Result<Vec<Registration>, String> {
    if let Some(stray) = table.keys().find(|k| !regs.iter().any(|r| r.name == **k)) {
        return Err(format!("{KEY} names {stray}, which no task registers"));
    }
    regs.into_iter()
        .map(|r| match table.get(&r.name) {
            Some(m) => Ok(r.with_mode(*m)),
            None => Err(format!(
                "{KEY} gives no mode for task {}; every task needs one",
                r.name
            )),
        })
        .collect()
}


#[cfg(test)]
mod tests {
    use crate::fixture::lookup;
    use crate::Settings;

    fn shipped_default() -> String {
        let home = spira_config::resolve::locate_home_for_process().expect("this tree's home");
        let text = std::fs::read_to_string(home.join("conf.d").join(crate::modes::KEY))
            .expect("the shipped key");
        let (_, after) = text.split_once(":=\n").expect("the shipped default opens");
        let (table, _) = after.split_once("\n}\"").expect("the shipped default closes");
        table.to_string()
    }

    #[test_id(tfb9h6k)]
    #[test]
    fn the_composed_groups_register_exactly_the_tasks_the_shipped_modes_table_names() {
        let shipped = shipped_default();
        let base = lookup("7");
        let settings = Settings::from_lookup(&|k| {
            if k == crate::modes::KEY {
                Ok(shipped.clone())
            } else {
                base(k)
            }
        })
        .expect("the shipped table names every task the groups register and no other");
        let mut registered: Vec<String> = crate::registrations(&settings)
            .into_iter()
            .map(|r| r.name)
            .collect();
        registered.sort();
        let named: Vec<String> = crate::modes::parse(&shipped)
            .expect("the shipped table parses")
            .into_keys()
            .collect();
        assert_eq!(registered, named);
    }
}
