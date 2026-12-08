use std::path::Path;

/// Only a file under a `runes/` directory is a persona brief; `disabled/` personas are
/// never called. DESIGN notes, docs and wiki pages describe bd, they do not instruct a dwarf.
pub fn is_persona_path(path: &Path) -> bool {
    let comps: Vec<_> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    comps.iter().any(|c| c == "runes") && !comps.iter().any(|c| c == "disabled")
}
