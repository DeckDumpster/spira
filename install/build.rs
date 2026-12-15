//! Finds the rule files of `tests/it/rules/` by directory, so adding a rule adds a file and edits none.

use std::fmt::Write;

fn main() {
    let dir =
        std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("tests/it/rules");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok()?.path().file_stem()?.to_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let mut out = String::from("use crate::alert_drill::RuleCase;\n");
    for name in &names {
        let _ = writeln!(
            out,
            "#[path = {:?}]\nmod {name};",
            dir.join(format!("{name}.rs"))
        );
    }
    out.push_str("pub(crate) const ALL: &[RuleCase] = &[\n");
    for name in &names {
        let _ = writeln!(out, "    {name}::CASE,");
    }
    out.push_str("];\n");
    let to = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("rule_cases.rs");
    std::fs::write(to, out).unwrap();
}
