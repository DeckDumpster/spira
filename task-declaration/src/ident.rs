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
