//! Source text made independent of line wrapping, for tests that search it. `forge` compiles this
//! file too, for its fork fence, so it uses `std` alone.

/// Comment lines, whitespace and trailing commas removed: a call reads the same however wrapped.
pub fn unwrapped_source(src: &str) -> String {
    let code: String = src
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(str::split_whitespace)
        .collect();
    code.replace(",)", ")").replace(",]", "]")
}

/// For a scanner that reads by line and reports line numbers: a line ending in `(`, `[` or `=`,
/// or followed by a method call or a closing bracket, takes the next one. Taken lines are left
/// empty, so every other line keeps its number. Nothing joins onto a comment.
pub fn rejoined_calls(src: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut head = 0;
    for line in src.lines() {
        let next = line.trim();
        let closes = next.starts_with([')', ']']);
        let joins = out.get(head).is_some_and(|h| {
            !h.contains("//")
                && !next.starts_with("//")
                && (h.ends_with(['(', '[', '=']) || next.starts_with('.') || closes)
        });
        if joins {
            if closes && out[head].ends_with(',') {
                out[head].pop();
            }
            if out[head].ends_with('=') {
                out[head].push(' ');
            }
            out[head].push_str(next);
            out.push(String::new());
        } else {
            head = out.len();
            out.push(line.trim_end().to_string());
        }
    }
    out.join("\n")
}
