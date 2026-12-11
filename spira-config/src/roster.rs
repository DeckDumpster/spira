//! Turning a persona on: which layer of the config declares the roster, and the command that
//! writes the roster with the persona on it.

/// The persona that judges a request's drafts against the source it names.
pub const SOURCE_CHECK: &str = "source-check";

/// The layer of `spec` (one file, or `base:override` layers) that declares the roster, else the
/// last layer: the file an operator edits.
pub fn declaring_layer(spec: &str) -> Option<String> {
    let layers: Vec<&str> = spec.split(':').filter(|l| !l.is_empty()).collect();
    layers
        .iter()
        .rev()
        .find(|file| {
            std::fs::read_to_string(file)
                .ok()
                .and_then(|text| text.parse::<toml::Table>().ok())
                .and_then(|t| t.get("spira")?.as_table()?.get("runes").cloned())
                .is_some()
        })
        .or(layers.last())
        .map(|file| (*file).to_string())
}

/// The roster `spec` declares and the layer that declares it; `None` when no layer declares one.
pub fn declared(spec: &str) -> Option<(Vec<String>, String)> {
    let file = declaring_layer(spec)?;
    let table: toml::Table = std::fs::read_to_string(&file).ok()?.parse().ok()?;
    let runes = table.get("spira")?.as_table()?.get("runes")?.as_array()?;
    let roster = runes
        .iter()
        .filter_map(|r| r.as_str().map(String::from))
        .collect();
    Some((roster, file))
}

/// The command that sets the roster to `roster` and `rune` in the layer `file`.
pub fn enabling_command(roster: &[String], rune: &str, file: &str) -> String {
    let mut on: Vec<&str> = roster.iter().map(String::as_str).collect();
    if !on.contains(&rune) {
        on.push(rune);
    }
    let list = serde_json::to_string(&on).unwrap_or_default();
    format!("spira-config set spira.runes '{list}' {file}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t90m0yv)]
    #[test]
    fn the_command_names_the_roster_with_the_persona_added_and_the_file() {
        let roster = ["builder".to_string(), "skuld".to_string()];
        assert_eq!(
            enabling_command(&roster, "source-check", "/etc/x.toml"),
            r#"spira-config set spira.runes '["builder","skuld","source-check"]' /etc/x.toml"#
        );
    }

    #[test_id(tl1m9t1)]
    #[test]
    fn the_layer_that_declares_the_roster_is_the_one_named_else_the_last() {
        let dir = testkit::TempDir::new("roster-layer");
        let (base, over) = (dir.join("base.toml"), dir.join("over.toml"));
        std::fs::write(&base, "[spira]\nrunes = [\"a\"]\n").unwrap();
        std::fs::write(&over, "[spira]\nid_prefix = \"sp\"\n").unwrap();
        let spec = format!("{}:{}", base.display(), over.display());
        assert_eq!(declaring_layer(&spec), Some(base.display().to_string()));
        std::fs::write(&base, "[spira]\n").unwrap();
        assert_eq!(declaring_layer(&spec), Some(over.display().to_string()));
    }
}
