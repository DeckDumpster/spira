//! What a test that runs the real cargo over a throwaway workspace needs from outside it.

use std::path::Path;
use std::process::Command;

fn write(dir: &Path, path: &str, text: &str) {
    let at = dir.join(path);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, text).unwrap();
}

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let o = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(o.status.success(), "{program} {args:?}: {o:?}");
    String::from_utf8(o.stdout).unwrap()
}

/// Publishes the registry package `name` 0.1.0 under `root` and points `cargo_home` at that
/// registry. A cargo over it unpacks the package under `cargo_home`'s `registry/src/`, as it does
/// one from crates.io.
pub fn registry_package(root: &Path, cargo_home: &Path, name: &str) {
    assert!(name.len() >= 4, "the index path below is a long name's");
    let package = format!("{name}-0.1.0");
    let source = root.join("source");
    let file = |path: &str, text: &str| write(&source, &format!("{package}/{path}"), text);
    file(
        "Cargo.toml",
        &format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nextra = []\n"),
    );
    file(
        "build.rs",
        "fn main() {\n    let out = std::env::var(\"OUT_DIR\").unwrap();\n    std::fs::write(format!(\"{out}/generated.rs\"), \"pub fn generated() {}\\n\").unwrap();\n    println!(\"cargo:rerun-if-changed=build.rs\");\n}\n",
    );
    file(
        "src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
    );
    let registry = root.join("registry");
    std::fs::create_dir_all(&registry).unwrap();
    let archive = registry.join(format!("{package}.crate"));
    run(
        &source,
        "tar",
        &["-czf", archive.to_str().unwrap(), &package],
    );
    let sum = run(&registry, "sha256sum", &[archive.to_str().unwrap()]);
    let sum = sum.split_whitespace().next().unwrap();
    write(
        &registry,
        &format!("index/{}/{}/{name}", &name[..2], &name[2..4]),
        &format!("{{\"name\":\"{name}\",\"vers\":\"0.1.0\",\"deps\":[],\"cksum\":\"{sum}\",\"features\":{{\"extra\":[]}},\"yanked\":false}}\n"),
    );
    write(
        cargo_home,
        "config.toml",
        &format!("[source.crates-io]\nreplace-with = \"fixture\"\n[source.fixture]\nlocal-registry = {registry:?}\n"),
    );
}

/// `<workspace>/unify` as a copy of the harness's own `unify/`, its `[dependencies]` replaced by
/// the lines `dependencies` and its `[build-dependencies]` dropped. Read from the crate under
/// test's sibling, so it is the shape that ships.
pub fn unifier(workspace: &Path, dependencies: &str) {
    let shipped = crate::manifest_dir().join("../unify");
    let to = workspace.join("unify");
    run(
        &crate::manifest_dir(),
        "cp",
        &["-R", shipped.to_str().unwrap(), to.to_str().unwrap()],
    );
    let mut manifest: toml::Table = std::fs::read_to_string(shipped.join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    manifest["package"]
        .as_table_mut()
        .unwrap()
        .remove("license");
    manifest.remove("build-dependencies");
    manifest.insert(
        "dependencies".into(),
        dependencies.parse::<toml::Table>().unwrap().into(),
    );
    std::fs::write(to.join("Cargo.toml"), manifest.to_string()).unwrap();
}
