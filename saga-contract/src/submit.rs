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
    // In the order written, so a rebinding is known to the submits after it.
    let mut nodes = vec![tree.root_node()];
    let mut rebound = false;
    while let Some(node) = nodes.pop() {
        match node.kind() {
            "command" => {
                if submits_another(node, command, held, rebound) {
                    return true;
                }
            }
            // A command's own prefix binds only that command.
            "variable_assignment" if node.parent().is_some_and(|p| p.kind() != "command") => {
                rebound |= command
                    .get(node.byte_range())
                    .is_some_and(|w| rebinds(w, held));
            }
            _ => {}
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        nodes.extend(children.into_iter().rev());
    }
    false
}

/// Programs that run the command named after them.
const WRAPPERS: [&str; 7] = ["command", "env", "exec", "nice", "nohup", "time", "timeout"];

fn unquoted(word: &str) -> &str {
    word.trim_matches(['"', '\''])
}

/// An assignment that binds `work` to another item; an unexpanded value names none.
fn rebinds(word: &str, held: &str) -> bool {
    word.strip_prefix(BINDING)
        .map(unquoted)
        .is_some_and(|v| !v.contains('$') && !v.eq_ignore_ascii_case(held))
}

fn program(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

fn submits_another(node: Node, source: &str, held: &str, rebound: bool) -> bool {
    let mut cursor = node.walk();
    let words: Vec<&str> = node
        .named_children(&mut cursor)
        .filter_map(|c| source.get(c.byte_range()))
        .map(unquoted)
        .collect();
    let Some(at) = words
        .windows(2)
        .position(|w| program(w[0]) == "work" && w[1] == "submit")
    else {
        return false;
    };
    let run = words[..at]
        .iter()
        .find(|w| !w.contains('='))
        .is_none_or(|w| WRAPPERS.contains(&program(w)));
    if !run {
        return false;
    }
    let rebound = rebound || words[..at].iter().any(|w| rebinds(w, held));
    let args = &words[at + 2..];
    rebound
        || args.iter().enumerate().any(|(i, a)| {
            let by_design = i > 0 && OTHERS_BY_DESIGN.contains(&args[i - 1]);
            !by_design && is_item(a, held) && !a.eq_ignore_ascii_case(held)
        })
}

/// Shaped like an item of the same installation as `held`: `<prefix>-<alnum>[.<digits>]...`.
fn is_item(word: &str, held: &str) -> bool {
    let Some((prefix, _)) = held.split_once('-') else {
        return false;
    };
    let Some((head, tail)) = word.split_once('-') else {
        return false;
    };
    let mut parts = tail.split('.');
    let first = parts.next().unwrap_or("");
    head.eq_ignore_ascii_case(prefix)
        && !first.is_empty()
        && first.chars().all(|c| c.is_ascii_alphanumeric())
        && parts.all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}
