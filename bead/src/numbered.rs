//! The numbered parts of a question, read the same by the sheet that asks and the page that shows it.

/// The number a line or a run of text opens with: `3.`, `3)`, `(3)` or `3:`, then a space.
pub fn marker(s: &str) -> Option<(u32, usize)> {
    let open = s.len() - s.trim_start_matches(['(', '*']).len();
    let digits: String = s[open..].chars().take_while(char::is_ascii_digit).collect();
    let after = open + digits.len();
    let mut rest = s[after..].chars();
    if !matches!(rest.next(), Some('.' | ')' | ':')) {
        return None;
    }
    let tail = rest.as_str();
    let stars = tail.len() - tail.trim_start_matches('*').len();
    let end = after + 1 + stars;
    s[end..]
        .starts_with(char::is_whitespace)
        .then(|| digits.parse().ok().map(|n| (n, end)))
        .flatten()
}

/// The numbered parts of the question: lines numbered from 1 in the `## Question` section, or in
/// the whole text when it has none. One number alone is not a list.
pub fn parts(description: &str) -> Vec<(u32, String)> {
    let lines: Vec<&str> = description.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim() == "## Question")
        .map_or(0, |i| i + 1);
    let mut out: Vec<(u32, String)> = Vec::new();
    let mut open = false;
    for line in lines[start..].iter().map(|l| l.trim()) {
        if line.starts_with("## ") || line.starts_with("Default:") {
            break;
        }
        match marker(line) {
            Some((n, end)) if n as usize == out.len() + 1 => {
                out.push((n, line[end..].trim().to_string()));
                open = true;
            }
            _ if line.is_empty() => open = false,
            _ => {
                if let Some(last) = out.last_mut().filter(|_| open) {
                    last.1.push(' ');
                    last.1.push_str(line);
                }
            }
        }
    }
    if out.len() < 2 {
        out.clear();
    }
    out
}
