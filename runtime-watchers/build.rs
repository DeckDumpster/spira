//! Generates what the group lists of its tasks from the directories under `tasks/`: a directory
//! holding a `task.rs` is a row of the group. The module, its effect classes, its pinned config
//! (`config.rs`) and its host bindings (`host.rs`, `settings.rs`) are found there, so no file of
//! the crate names a task.

use std::fmt::Write;
use std::path::PathBuf;

struct Task {
    module: String,
    path: PathBuf,
    config: bool,
    host: bool,
    settings: bool,
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tasks");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut dirs: Vec<_> = std::fs::read_dir(&root)
        .expect("the tasks directory")
        .map(|e| e.expect("a task directory").path())
        .filter(|p| p.join("task.rs").is_file())
        .collect();
    dirs.sort();
    let tasks: Vec<Task> = dirs
        .iter()
        .map(|d| Task {
            module: d
                .file_name()
                .unwrap()
                .to_string_lossy()
                .replace(['.', '-'], "_"),
            path: d.join("task.rs"),
            config: d.join("config.rs").is_file(),
            host: d.join("host.rs").is_file(),
            settings: d.join("settings.rs").is_file(),
        })
        .collect();

    let mut out = String::new();
    for t in &tasks {
        writeln!(
            out,
            "#[path = {:?}]\npub mod {};",
            t.path.display().to_string(),
            t.module
        )
        .unwrap();
    }

    let bound = |pick: fn(&Task) -> bool, base: &str, name: &str, binding: &str| {
        let mut bounds = vec![base.to_string()];
        bounds.extend(
            tasks
                .iter()
                .filter(|t| pick(t))
                .map(|t| format!("{}::{binding}", t.module)),
        );
        let bounds = bounds.join(" + ");
        format!("pub trait {name}: {bounds} {{}}\nimpl<T: {bounds}> {name} for T {{}}\n")
    };
    out.push_str(&bound(|t| t.host, "Host", "Hosts", "HostBinding"));
    out.push_str(&bound(
        |t| t.settings,
        "Config",
        "Configs",
        "SettingsBinding",
    ));

    out.push_str("\n#[derive(Clone, Debug, PartialEq)]\npub struct TaskConfigs {\n");
    for t in tasks.iter().filter(|t| t.config) {
        writeln!(out, "    pub {m}: {m}::config::Pinned,", m = t.module).unwrap();
    }
    out.push_str("}\n\nimpl TaskConfigs {\n    pub fn read(r: &config::Read) -> Result<TaskConfigs, String> {\n        Ok(TaskConfigs {\n");
    for t in tasks.iter().filter(|t| t.config) {
        writeln!(out, "            {m}: {m}::config::read(r)?,", m = t.module).unwrap();
    }
    out.push_str("        })\n    }\n}\n\n");

    let len: Vec<String> = tasks
        .iter()
        .map(|t| format!("{}::CLASSES.len()", t.module))
        .collect();
    let parts: Vec<String> = tasks
        .iter()
        .map(|t| format!("{}::CLASSES", t.module))
        .collect();
    writeln!(
        out,
        "const CLASS_COUNT: usize = {};\nconst ALL_CLASSES: [(&str, runtime::pools::EffectClass); CLASS_COUNT] = concat_classes(&[{}]);\n/// The class each of this group's effects runs under, from its tasks' own.\npub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &ALL_CLASSES;\n",
        if len.is_empty() { "0".to_string() } else { len.join(" + ") },
        parts.join(", ")
    )
    .unwrap();

    out.push_str("impl<S: Configs, E: Hosts> RuntimeWatchers<S, E> {\n    pub const TASKS: &'static [task_kernel::Task<S, E>] = &[\n        rows::HeartbeatRow::<S, E>::TASK,\n");
    for t in &tasks {
        writeln!(out, "        {}::TaskRow::<S, E>::TASK,", t.module).unwrap();
    }
    out.push_str("    ];\n}\n");

    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("tasks.rs");
    std::fs::write(dest, out).expect("the generated task list");
}
