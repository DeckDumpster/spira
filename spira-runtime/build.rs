//! Generates the scheduler's task table from the `task.toml` files under the workspace: the
//! declared tasks, and the groups and effect classes of the rows they name. No task and no crate
//! is listed here.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("..");
    for entry in std::fs::read_dir(&root).expect("the workspace root") {
        let entry = entry.expect("a workspace entry");
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.path().is_dir() && task_declaration::is_scanned(&name) {
            println!("cargo:rerun-if-changed={}", entry.path().display());
        }
    }
    let declared =
        task_declaration::scan(&root).unwrap_or_else(|e| panic!("task declarations: {e}"));
    let deciders: Vec<&task_declaration::Declaration> =
        declared.iter().filter(|d| d.is_decider()).collect();
    for d in &deciders {
        if !d.path.starts_with(task_declaration::DECIDERS_DIR) || d.directory().is_none() {
            panic!(
                "{}: a task that names no group is a decider and lives in a directory under {}/",
                d.path.display(),
                task_declaration::DECIDERS_DIR
            );
        }
    }

    let mut out = String::new();
    out.push_str("pub static DECLARED: &[runtime_host::modes::Declared] = &[\n");
    for d in &declared {
        let list = |v: &[String]| {
            let items: Vec<String> = v.iter().map(|s| format!("{s:?}")).collect();
            format!("&[{}]", items.join(", "))
        };
        writeln!(
            out,
            "    runtime_host::modes::Declared {{ name: {:?}, mode: runtime::Mode::{}, wakes: {}, reads: {}, effects: {}, keys: {} }},",
            d.name,
            match d.mode {
                task_declaration::Mode::Observe => "Observe",
                task_declaration::Mode::Act => "Act",
            },
            list(&d.wakes),
            list(&d.reads),
            list(&d.effects),
            list(&d.keys),
        )
        .unwrap();
    }
    out.push_str("];\n\n");

    let groups: BTreeSet<&str> = declared.iter().filter_map(|d| d.group_type()).collect();
    let rows: BTreeSet<(&str, &str, &str)> = declared
        .iter()
        .filter_map(|d| d.row_parts().map(|(c, m)| (c, m, d.name.as_str())))
        .collect();
    out.push_str("pub static GROUPS: &[&[Task]] = &[\n");
    for g in &groups {
        writeln!(out, "    {g}::<Settings, Effects>::TASKS,").unwrap();
    }
    for (c, m, _) in &rows {
        writeln!(out, "    &[{c}::{m}::Row::<Settings, Effects>::TASK],").unwrap();
    }
    out.push_str("    DeciderRows::<Settings, Effects>::TASKS,\n");
    out.push_str(
        "];\n\npub static GROUP_CLASSES: &[&[(&str, runtime::pools::EffectClass)]] = &[\n",
    );
    let crates: BTreeSet<&str> = groups
        .iter()
        .map(|g| g.split("::").next().unwrap())
        .collect();
    for c in crates {
        writeln!(out, "    {c}::CLASSES,").unwrap();
    }
    out.push_str("    DECIDER_CLASSES,\n");
    for (c, m, _) in &rows {
        writeln!(out, "    {c}::{m}::CLASSES,").unwrap();
    }
    out.push_str("];\n\npub static ROW_CRATES: &[(&str, &str)] = &[\n");
    for (c, _, name) in &rows {
        writeln!(out, "    ({name:?}, {c:?}),").unwrap();
    }
    out.push_str("];\n");

    out.push_str(
        &task_declaration::rows_source("deciders", &deciders).unwrap_or_else(|e| panic!("{e}")),
    );

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out_dir.join("declared.rs"), out).expect("the generated table");

    let fixtures = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("tests/.fixtures/deciders");
    println!("cargo:rerun-if-changed={}", fixtures.display());
    let fixed =
        task_declaration::scan(&fixtures).unwrap_or_else(|e| panic!("fixture deciders: {e}"));
    let fixed: Vec<&task_declaration::Declaration> = fixed.iter().collect();
    let mut fixture =
        task_declaration::modules_source(&fixtures, &fixed).unwrap_or_else(|e| panic!("{e}"));
    fixture
        .push_str(&task_declaration::rows_source("self", &fixed).unwrap_or_else(|e| panic!("{e}")));
    std::fs::write(out_dir.join("fixture_deciders.rs"), fixture)
        .expect("the generated fixture rows");
    task_hosts(&root, &declared);
}

/// The host bindings a declared task keeps beside its row (`host.rs` over `Effects`,
/// `settings.rs` over `Settings`), compiled as modules of `hosts` so no file of this crate names a
/// task.
fn task_hosts(root: &std::path::Path, declared: &[task_declaration::Declaration]) {
    let mut out = String::new();
    for d in declared {
        let Some(dir) = d.path.parent() else { continue };
        for file in ["host", "settings"] {
            let path = root.join(dir).join(format!("{file}.rs"));
            if path.is_file() {
                let krate = dir
                    .components()
                    .next()
                    .unwrap()
                    .as_os_str()
                    .to_string_lossy();
                let name = task_declaration::module_ident(&format!(
                    "{krate}_{}_{file}",
                    d.directory().unwrap()
                ));
                let path = std::fs::canonicalize(&path).expect("a task file");
                writeln!(
                    out,
                    "#[path = {:?}]\nmod {name};",
                    path.display().to_string()
                )
                .unwrap();
            }
        }
    }
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("task_hosts.rs");
    std::fs::write(dest, out).expect("the generated host bindings");
}
