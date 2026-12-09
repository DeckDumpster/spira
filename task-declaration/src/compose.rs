//! The Rust a build step writes for the deciders it found: the modules that are their code, and
//! the rows the scheduler composes from their declarations.

use std::fmt::Write;
use std::path::Path;

use crate::{module_ident, Declaration};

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
        writeln!(
            out,
            "#[path = {:?}]\npub mod {};",
            root.join(dir).join("src/lib.rs").display().to_string(),
            module_ident(dir)
        )
        .unwrap();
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
        let cadence = match &d.cadence {
            Some(key) => format!("|s| task_kernel::cycle::cadence(s, {key:?})"),
            None => "|_| 0".to_string(),
        };
        let files: Vec<String> = d
            .files
            .iter()
            .filter_map(|f| f.split_once(':'))
            .map(|(r, p)| format!("({r:?}, {p:?})"))
            .collect();
        let source = match &d.source {
            Some(s) => format!("Some({s:?})"),
            None => "None".to_string(),
        };
        writeln!(
            out,
            "        task_kernel::Task {{\n\
             \x20           name: {name:?},\n\
             \x20           reads: {reads},\n\
             \x20           plane: runtime::Plane::Work,\n\
             \x20           signal: &[],\n\
             \x20           boot: || task_kernel::decide::boot({name:?}),\n\
             \x20           cadence_ms: {cadence},\n\
             \x20           files: |s| task_kernel::decide::files(s, &[{files}], {dirs}),\n\
             \x20           units: |_| vec![],\n\
             \x20           forge: &[],\n\
             \x20           topics: &[],\n\
             \x20           period: None,\n\
             \x20           wake: task_kernel::wake::keep,\n\
             \x20           effects: {effects},\n\
             \x20           runners: &[],\n\
             \x20           keys: &[{keys}],\n\
             \x20           build: |s| task_kernel::decide::registration::<{krate}::{module}::Decide>({name:?}, {keys}, {source}, task_kernel::Settings::task_config(s)),\n\
             \x20       }},",
            name = d.name,
            files = files.join(", "),
            dirs = list(&d.dirs),
            effects = list(&d.effects),
            keys = list(&d.keys),
            module = module_ident(dir),
        )
        .unwrap();
    }
    out.push_str("    ];\n}\n");
    Ok(out)
}
