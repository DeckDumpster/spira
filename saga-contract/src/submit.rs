//! Whether a shell command runs `work submit` naming an item other than the one held. `work`
//! acts on the bound item, so another is named only by an argument or by rebinding.

use tree_sitter::{Node, Parser};

const BINDING: &str = "SPIRA_WORK_BEAD_ID=";
/// Flags of `work submit` whose value is another item by design.
const OTHERS_BY_DESIGN: [&str; 3] = ["--follow-on", "--escalation", "--unit-red-on-base"];

pub fn names_another(command: &str, held: &str) -> bool {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_bash::language())
        .expect("the bash grammar this crate is built with loads");
    let Some(tree) = parser.parse(command, None) else {
        return false;
    };
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        if node.kind() == "command" && submits_another(node, command, held) {
            return true;
        }
        let mut cursor = node.walk();
        nodes.extend(node.named_children(&mut cursor));
    }
    false
}

fn submits_another(node: Node, source: &str, held: &str) -> bool {
    let mut cursor = node.walk();
    let words: Vec<&str> = node
        .named_children(&mut cursor)
        .filter_map(|c| source.get(c.byte_range()))
        .map(|w| w.trim_matches(['"', '\'']))
        .collect();
    let Some(at) = words
        .windows(2)
        .position(|w| w[0].rsplit('/').next() == Some("work") && w[1] == "submit")
    else {
        return false;
    };
    let rebound = words[..at]
        .iter()
        .filter_map(|w| w.strip_prefix(BINDING))
        .any(|v| !v.trim_matches(['"', '\'']).eq_ignore_ascii_case(held));
    let args = &words[at + 2..];
    rebound
        || args.iter().enumerate().any(|(i, a)| {
            let by_design = i > 0 && OTHERS_BY_DESIGN.contains(&args[i - 1]);
            !by_design && is_item(a, held) && !a.eq_ignore_ascii_case(held)
        })
}

/// Shaped like an item of the same installation as `held`.
fn is_item(word: &str, held: &str) -> bool {
    let Some((prefix, _)) = held.split_once('-') else {
        return false;
    };
    word.split_once('-').is_some_and(|(p, rest)| {
        p.eq_ignore_ascii_case(prefix)
            && !rest.is_empty()
            && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
    })
}
