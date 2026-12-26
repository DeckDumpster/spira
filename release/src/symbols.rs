//! What a release binary's bytes say, read without running it: its symbol table (`release
//! verify` refuses one built with function names stripped, DESIGN.md "verify") and its GNU
//! version needs (`release smoke`).

use std::path::Path;

pub const REQUIRED: &[(&str, &[&str])] = &[("bin/spira-lc", &["spira_lc::", "sqlite3_step"])];

const KEEP: &str = "[profile.release] must keep function names (strip = \"debuginfo\")";
const SHT_SYMTAB: u32 = 2;
const SHT_GNU_VERNEED: u32 = 0x6fff_fffe;

fn u16_at(b: &[u8], o: usize) -> Result<u16, String> {
    let s = b
        .get(o..o.checked_add(2).ok_or("offset overflow")?)
        .ok_or("truncated ELF")?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}
fn u32_at(b: &[u8], o: usize) -> Result<u32, String> {
    let s = b
        .get(o..o.checked_add(4).ok_or("offset overflow")?)
        .ok_or("truncated ELF")?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn u64_at(b: &[u8], o: usize) -> Result<u64, String> {
    let s = b
        .get(o..o.checked_add(8).ok_or("offset overflow")?)
        .ok_or("truncated ELF")?;
    Ok(u64::from_le_bytes(s.try_into().unwrap()))
}
fn usize_at(b: &[u8], o: usize) -> Result<usize, String> {
    usize::try_from(u64_at(b, o)?).map_err(|_| "offset overflow".to_string())
}
fn slice(b: &[u8], off: usize, len: usize) -> Result<&[u8], String> {
    b.get(off..off.checked_add(len).ok_or("offset overflow")?)
        .ok_or_else(|| "truncated ELF".to_string())
}

/// The section headers of an ELF64 little-endian image, 64 bytes of each.
fn section_headers(elf: &[u8]) -> Result<Vec<&[u8]>, String> {
    if elf.len() < 64 || &elf[..4] != b"\x7fELF" {
        return Err("not an ELF file".into());
    }
    if elf[4] != 2 || elf[5] != 1 {
        return Err("not ELF64 little-endian".into());
    }
    let shoff = usize_at(elf, 0x28)?;
    let shentsize = u16_at(elf, 0x3a)? as usize;
    let shnum = u16_at(elf, 0x3c)? as usize;
    if shentsize < 64 {
        return Err("section header entries too small".into());
    }
    (0..shnum)
        .map(|i| {
            slice(
                elf,
                shoff
                    .checked_add(i.checked_mul(shentsize).ok_or("offset overflow")?)
                    .ok_or("offset overflow")?,
                64,
            )
        })
        .collect()
}

/// The bytes of the section a header's `sh_link` names.
fn linked<'a>(elf: &'a [u8], sections: &[&[u8]], h: &[u8]) -> Result<&'a [u8], String> {
    let sth = sections
        .get(u32_at(h, 40)? as usize)
        .ok_or("a section names a missing string table")?;
    slice(elf, usize_at(sth, 24)?, usize_at(sth, 32)?)
}

