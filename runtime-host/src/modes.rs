//! Which tasks act and which only observe. A task runs in the mode its `task.toml` declares unless
//! `SPIRA_TASK_MODE_OVERRIDES`, a `name=observe|act` list read once at boot, names it. An override
//! naming no declared task is refused by name.

use std::collections::BTreeMap;

use runtime::{Mode, Registration};

pub const KEY: &str = "SPIRA_TASK_MODE_OVERRIDES";

/// One task's declaration as the generated table carries it.
#[derive(Clone, Copy, Debug)]
pub struct Declared {
    pub name: &'static str,
    pub mode: Mode,
    pub wakes: &'static [&'static str],
    pub reads: &'static [&'static str],
    pub effects: &'static [&'static str],
    pub keys: &'static [&'static str],
}

/// Entries are separated by commas or whitespace. The list may be empty.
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

/// Every declared task with the mode it runs in: its declared default, or the override naming it.
pub fn effective(
    declared: &[Declared],
    overrides: &BTreeMap<String, Mode>,
) -> Result<BTreeMap<String, Mode>, String> {
    if let Some(stray) = overrides
        .keys()
        .find(|k| !declared.iter().any(|d| d.name == k.as_str()))
    {
        return Err(format!("{KEY} names {stray}, which no task declares"));
    }
    Ok(declared
        .iter()
        .map(|d| {
            let mode = overrides.get(d.name).copied().unwrap_or(d.mode);
            (d.name.to_string(), mode)
        })
        .collect())
}

/// Every registration with its mode, or the first way the declared tasks and the registered ones
/// disagree.
pub fn apply(
    regs: Vec<Registration>,
    table: &BTreeMap<String, Mode>,
) -> Result<Vec<Registration>, String> {
    if let Some(stray) = table.keys().find(|k| !regs.iter().any(|r| r.name == **k)) {
        return Err(format!(
            "task {stray} is declared but no decider has a row for it"
        ));
    }
    regs.into_iter()
        .map(|r| match table.get(&r.name) {
            Some(m) => Ok(r.with_mode(*m)),
            None => Err(format!(
                "task {} has a row but no task.toml declares it",
                r.name
            )),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn declared(name: &'static str, mode: Mode) -> Declared {
        Declared {
            name,
            mode,
            wakes: &[],
            reads: &[],
            effects: &[],
            keys: &[],
        }
    }

    const DECLARED: &[Declared] = &[
        declared("hel.sweep", Mode::Act),
        declared("asks", Mode::Observe),
    ];

    #[test_id(towwjfw)]
    #[test]
    fn an_empty_override_list_leaves_every_task_in_its_declared_mode() {
        let got = effective(DECLARED, &parse("").unwrap()).unwrap();
        assert_eq!(got["hel.sweep"], Mode::Act);
        assert_eq!(got["asks"], Mode::Observe);
    }

    #[test_id(t6t5gi8)]
    #[test]
    fn an_override_changes_the_task_it_names_and_no_other() {
        let got = effective(DECLARED, &parse("hel.sweep=observe").unwrap()).unwrap();
        assert_eq!(got["hel.sweep"], Mode::Observe);
        assert_eq!(got["asks"], Mode::Observe);
        let got = effective(DECLARED, &parse("asks=act").unwrap()).unwrap();
        assert_eq!((got["hel.sweep"], got["asks"]), (Mode::Act, Mode::Act));
    }

    #[test_id(t944u6h)]
    #[test]
    fn an_override_naming_no_declared_task_is_refused_by_name() {
        let err = effective(DECLARED, &parse("hel.sweeep=observe").unwrap()).unwrap_err();
        assert!(err.contains("hel.sweeep") && err.contains(KEY), "{err}");
    }
}
