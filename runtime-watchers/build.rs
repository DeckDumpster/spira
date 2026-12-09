//! Generates what the group lists of its tasks from the declarations under `tasks/`: a task
//! declared in this group whose directory holds a `task.rs` is a row of the group. The module, its
//! effect classes, its pinned config (`config.rs`) and its host bindings (`host.rs`, `settings.rs`)
//! are found in that directory, so no file of the crate names a task.

use std::fmt::Write;
use std::path::PathBuf;

const GROUP: &str = "runtime_watchers::RuntimeWatchers";

struct Task {
    dir: String,
    module: String,
    path: PathBuf,
    config: bool,
    host: bool,
    settings: bool,
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tasks");
    println!("cargo:rerun-if-changed={}", root.display());
    let declared =
        task_declaration::scan(&root).unwrap_or_else(|e| panic!("task declarations: {e}"));
    let mut tasks: Vec<Task> = declared
        .iter()
        .filter(|d| d.group.as_deref() == Some(GROUP))
        .filter_map(|d| {
            let dir = d.directory()?.to_string();
            let d = root.join(&dir);
            d.join("task.rs").is_file().then(|| Task {
                module: task_declaration::module_ident(&dir),
                path: d.join("task.rs"),
                config: d.join("config.rs").is_file(),
                host: d.join("host.rs").is_file(),
                settings: d.join("settings.rs").is_file(),
                dir,
            })
        })
        .collect();
    tasks.sort_by(|a, b| a.dir.cmp(&b.dir));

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

    let dirs: Vec<String> = tasks.iter().map(|t| format!("{:?}", t.dir)).collect();
    let parts: Vec<String> = tasks
        .iter()
        .map(|t| format!("{}::CLASSES", t.module))
        .collect();
    let count: Vec<String> = parts.iter().map(|p| format!("{p}.len()")).collect();
    writeln!(
        out,
        "/// Each directory under `tasks/` compiled into the group, in table order.\npub const TASK_DIRECTORIES: &[&str] = &[{}];\n/// Each task's own effect classes, in table order.\npub const CLASS_PARTS: &[&[(&str, runtime::pools::EffectClass)]] = &[{}];\nconst CLASS_COUNT: usize = {};\nconst ALL_CLASSES: [(&str, runtime::pools::EffectClass); CLASS_COUNT] = concat_classes(CLASS_PARTS);\n/// The class each of this group's effects runs under, from its tasks' own.\npub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &ALL_CLASSES;\n",
        dirs.join(", "),
        parts.join(", "),
        if count.is_empty() { "0".to_string() } else { count.join(" + ") },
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