fn name_at(strtab: &[u8], n: usize) -> Result<String, String> {
    let rest = strtab.get(n..).ok_or("name outside its string table")?;
    let end = rest
        .iter()
        .position(|&c| c == 0)
        .ok_or("unterminated name")?;
    Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// Every version name the image's GNU version-needs table asks of its libraries, weak or
/// strong. An image with no table needs none; one with no section headers cannot be told.
pub fn version_needs(elf: &[u8]) -> Result<Vec<String>, String> {
    let sections = section_headers(elf)?;
    if sections.is_empty() {
        return Err("no section headers, so its version needs cannot be read".into());
    }
    let mut names = Vec::new();
    for h in &sections {
        if u32_at(h, 4)? != SHT_GNU_VERNEED {
            continue;
        }
        let table = slice(elf, usize_at(h, 24)?, usize_at(h, 32)?)?;
        let strtab = linked(elf, &sections, h)?;
        let mut need = 0usize;
        for _ in 0..u32_at(h, 44)? {
            let mut aux = need
                .checked_add(u32_at(table, need + 8)? as usize)
                .ok_or("offset overflow")?;
            for _ in 0..u16_at(table, need + 2)? {
                names.push(name_at(strtab, u32_at(table, aux + 8)? as usize)?);
                aux = aux
                    .checked_add(u32_at(table, aux + 12)? as usize)
                    .ok_or("offset overflow")?;
            }
            need = need
                .checked_add(u32_at(table, need + 12)? as usize)
                .ok_or("offset overflow")?;
        }
    }
    Ok(names)
}

/// The names in a program's symbol table: every `.symtab` (never `.dynsym`) of an ELF64
/// little-endian image, or the one table of a 64-bit Mach-O image, whose names lose the
/// underscore its linker puts before each.
pub fn symtab_names(image: &[u8]) -> Result<Vec<String>, String> {
    if image.starts_with(&MACHO_64) {
        macho_names(image)
    } else {
        elf_names(image)
    }
}

const MACHO_64: [u8; 4] = 0xfeed_facf_u32.to_le_bytes();

fn macho_names(image: &[u8]) -> Result<Vec<String>, String> {
    const HEADER: usize = 32;
    const LC_SYMTAB: u32 = 2;
    const ENTRY: usize = 16;
    let field = |o: usize| u32_at(image, o).map(|v| v as usize);
    let mut names = Vec::new();
    let mut at = HEADER;
    for _ in 0..u32_at(image, 16)? {
        if u32_at(image, at)? == LC_SYMTAB {
            let (table, count) = (field(at + 8)?, field(at + 12)?);
            let strings = slice(image, field(at + 16)?, field(at + 20)?)?;
            let table = slice(image, table, count * ENTRY)?;
            for entry in table.as_chunks::<ENTRY>().0 {
                let name = name_at(strings, u32_at(entry, 0)? as usize)?;
                names.push(name.strip_prefix('_').unwrap_or(&name).to_string());
            }
        }
        at = at
            .checked_add(field(at + 4)?.max(8))
            .ok_or("offset overflow")?;
    }
    Ok(names)
}

fn elf_names(elf: &[u8]) -> Result<Vec<String>, String> {
    let sections = section_headers(elf)?;
    let mut names = Vec::new();
    for h in &sections {
        if u32_at(h, 4)? != SHT_SYMTAB {
            continue;
        }
        let (off, size, entsize) = (usize_at(h, 24)?, usize_at(h, 32)?, usize_at(h, 56)?);
        let strtab = linked(elf, &sections, h)?;
        let entsize = if entsize == 0 { 24 } else { entsize };
        let table = slice(elf, off, size)?;
        for ent in table.chunks_exact(entsize) {
            names.push(name_at(strtab, u32_at(ent, 0)? as usize)?);
        }
    }
    Ok(names)
}

/// A trailing `::` asks for any symbol whose demangled path lies under that crate (a release
/// inlines `spira_lc::main` itself, leaving its closures); otherwise the exact raw or demangled name.
fn has_symbol(names: &[String], want: &str) -> bool {
    names.iter().any(|n| {
        if n == want {
            return true;
        }
        let Ok(d) = rustc_demangle::try_demangle(n) else {
            return false;
        };
        let path = format!("{d:#}");
        if want.ends_with("::") {
            path.starts_with(want) || path.starts_with(&format!("<{want}"))
        } else {
            path == want
        }
    })
}

pub fn problems(rel: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for (bin, want) in REQUIRED {
        let bytes = match std::fs::read(rel.join(bin)) {
            Ok(b) => b,
            Err(e) => {
                out.push(format!("{bin}: cannot read: {e}"));
                continue;
            }
        };
        problems_in(bin, &bytes, want, &mut out);
    }
    out
}

fn problems_in(bin: &str, bytes: &[u8], want: &[&str], out: &mut Vec<String>) {
    let names = match symtab_names(bytes) {
        Ok(n) => n,
        Err(e) => {
            out.push(format!("{bin}: {e}"));
            return;
        }
    };
    if names.is_empty() {
        out.push(format!("{bin} carries no symbol table (stripped); {KEEP}"));
        return;
    }
    for w in want {
        if !has_symbol(&names, w) {
            out.push(format!("{bin}: no symbol {w} in its symbol table; {KEEP}"));
        }
    }
}

/// ELF images standing in for a release's `spira-lc`, for tests of `verify`.
#[cfg(any(test, feature = "integration"))]
pub mod fixture {
    use super::SHT_SYMTAB;

    // Names as they occur in a release `spira-lc` (v0 mangling; `main` itself is inlined).
    pub const MAIN: &str = "_RNCNvCsiVYX3EDehpB_8spira_lc4mains0_0B3_";

    /// A minimal ELF64 LE image: a `.symtab` (or `.dynsym` when `dynamic`) plus its string table.
    pub fn elf_image(symbols: &[&str], dynamic: bool) -> Vec<u8> {
        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 24];
        for s in symbols {
            let off = strtab.len() as u32;
            strtab.extend_from_slice(s.as_bytes());
            strtab.push(0);
            let mut e = vec![0u8; 24];
            e[..4].copy_from_slice(&off.to_le_bytes());
            symtab.extend(e);
        }
        let symoff = 64u64;
        let stroff = symoff + symtab.len() as u64;
        let shoff = stroff + strtab.len() as u64;
        let mut b = vec![0u8; 64];
        b[..4].copy_from_slice(b"\x7fELF");
        b[4] = 2;
        b[5] = 1;
        b[0x28..0x30].copy_from_slice(&shoff.to_le_bytes());
        b[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        b[0x3c..0x3e].copy_from_slice(&3u16.to_le_bytes());
        b.extend(&symtab);
        b.extend(&strtab);
        let sec = |ty: u32, off: u64, size: u64, link: u32, ent: u64| {
            let mut h = vec![0u8; 64];
            h[4..8].copy_from_slice(&ty.to_le_bytes());
            h[24..32].copy_from_slice(&off.to_le_bytes());
            h[32..40].copy_from_slice(&size.to_le_bytes());
            h[40..44].copy_from_slice(&link.to_le_bytes());
            h[56..64].copy_from_slice(&ent.to_le_bytes());
            h
        };
        b.extend(sec(0, 0, 0, 0, 0));
        b.extend(sec(
            if dynamic { 11 } else { SHT_SYMTAB },
            symoff,
            symtab.len() as u64,
            2,
            24,
        ));
        b.extend(sec(3, stroff, strtab.len() as u64, 0, 0));
        b
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) use super::fixture::{elf_image, MAIN};

    fn run(img: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        problems_in("bin/spira-lc", img, REQUIRED[0].1, &mut out);
        out
    }

    #[test_id(t3qs4um)]
    #[test]
    fn a_symtab_with_both_names_reads_back_and_a_main_closure_is_under_the_crate() {
        let names = symtab_names(&elf_image(&[MAIN, "sqlite3_step"], false)).unwrap();
        assert!(
            names.contains(&MAIN.to_string()) && names.contains(&"sqlite3_step".to_string()),
            "{names:?}"
        );
        assert!(has_symbol(&[MAIN.to_string()], "spira_lc::"));
        assert!(!has_symbol(&["sqlite3_step".to_string()], "spira_lc::"));
        assert!(!has_symbol(
            &["_RNvCs1_5other4main".to_string()],
            "spira_lc::"
        ));
        assert_eq!(
            run(&elf_image(&[MAIN, "sqlite3_step"], false)),
            Vec::<String>::new()
        );
    }

    #[test_id(t3bxb1w)]
    #[test]
    fn this_test_programs_own_image_names_its_functions_and_a_cut_one_is_refused() {
        let own = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        assert!(has_symbol(&symtab_names(&own).unwrap(), "release::"));
        for end in [16, 40, own.len() / 2] {
            assert!(symtab_names(&own[..end]).is_err(), "cut at {end}");
        }
    }

    #[test_id(tr60zbl)]
    #[test]
    fn an_image_with_only_a_dynsym_is_reported_as_carrying_no_symbol_table() {
        let p = run(&elf_image(&["sqlite3_step"], true));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(
            p[0].contains("bin/spira-lc") && p[0].contains("no symbol table"),
            "{p:?}"
        );
    }

    #[test_id(tloewxz)]
    #[test]
    fn a_symtab_lacking_sqlite3_step_names_the_binary_and_the_missing_symbol() {
        let p = run(&elf_image(&[MAIN], false));
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(
            p[0].contains("bin/spira-lc") && p[0].contains("sqlite3_step"),
            "{p:?}"
        );
    }

    #[test_id(twzg6w1)]
    #[test]
    fn truncated_bytes_and_non_elf64_le_headers_are_errors_not_panics() {
        let good = elf_image(&[MAIN], false);
        for n in [0, 10, 63, 70, good.len() - 1] {
            let _ = symtab_names(&good[..n]);
        }
        assert!(symtab_names(&good[..63]).is_err());
        assert!(symtab_names(&good[..good.len() - 100]).is_err());
        let mut b32 = good.clone();
        b32[4] = 1;
        assert!(symtab_names(&b32).is_err());
        let mut be = good;
        be[5] = 2;
        assert!(symtab_names(&be).is_err());
    }

    fn release_strip(text: &str) -> Option<toml::Value> {
        let v: toml::Value = toml::from_str(text).ok()?;
        v.get("profile")?.get("release")?.get("strip").cloned()
    }

    #[test_id(tj1xqo1)]
    #[test]
    fn the_workspace_release_profile_keeps_function_names() {
        assert_eq!(
            release_strip(include_str!("../../Cargo.toml")),
            Some(toml::Value::String("debuginfo".into()))
        );
    }

    #[test_id(tc4xw0u)]
    #[test]
    fn the_profile_reader_reads_the_release_table_and_not_another() {
        let v = release_strip(
            "[profile.release]\nstrip = true\n[profile.dev]\nstrip = \"debuginfo\"\n",
        );
        assert_eq!(v, Some(toml::Value::Boolean(true)));
    }

    /// A minimal ELF64 LE image whose version-needs table asks `needs` (name, weak) of libc.
    pub(crate) fn verneed_image(needs: &[(&str, bool)]) -> Vec<u8> {
        let mut strtab = b"\0libc.so.6\0".to_vec();
        let mut table = vec![0u8; 16];
        table[0..2].copy_from_slice(&1u16.to_le_bytes());
        table[2..4].copy_from_slice(&(needs.len() as u16).to_le_bytes());
        table[4..8].copy_from_slice(&1u32.to_le_bytes());
        table[8..12].copy_from_slice(&16u32.to_le_bytes());
        for (name, weak) in needs {
            let mut aux = vec![0u8; 16];
            aux[4..6].copy_from_slice(&(u16::from(*weak) * 2).to_le_bytes());
            aux[8..12].copy_from_slice(&(strtab.len() as u32).to_le_bytes());
            aux[12..16].copy_from_slice(&16u32.to_le_bytes());
            table.extend(aux);
            strtab.extend_from_slice(name.as_bytes());
            strtab.push(0);
        }
        let taboff = 64u64;
        let stroff = taboff + table.len() as u64;
        let shoff = stroff + strtab.len() as u64;
        let mut b = vec![0u8; 64];
        b[..4].copy_from_slice(b"\x7fELF");
        b[4] = 2;
        b[5] = 1;
        b[0x28..0x30].copy_from_slice(&shoff.to_le_bytes());
        b[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        b[0x3c..0x3e].copy_from_slice(&3u16.to_le_bytes());
        b.extend(&table);
        b.extend(&strtab);
        let sec = |ty: u32, off: u64, size: u64, link: u32, info: u32| {
            let mut h = vec![0u8; 64];
            h[4..8].copy_from_slice(&ty.to_le_bytes());
            h[24..32].copy_from_slice(&off.to_le_bytes());
            h[32..40].copy_from_slice(&size.to_le_bytes());
            h[40..44].copy_from_slice(&link.to_le_bytes());
            h[44..48].copy_from_slice(&info.to_le_bytes());
            h
        };
        b.extend(sec(0, 0, 0, 0, 0));
        b.extend(sec(SHT_GNU_VERNEED, taboff, table.len() as u64, 2, 1));
        b.extend(sec(3, stroff, strtab.len() as u64, 0, 0));
        b
    }

    #[test_id(tufef3i)]
    #[test]
    fn the_version_needs_of_an_image_are_read_whether_weak_or_strong() {
        for weak in [true, false] {
            let img = verneed_image(&[("GLIBC_2.2.5", false), ("GLIBC_2.39", weak)]);
            assert_eq!(
                version_needs(&img).unwrap(),
                vec!["GLIBC_2.2.5", "GLIBC_2.39"],
                "weak {weak}"
            );
        }
        assert_eq!(version_needs(&elf_image(&[MAIN], false)), Ok(vec![]));
        let good = verneed_image(&[("GLIBC_2.39", true)]);
        assert!(version_needs(&good[..good.len() - 100]).is_err());
        let mut headless = good;
        headless[0x3c..0x3e].copy_from_slice(&0u16.to_le_bytes());
        assert!(version_needs(&headless).is_err());
    }
}
