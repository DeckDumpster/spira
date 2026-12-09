/// The name of the module a decider's directory is: its characters that are not a letter or a
/// digit become `_`, and a leading digit gets a `_` before it.
pub fn module_ident(directory: &str) -> String {
    let mut ident: String = directory
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if ident.starts_with(|c: char| c.is_ascii_digit()) {
        ident.insert(0, '_');
    }
    ident
}

/// The `#[path]` module declaration for the decider directory `dir` under `root`, whose code is
/// its `src/lib.rs`; `public` makes the module `pub`.
pub fn module_line(root: &std::path::Path, dir: &str, public: bool) -> String {
    format!(
        "#[path = {:?}]\n{}mod {};\n",
        root.join(dir).join("src/lib.rs").display().to_string(),
        if public { "pub " } else { "" },
        module_ident(dir)
    )
}
