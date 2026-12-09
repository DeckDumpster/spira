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

    let groups: BTreeSet<&str> = declared.iter().filter_map(|d| d.group.as_deref()).collect();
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
    for (c, m, _) in &rows {
        writeln!(out, "    {c}::{m}::CLASSES,").unwrap();
    }
    out.push_str("];\n\npub static ROW_CRATES: &[(&str, &str)] = &[\n");
    for (c, _, name) in &rows {
        writeln!(out, "    ({name:?}, {c:?}),").unwrap();
    }
    out.push_str("];\n");

    println!("cargo:rerun-if-changed=src/hosts");
    let mut bindings = String::new();
    for (c, m, _) in &rows {
        let group = c.strip_prefix("tasks_").unwrap_or(c);
        let file = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("src/hosts")
            .join(group)
            .join(format!("{m}.rs"));
        if file.is_file() {
            writeln!(bindings, "#[path = {file:?}]\nmod {c}_{m};").unwrap();
        }
    }
    let hosts = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("host_bindings.rs");
    std::fs::write(hosts, bindings).expect("the host bindings");

    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("declared.rs");
    std::fs::write(dest, out).expect("the generated table");
}
