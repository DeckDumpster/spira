//! The Rust a build step writes for the deciders it found: the modules that are their code, and
//! the rows the scheduler composes from their declarations.

use std::fmt::Write;
use std::path::Path;

use crate::{module_ident, module_line, Declaration};

fn option(item: &Option<String>) -> String {
    match item {
        Some(s) => format!("Some({s:?})"),
        None => "None".to_string(),
    }
}

fn list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("{s:?}")).collect();
    format!("&[{}]", quoted.join(", "))
}

/// One `#[path]` module for each decider, over the `src/lib.rs` of its directory under `root`.
pub fn modules_source(root: &Path, deciders: &[&Declaration]) -> Result<String, String> {
    let mut out = String::new();
    for d in deciders {
        let dir = d
            .directory()
            .ok_or_else(|| format!("{} has no directory", d.name))?;
        out.push_str(&module_line(root, dir, true));
    }
    Ok(out)
}

/// `DeciderRows<S, E>`: the task rows of `deciders`, each composed from its declaration and the
/// `Decide` type its module in `krate` exports.
pub fn rows_source(krate: &str, deciders: &[&Declaration]) -> Result<String, String> {
    let mut out = String::from(
        "pub struct DeciderRows<S, E>(std::marker::PhantomData<(S, E)>);\n\n\
         impl<S: task_kernel::Settings + 'static, E: 'static> DeciderRows<S, E> {\n    \
         pub const TASKS: &'static [task_kernel::Task<S, E>] = &[\n",
    );
    for d in deciders {
        let dir = d
            .directory()
            .ok_or_else(|| format!("{} has no directory", d.name))?;
        let reads = if d.wakes.is_empty() && d.reads.is_empty() {
            "task_kernel::Reads::None".to_string()
        } else {
            format!(
                "task_kernel::Reads::Looks {{ wakes: {}, looks: {} }}",
                list(&d.wakes),
                list(&d.reads)
            )
        };
        let keys = list(&d.keys);
        let module = module_ident(dir);
        let period = match &d.period {
            Some(p) => format!(
                "Some(task_kernel::Period::new(task_kernel::Duty::{}, {:?}, |s| task_kernel::decide::period_ms::<{krate}::{module}::Decide>({keys}, task_kernel::Settings::task_config(s))))",
                p.duty.variant(),
                p.why
            ),
            None => "None".to_string(),
        };
        let periodic = d.period.is_some();
        writeln!(
            out,
            "        task_kernel::Task {{\n\
             \x20           name: {name:?},\n\
             \x20           reads: {reads},\n\
             \x20           plane: runtime::Plane::Work,\n\
             \x20           signal: {signal},\n\
             \x20           boot: || task_kernel::decide::boot_on({name:?}, {stream}, {tick}),\n\
             \x20           cadence_ms: |s| task_kernel::decide::min_gap_ms::<{krate}::{module}::Decide>({keys}, task_kernel::Settings::task_config(s)),\n\
             \x20           files: task_kernel::decide::watched::<{krate}::{module}::Decide, S>,\n\
             \x20           units: task_kernel::decide::units::<{krate}::{module}::Decide, S>,\n\
             \x20           forge: task_kernel::forge_of!({krate}::{module}::Decide),\n\
             \x20           topics: <{krate}::{module}::Decide as task_kernel::decide::Decider>::TOPICS,\n\
             \x20           period: {period},\n\
             \x20           wake: task_kernel::decide::wake_of::<{krate}::{module}::Decide, S>,\n\
             \x20           effects: {effects},\n\
             \x20           runners: &[],\n\
             \x20           keys: &[{keys}],\n\
             \x20           build: |s| task_kernel::decide::registration_on::<{krate}::{module}::Decide>({name:?}, {stream}, {tick}, {periodic}, {keys}, {effects}, task_kernel::Settings::task_config(s)),\n\
             \x20       }},",
            name = d.name,
            effects = list(&d.effects),
            signal = list(&d.signal),
            stream = option(&d.stream),
            tick = option(&d.tick),
        )
        .unwrap();
    }
    out.push_str("    ];\n}\n\n");
    out.push_str("pub const DECIDER_CLASSES: &[(&str, runtime::pools::EffectClass)] = &[\n");
    for d in deciders {
        for (request, pool) in &d.pools {
            writeln!(
                out,
                "    ({request:?}, runtime::pools::EffectClass::{}),",
                pool.variant()
            )
            .unwrap();
        }
    }
    out.push_str("];\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decider(text: &str) -> Declaration {
        let mut d = crate::parse(text).unwrap();
        d.path = std::path::PathBuf::from("deciders/x/task.toml");
        d
    }

    #[test_id(tbrm26h)]
    #[test]
    fn a_deciders_row_carries_the_signal_effects_its_declaration_names_and_none_otherwise() {
        let with = decider(
            "name = \"x\"\nmode = \"act\"\neffects = [\"p.ask\", \"p.read\"]\nsignal = [\"p.ask\"]\n",
        );
        let without = decider("name = \"x\"\nmode = \"act\"\neffects = [\"p.ask\"]\n");
        let rows = |d: &Declaration| rows_source("deciders", &[d]).unwrap();
        assert!(
            rows(&with).contains("signal: &[\"p.ask\"],"),
            "{}",
            rows(&with)
        );
        assert!(rows(&without).contains("signal: &[],"));
    }

    #[test_id(ten8xn8)]
    #[test]
    fn a_deciders_row_carries_its_stream_its_period_with_the_reason_and_the_pools_of_its_requests()
    {
        let mut d = decider("name = \"x\"\nmode = \"act\"\neffects = [\"p.ask\"]\n");
        crate::parse_row(
            &mut d,
            "stream = \"task.x\"\n[period]\nduty = \"poll\"\nwhy = \"nothing to wake on\"\n[pools]\n\"p.ask\" = \"forge\"\n",
        )
        .unwrap();
        let rows = rows_source("deciders", &[&d]).unwrap();
        assert!(
            rows.contains("boot_on(\"x\", Some(\"task.x\"), None)"),
            "{rows}"
        );
        assert!(
            rows.contains("Duty::Poll, \"nothing to wake on\""),
            "{rows}"
        );
        assert!(
            rows.contains("(\"p.ask\", runtime::pools::EffectClass::Forge)"),
            "{rows}"
        );
        let plain = rows_source("deciders", &[&decider("name = \"x\"\nmode = \"act\"\n")]).unwrap();
        assert!(
            plain.contains("period: None,") && plain.contains("boot_on(\"x\", None, None)"),
            "{plain}"
        );
    }
}
