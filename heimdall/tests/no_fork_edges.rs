//! No Spira→Spira subprocess edge survives in this crate's source except a site marked
//! `FORK-EDGE:` (on its line or the two above), each naming what it still needs.

#[macro_use]
extern crate spira_test_id;
use std::path::Path;

const BANNED: &[&str] = &[
    "spira-lc",
    "bd",
    "bdq",
    "bash",
    "systemctl",
    "systemd-run",
    "tsd-write",
    "mail",
    "queue",
    "pgrep",
];
/// Where a child's program is named: a spawn, or the resolution of a program a spawn runs.
const OPENERS: &[&str] = &[
    "Command::new(",
    "bounded(",
    "bounded_for(",
    "prog: ",
    "tool(",
    "name(",
];

/// The banned program a line starts, if any: a literal one directly, or one `timeout` runs
/// (its program is the first banned literal in the next three lines).
fn banned_on(lines: &[&str], i: usize) -> Option<&'static str> {
    let line = lines[i];
    if ["Command::new(", "bounded(", "bounded_for("]
        .iter()
        .any(|o| line.contains(o))
        && line.contains("lc_bin()")
    {
        return Some("spira-lc");
    }
    for opener in OPENERS {
        let Some(at) = line.find(opener) else {
            continue;
        };
        let rest = &line[at + opener.len()..];
        if let Some(b) = BANNED
            .iter()
            .find(|b| rest.starts_with(&format!("\"{b}\"")))
        {
            return Some(b);
        }
        if rest.starts_with("\"timeout\"") {
            let window = lines[i..lines.len().min(i + 4)].join("\n");
            if let Some(b) = BANNED
                .iter()
                .find(|b| window.contains(&format!(".arg(\"{b}\")")))
            {
                return Some(b);
            }
        }
    }
    None
}

fn unmarked(text: &str) -> Vec<(usize, &'static str)> {
    let joined = testkit::rejoined_calls(text);
    let lines: Vec<&str> = joined.lines().collect();
    (0..lines.len())
        .filter_map(|i| banned_on(&lines, i).map(|b| (i, b)))
        .filter(|(i, _)| {
            !lines[i.saturating_sub(2)..=*i]
                .iter()
                .any(|l| l.contains("FORK-EDGE:"))
        })
        .map(|(i, b)| (i + 1, b))
        .collect()
}

fn walk(dir: &Path, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            let text = std::fs::read_to_string(&p).unwrap();
            for (n, b) in unmarked(&text) {
                out.push(format!("{}:{n}: {b}", p.display()));
            }
        }
    }
}

#[test_id(t9uxbq3)]
#[test]
fn no_unmarked_spira_subprocess_edge_remains() {
    let mut found = Vec::new();
    walk(&testkit::manifest_dir().join("src"), &mut found);
    assert!(
        found.is_empty(),
        "unmarked fork edges:\n{}",
        found.join("\n")
    );
}

#[test_id(txhiwoj)]
#[test]
fn a_planted_site_is_caught_and_a_marked_one_is_not() {
    let planted = concat!("let o = Command::new(", "\"spira-lc\").arg(\"show\");\n");
    assert_eq!(unmarked(planted), vec![(1, "spira-lc")]);
    let wrapped = concat!(
        "Command::new(",
        "\"timeout\")\n    .arg(\"5\")\n    .arg(\"bdq\")\n"
    );
    assert_eq!(unmarked(wrapped), vec![(1, "bdq")]);
    let marked = concat!(
        "// FORK-EDGE: unserved verb hold\nlet o = Command::new(",
        "\"spira-lc\");\n"
    );
    assert!(unmarked(marked).is_empty());
    assert!(unmarked(concat!("Command::new(", "\"git\")")).is_empty());
    assert_eq!(
        unmarked(concat!(
            "let c = bounded(spira_store::lifecycle_row::",
            "lc_bin()?);"
        )),
        vec![(1, "spira-lc")]
    );
    assert_eq!(
        unmarked(concat!("mail: ", "tool(\"mail\")?,")),
        vec![(1, "mail")]
    );
}
