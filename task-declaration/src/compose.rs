//! The Rust a build step writes for the deciders it found: the modules that are their code, and
//! the rows the scheduler composes from their declarations.

use std::fmt::Write;
use std::path::Path;

use crate::{module_ident, module_line, Declaration};

fn list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| format!("{s:?}")).collect();
    format!("&[{}]", quoted.join(", "))
}

/// `runtime::ForgeKind` variants for the snake-case kinds `kinds` names; a kind that is none
/// fails the build that compiles them.
fn forge_kinds(kinds: &[String]) -> String {
    let variants: Vec<String> = kinds
        .iter()
        .map(|k| {
            let camel: String = k
                .split('_')
                .map(|w| {
                    let mut c = w.chars();
                    c.next()
                        .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                        .unwrap_or_default()
                })
                .collect();
            format!("runtime::ForgeKind::{camel}")
        })
        .collect();
    format!("&[{}]", variants.join(", "))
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
        writeln!(
            out,
            "        task_kernel::Task {{\n\
             \x20           name: {name:?},\n\
             \x20           reads: {reads},\n\
             \x20           plane: runtime::Plane::Work,\n\
             \x20           signal: &[],\n\
             \x20           boot: || task_kernel::decide::boot({name:?}),\n\
             \x20           cadence_ms: |s| task_kernel::decide::min_gap_ms::<{krate}::{module}::Decide>({name:?}, {keys}, task_kernel::Settings::task_config(s)),\n\
             \x20           files: task_kernel::decide::watched::<{krate}::{module}::Decide, S>,\n\
             \x20           units: |_| vec![],\n\
             \x20           forge: {forge},\n\
             \x20           topics: &[],\n\
             \x20           period: None,\n\
             \x20           wake: task_kernel::wake::keep,\n\
             \x20           effects: {effects},\n\
             \x20           runners: &[],\n\
             \x20           keys: &[{keys}],\n\
             \x20           build: |s| task_kernel::decide::registration::<{krate}::{module}::Decide>({name:?}, {keys}, {effects}, task_kernel::Settings::task_config(s)),\n\
             \x20       }},",
            name = d.name,
            effects = list(&d.effects),
            forge = forge_kinds(&d.forge),
            keys = list(&d.keys),
            module = module_ident(dir),
        )
        .unwrap();
    }
    out.push_str("    ];\n}\n");
    Ok(out)
}
