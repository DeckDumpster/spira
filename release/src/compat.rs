//! Compat names (sp-6onps-compat, a P0): `spira/deps.toml`'s `[[compat]]` table is the one
//! declared list of (real binary, old bare-name alias) pairs a release's `bin/` and
//! `spira/` must also carry a symlink under — read here and by
//! `spira/build-tarball.sh` (python3/tomllib, the same technique `conf.sh` already uses
//! for the table's `[[dep]]` sibling), never a second hand-written name list either could
//! drift from the other or from the table itself. The bug this closes: only
//! build-tarball.sh knew the list; `release build` — what `queue land-local` and every
//! real deploy actually takes — never read it, so a release built that way shipped with
//! none of the compat names in `bin/` or `spira/`.

use std::path::Path;

/// Reads `<stage>/spira/deps.toml`'s `[[compat]]` table. Empty (never an error) when the
/// file is absent or does not parse — a release missing compat aliases is a degraded
/// release, not a build that must refuse; `build`'s own required-binaries check already
/// covers the real failure modes.
pub fn read(stage: &Path) -> Vec<(String, String)> {
    let path = stage.join("spira").join("deps.toml");
    let doc = spira_config::deps::load_manifest(&path);
    doc.compat.into_iter().map(|c| (c.name, c.alias)).collect()
}

/// Symlinks `bin/<alias> -> <name>` and `spira/<alias> -> ../bin/<name>` for every compat
/// entry; a missing target binary is an error. Returns the aliases created, for the caller to
/// fold into its own manifest/log.
pub fn link(stage: &Path, bin_dir: &Path) -> Result<Vec<String>, String> {
    let spira_dir = stage.join("spira");
    let mut made = Vec::new();
    for (name, alias) in read(stage) {
        if !bin_dir.join(&name).is_file() {
            return Err(format!("compat alias {alias}: bin/{name} is not built"));
        }
        let bin_alias = bin_dir.join(&alias);
        if !bin_alias.exists() {
            std::os::unix::fs::symlink(&name, &bin_alias)
                .map_err(|e| format!("cannot symlink bin/{alias} -> {name}: {e}"))?;
        }
        let spira_alias = spira_dir.join(&alias);
        if spira_dir.is_dir() && !spira_alias.exists() {
            std::os::unix::fs::symlink(format!("../bin/{name}"), &spira_alias)
                .map_err(|e| format!("cannot symlink spira/{alias} -> ../bin/{name}: {e}"))?;
        }
        made.push(alias);
    }
    Ok(made)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn stage_with_deps_toml(text: &str) -> testkit::TempDir {
        let d = testkit::TempDir::new("compat");
        fs::create_dir_all(d.join("spira")).unwrap();
        fs::write(d.join("spira").join("deps.toml"), text).unwrap();
        d
    }

    #[test_id(t7u7wj5)]
    #[test]
    fn read_parses_every_compat_entry() {
        let d = stage_with_deps_toml(
            "[[compat]]\nname = \"world\"\nalias = \"world.sh\"\n\n[[compat]]\nname = \"ctrl\"\nalias = \"ctrl.sh\"\n",
        );
        let v = read(&d);
        assert_eq!(
            v,
            vec![
                ("world".to_string(), "world.sh".to_string()),
                ("ctrl".to_string(), "ctrl.sh".to_string())
            ]
        );
    }

    #[test_id(t0wpaz1)]
    #[test]
    fn read_is_empty_when_deps_toml_is_missing() {
        let d = testkit::TempDir::new("compat-missing");
        assert!(read(&d).is_empty());
    }

    #[test_id(t5y76ul)]
    #[test]
    fn read_is_empty_when_the_table_is_absent() {
        let d = stage_with_deps_toml("[[dep]]\nname = \"bd\"\n");
        assert!(read(&d).is_empty());
    }

    #[test_id(tdmub0v)]
    #[test]
    fn link_refuses_a_compat_entry_whose_binary_is_missing() {
        let d = stage_with_deps_toml("[[compat]]\nname = \"mail\"\nalias = \"mail.sh\"\n");
        let bin = d.join("bin");
        fs::create_dir_all(&bin).unwrap();
        assert!(link(&d, &bin).unwrap_err().contains("mail.sh"));
    }
}
