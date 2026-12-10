//! The verdict key and the verdict cache entry (gate-lib.sh `gate_key_hash`, `cache_fresh`).

pub use spira_config::input_hash::sha256_hex;

/// Everything a verdict depends on. `tree` is the MERGED tree (DESIGN.md "The verdict key").
#[derive(Clone, Debug, Default)]
pub struct KeyInputs<'a> {
    pub repo: &'a str,
    pub tree: &'a str,
    pub files: &'a str,
    pub cmd: &'a str,
    pub harness_h: &'a str,
    pub bead: &'a str,
    pub ejected: &'a str,
    pub deny: &'a str,
    /// The identity of the operator's check policy in force; empty when the tree owns its gate.
    pub policy: &'a str,
}

/// `gate_key_hash` over the hashed inputs, byte-compatible with the bash.
pub fn gate_key(k: &KeyInputs) -> String {
    let files_h = sha256_hex(k.files.as_bytes());
    let cmd_h = sha256_hex(k.cmd.as_bytes());
    let deny_h = sha256_hex(k.deny.as_bytes());
    let policy = if k.policy.is_empty() {
        String::new()
    } else {
        format!(" policy={}", k.policy)
    };
    sha256_hex(
        format!(
            "{} {} {} {} {} bead={} ejected={} deny={}{policy}\n",
            k.repo, k.tree, files_h, cmd_h, k.harness_h, k.bead, k.ejected, deny_h
        )
        .as_bytes(),
    )
}

/// `cache_fresh`: Some((when, by)) when the entry's own `at=` is younger than `ttl`.
/// A non-numeric ttl or `at=` reads as stale — the cheap direction for a cache.
pub fn cache_fresh(entry: &str, ttl: &str, now: u64) -> Option<(String, String)> {
    let ttl: u64 = digits(ttl)?;
    let (mut when, mut by, mut at) = (None, None, None);
    for line in entry.lines() {
        let (k, v) = line.split_once('=').unwrap_or((line, ""));
        match k {
            "when" => when = Some(v.to_string()),
            "by" => by = Some(v.to_string()),
            "at" => at = Some(v.to_string()),
            _ => {}
        }
    }
    let at: u64 = digits(at.as_deref().unwrap_or(""))?;
    if now < at || now - at >= ttl {
        return None;
    }
    let or =
        |v: Option<String>, d: &str| v.filter(|s| !s.is_empty()).unwrap_or_else(|| d.to_string());
    Some((or(when, "an earlier time"), or(by, "unknown caller")))
}

/// The entry's last `suites=` value, `-` when absent or empty.
pub fn cached_suites(entry: &str) -> String {
    entry
        .lines()
        .filter_map(|l| l.strip_prefix("suites="))
        .next_back()
        .filter(|s| !s.is_empty())
        .unwrap_or("-")
        .to_string()
}

/// The policy identity an entry records; empty for an entry reached under the tree's own gate.
pub fn entry_policy(entry: &str) -> String {
    entry
        .lines()
        .filter_map(|l| l.strip_prefix("policy="))
        .next_back()
        .unwrap_or("")
        .to_string()
}

/// The file written on a PASS.
pub fn render_entry(
    when: &str,
    at: u64,
    by: &str,
    repo: &str,
    branch: &str,
    suites: &str,
) -> String {
    format!("when={when}\nat={at}\nby={by}\nrepo={repo}\nbranch={branch}\nsuites={suites}\n")
}

/// Only `[0-9]+` is a number here, as `case *[!0-9]*` had it.
pub fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> KeyInputs<'static> {
        KeyInputs {
            repo: "spira",
            tree: "t1",
            files: "a\nb",
            cmd: "bash x",
            harness_h: "h",
            bead: "sp-a",
            ejected: "",
            deny: "",
            policy: "",
        }
    }

    #[test_id(txdh0xj)]
    #[test]
    fn the_key_matches_the_bash_formula() {
        // printf '%s\n' "spira t1 $(printf a\\nb|sha256sum) $(printf 'bash x'|sha256sum) h bead=sp-a ejected=" | sha256sum
        let files_h = sha256_hex(b"a\nb");
        let cmd_h = sha256_hex(b"bash x");
        let want = sha256_hex(
            format!(
                "spira t1 {files_h} {cmd_h} h bead=sp-a ejected= deny={}\n",
                sha256_hex(b"")
            )
            .as_bytes(),
        );
        assert_eq!(gate_key(&base()), want);
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test_id(tbcfafm)]
    #[test]
    fn every_input_moves_the_key() {
        let k0 = gate_key(&base());
        let vary: Vec<KeyInputs> = vec![
            KeyInputs {
                repo: "other",
                ..base()
            },
            KeyInputs {
                tree: "t2",
                ..base()
            },
            KeyInputs {
                files: "a",
                ..base()
            },
            KeyInputs {
                cmd: "bash y",
                ..base()
            },
            KeyInputs {
                harness_h: "h2",
                ..base()
            },
            KeyInputs {
                deny: "disabled\tp a::b\t-\t-\n",
                ..base()
            },
            KeyInputs {
                policy: "abc",
                ..base()
            },
            KeyInputs {
                bead: "sp-b",
                ..base()
            },
            KeyInputs {
                ejected: "test-x.sh",
                ..base()
            },
        ];
        for v in vary {
            assert_ne!(gate_key(&v), k0, "{v:?}");
        }
    }

    #[test_id(to60ji8)]
    #[test]
    fn a_fresh_entry_names_when_and_by() {
        let e = render_entry(
            "2026-09-29T00:00:00Z",
            1000,
            "dwarf",
            "spira",
            "spira/sp-a",
            "test-a.sh",
        );
        assert_eq!(
            cache_fresh(&e, "60", 1030),
            Some(("2026-09-29T00:00:00Z".into(), "dwarf".into()))
        );
    }

    #[test_id(t1106q2)]
    #[test]
    fn an_old_or_unreadable_entry_is_stale() {
        let e = render_entry("w", 1000, "b", "r", "br", "-");
        assert_eq!(cache_fresh(&e, "60", 1060), None, "age == ttl is stale");
        assert_eq!(cache_fresh(&e, "0", 1000), None, "ttl 0 caches nothing");
        assert_eq!(cache_fresh(&e, "6x", 1001), None, "non-numeric ttl");
        assert_eq!(cache_fresh(&e, "60", 999), None, "an entry from the future");
        assert_eq!(cache_fresh("when=w\nat=soon\n", "60", 1), None);
        assert_eq!(cache_fresh("when=w\n", "60", 1), None);
    }

    #[test_id(t4wl4zf)]
    #[test]
    fn the_same_entry_is_reused_under_a_longer_ttl() {
        let e = render_entry("w", 1000, "b", "r", "br", "-");
        assert_eq!(cache_fresh(&e, "60", 1100), None);
        assert!(cache_fresh(&e, "3660", 1100).is_some());
    }

    #[test_id(th02rmd)]
    #[test]
    fn a_hostile_when_is_only_text() {
        let e = "when=$(touch /tmp/pwned)\nat=10\nby=\n";
        assert_eq!(
            cache_fresh(e, "60", 20),
            Some(("$(touch /tmp/pwned)".into(), "unknown caller".into()))
        );
    }

    #[test_id(t97eyby)]
    #[test]
    fn cached_suites_reads_the_last_line() {
        assert_eq!(cached_suites("suites=a\nsuites=b,c\n"), "b,c");
        assert_eq!(cached_suites("suites=\n"), "-");
        assert_eq!(cached_suites("when=x\n"), "-");
    }
}
