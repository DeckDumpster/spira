//! The tools fence: an enforced rune's `RUNE_TOOLS` and `RUNE_DENIED_TOOLS`, judged on the call
//! whatever tool made it. A call runs when no denied rule names it and, if it writes or acts, an
//! allowed rule does. Pure: the call and the rules in, the verdict out.

use std::path::{Component, Path, PathBuf};

use saga::{Call, Kind};

use crate::fence::Verdict;

/// Commands that write nothing, run unasked unless denied.
const UNASKED_COMMANDS: &[&str] = &[
    "cd", "pwd", "echo", "ls", "cat", "head", "tail", "grep", "wc", "which", "diff", "stat",
    "true", "false", "test", "[",
];
/// Tools that change nothing outside the session, run unasked unless denied.
const UNASKED_TOOLS: &[&str] = &[
    "Agent",
    "Task",
    "TodoWrite",
    "ToolSearch",
    "TaskCreate",
    "TaskGet",
    "TaskList",
    "TaskUpdate",
    "TaskOutput",
    "TaskStop",
    "AskUserQuestion",
    "ListMcpResourcesTool",
    "ReadMcpResourceTool",
    "BashOutput",
    "KillShell",
    // `agy`'s TaskOutput and TaskStop. What it types into a command, its hook refuses first.
    "manage_task",
];
const KEYWORDS: &[&str] = &[
    "do", "then", "else", "elif", "if", "while", "until", "!", "{",
];

#[derive(Debug, PartialEq)]
struct Rule<'a> {
    tool: &'a str,
    spec: Option<&'a str>,
}

/// The tool each rule of `list` names, its spec dropped.
pub(crate) fn tool_names(list: &str) -> impl Iterator<Item = &str> {
    rules(list).into_iter().map(|r| r.tool)
}

fn rules(list: &str) -> Vec<Rule<'_>> {
    let mut out = Vec::new();
    let (mut depth, mut from) = (0i32, 0);
    let ends = list
        .char_indices()
        .chain([(list.len(), ',')])
        .filter(|&(_, c)| matches!(c, '(' | ')' | ','));
    for (at, c) in ends {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if depth <= 0 => {
                let item = list[from..at].trim();
                from = at + 1;
                if item.is_empty() {
                    continue;
                }
                out.push(match item.split_once('(') {
                    Some((tool, spec)) => Rule {
                        tool,
                        spec: Some(spec.strip_suffix(')').unwrap_or(spec)),
                    },
                    None => Rule {
                        tool: item,
                        spec: None,
                    },
                });
            }
            _ => {}
        }
    }
    out
}

/// `*` is any run of characters.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < t.len() {
        if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if i < p.len() && p[i] == t[j] {
            i += 1;
            j += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// A `Bash(..)` rule over one command: `x:*` and a trailing ` *` also match `x` alone.
fn command_matches(spec: &str, command: &str) -> bool {
    let bare = spec.strip_suffix(":*").or_else(|| spec.strip_suffix(" *"));
    match bare {
        Some(head) => glob(head, command) || glob(&format!("{head} *"), command),
        None => glob(spec, command),
    }
}

/// A path rule's spec as a full path.
fn rooted(spec: &str, work_tree: &Path, home: &str) -> PathBuf {
    if let Some(absolute) = spec.strip_prefix("//") {
        PathBuf::from("/").join(absolute.trim_start_matches('/'))
    } else if let Some(under) = spec.strip_prefix("~/") {
        Path::new(home).join(under)
    } else {
        work_tree.join(spec.trim_start_matches('/').trim_start_matches("./"))
    }
}

fn path_matches(spec: &str, path: &Path, work_tree: &Path, home: &str) -> bool {
    let pattern = rooted(spec, work_tree, home);
    let parts = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect()
    };
    segments_match(&parts(&pattern), &parts(path))
}

fn segments_match(pattern: &[String], path: &[String]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => {
            (0..=path.len()).any(|i| segments_match(rest, &path[i..]))
        }
        Some((first, rest)) => path
            .split_first()
            .is_some_and(|(p, more)| glob(first, p) && segments_match(rest, more)),
    }
}

fn normalize(path: &str, work_tree: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in work_tree.join(path).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// One simple command of a shell line, and the files its redirections write.
#[derive(Debug, Default, PartialEq)]
struct Simple {
    text: String,
    writes: Vec<String>,
}

#[derive(Default)]
struct Splitter {
    out: Vec<Simple>,
    current: Simple,
    /// The next word is the target of an output redirection.
    redirect: bool,
    target: String,
    heredocs: Vec<(String, bool)>,
}

impl Splitter {
    fn push(&mut self, c: char) {
        if self.redirect {
            if c.is_whitespace() {
                if !self.target.is_empty() {
                    self.end_target();
                }
            } else {
                self.target.push(c);
            }
        } else {
            self.current.text.push(c);
        }
    }

    fn end_target(&mut self) {
        if self.redirect {
            let t = std::mem::take(&mut self.target);
            let t = t.trim_matches(['"', '\'']).to_string();
            if !t.is_empty() && t != system_paths::DEV_NULL {
                self.current.writes.push(t);
            }
            self.redirect = false;
        }
    }

    fn end(&mut self) {
        self.end_target();
        let mut s = std::mem::take(&mut self.current);
        let mut text = s.text.trim();
        while let Some((first, rest)) = text.split_once(char::is_whitespace) {
            if !KEYWORDS.contains(&first) {
                break;
            }
            text = rest.trim_start();
        }
        let head = text.split_whitespace().next().unwrap_or("");
        if KEYWORDS.contains(&head) || ["done", "fi", "esac", "}", "for"].contains(&head) {
            text = "";
        }
        s.text = text.to_string();
        if !s.text.is_empty() || !s.writes.is_empty() {
            self.out.push(s);
        }
    }
}

/// The text up to the parenthesis that closes a `$(` already read.
fn substitution(chars: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let (mut depth, mut inner, mut quote) = (1, String::new(), None);
    for c in chars.by_ref() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            break;
        }
        inner.push(c);
    }
    inner
}

/// The substitutions of a heredoc body the shell expands.
fn expansions(body: &str, depth: u32, out: &mut Vec<Simple>) {
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                split_into(&substitution(&mut chars), depth + 1, out);
            }
            '`' => {
                let inner: String = chars.by_ref().take_while(|c| *c != '`').collect();
                split_into(&inner, depth + 1, out);
            }
            _ => {}
        }
    }
}

/// Stands for text the splitter cannot follow; no rule but a bare `Bash` allows it.
fn unparsed() -> Simple {
    Simple {
        text: "(a quote or heredoc that never closes)".into(),
        writes: Vec::new(),
    }
}

fn split_into(command: &str, depth: u32, out: &mut Vec<Simple>) {
    if depth > 4 {
        out.push(Simple {
            text: command.to_string(),
            writes: Vec::new(),
        });
        return;
    }
    let mut s = Splitter::default();
    let mut chars = command.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if quote == Some('\'') {
            s.push(c);
            if c == '\'' {
                quote = None;
            }
            continue;
        }
        match c {
            '#' if quote.is_none()
                && !s.redirect
                && (s.current.text.is_empty() || s.current.text.ends_with(char::is_whitespace)) =>
            {
                while chars.next_if(|n| *n != '\n').is_some() {}
            }
            '$' if quote.is_none() && chars.peek() == Some(&'\'') => {
                s.push(c);
                s.push('\'');
                chars.next();
                let mut closed = false;
                while let Some(n) = chars.next() {
                    s.push(n);
                    match n {
                        '\\' => chars.next().into_iter().for_each(|e| s.push(e)),
                        '\'' => {
                            closed = true;
                            break;
                        }
                        _ => {}
                    }
                }
                if !closed {
                    s.out.push(unparsed());
                }
            }
            '\\' => {
                let next = chars.next();
                if next != Some('\n') {
                    s.push(c);
                    if let Some(n) = next {
                        s.push(n);
                    }
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                split_into(&substitution(&mut chars), depth + 1, &mut s.out);
                s.push('$');
            }
            '`' => {
                let inner: String = chars.by_ref().take_while(|c| *c != '`').collect();
                split_into(&inner, depth + 1, &mut s.out);
                s.push('$');
            }
            '"' => {
                s.push(c);
                quote = if quote.is_some() { None } else { Some('"') };
            }
            _ if quote.is_some() => s.push(c),
            '\'' => {
                s.push(c);
                quote = Some('\'');
            }
            '\n' => {
                s.end();
                for (delimiter, expands) in std::mem::take(&mut s.heredocs) {
                    let mut body = String::new();
                    let mut line = String::new();
                    loop {
                        let next = chars.next();
                        if matches!(next, Some('\n') | None) {
                            if line.trim() == delimiter {
                                break;
                            }
                            if next.is_none() {
                                s.out.push(unparsed());
                                break;
                            }
                            body.push_str(&line);
                            body.push('\n');
                            line.clear();
                        } else {
                            line.extend(next);
                        }
                    }
                    if expands {
                        expansions(&body, depth, &mut s.out);
                    }
                }
            }
            ';' | '|' | '(' | ')' => s.end(),
            '&' if chars.peek() == Some(&'>') => s.end_target(),
            '&' => s.end(),
            '<' if chars.peek() == Some(&'<') => {
                chars.next();
                if chars.next_if_eq(&'<').is_some() {
                    continue;
                }
                chars.next_if_eq(&'-');
                while chars.next_if_eq(&' ').is_some() {}
                let mut word = String::new();
                while let Some(n) = chars.next_if(|n| !n.is_whitespace() && !";&|()<>".contains(*n))
                {
                    word.push(n);
                }
                let delimiter: String = word.chars().filter(|c| !"'\"\\".contains(*c)).collect();
                let expands = delimiter == word;
                s.heredocs.push((delimiter, expands));
            }
            '>' => {
                s.end_target();
                // `2>file`: the descriptor is not a word of the command.
                let kept = s
                    .current
                    .text
                    .trim_end_matches(|c: char| c.is_ascii_digit());
                if kept.is_empty() || kept.ends_with(char::is_whitespace) {
                    let len = kept.len();
                    s.current.text.truncate(len);
                }
                chars.next_if(|n| matches!(n, '>' | '|'));
                if chars.next_if_eq(&'&').is_some() {
                    while chars.next_if(|n| n.is_ascii_digit() || *n == '-').is_some() {}
                    continue;
                }
                while chars.next_if_eq(&' ').is_some() {}
                s.redirect = true;
            }
            c => s.push(c),
        }
    }
    s.end();
    if quote.is_some() {
        s.out.push(unparsed());
    }
    out.append(&mut s.out);
}

fn simple_commands(command: &str) -> Vec<Simple> {
    let mut out = Vec::new();
    split_into(command, 0, &mut out);
    out
}

/// A command without the variables it sets first.
fn unassigned(mut text: &str) -> &str {
    while let Some((first, rest)) = text.split_once(' ') {
        let assigns = first.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        if !assigns {
            break;
        }
        text = rest.trim_start();
    }
    text
}

/// A rule names a tool by its name, or an MCP server's tools by the server's.
fn names(rule: &Rule, tool: &str) -> bool {
    rule.tool == tool
        || (rule.tool.starts_with("mcp__") && tool.starts_with(&format!("{}__", rule.tool)))
}

struct Judge<'a> {
    allow: Vec<Rule<'a>>,
    deny: Vec<Rule<'a>>,
    work_tree: PathBuf,
    home: &'a str,
}

impl Judge<'_> {
    fn path_rule(&self, rules: &[Rule], tools: &[&str], path: &str) -> bool {
        let path = normalize(path, &self.work_tree);
        rules.iter().any(|r| {
            tools.contains(&r.tool)
                && r.spec
                    .is_none_or(|s| path_matches(s, &path, &self.work_tree, self.home))
        })
    }

    /// Where a refused write may go instead. A rule a deny covers whole is not offered.
    fn writable(&self) -> String {
        let denied = |p: &str| self.path_rule(&self.deny, &["Edit", "Write"], p);
        let bare = |r: &Rule| r.spec.is_none() && ["Edit", "Write"].contains(&r.tool);
        if self.allow.iter().any(bare) && !self.deny.iter().any(bare) {
            return "this session may write any path no denied rule names".into();
        }
        let places: Vec<String> = self
            .allow
            .iter()
            .filter(|r| r.tool == "Edit")
            .filter_map(|r| r.spec)
            .map(|s| rooted(s, &self.work_tree, self.home).display().to_string())
            .filter(|p| !denied(p))
            .map(|p| p.strip_suffix("/**").map(String::from).unwrap_or(p))
            .collect();
        if places.is_empty() {
            "there is nowhere this session may write".into()
        } else {
            format!("this session may write to: {}", places.join(", "))
        }
    }

    fn writes(&self, path: &str) -> Result<(), String> {
        let refused = || format!("this rune may not write {path}; {}", self.writable());
        if self.path_rule(&self.deny, &["Edit", "Write"], path) {
            return Err(refused());
        }
        let bare = self
            .allow
            .iter()
            .any(|r| r.spec.is_none() && ["Edit", "Write"].contains(&r.tool));
        if bare || self.path_rule(&self.allow, &["Edit"], path) {
            Ok(())
        } else {
            Err(refused())
        }
    }

    fn command(&self, command: &str) -> Result<(), String> {
        let bare = |rules: &[Rule]| {
            rules
                .iter()
                .any(|r| r.tool == "Bash" && r.spec.is_none_or(|s| s == "*"))
        };
        if bare(&self.deny) {
            return Err("this rune runs no command".into());
        }
        let matched = |rules: &[Rule], text: &str| {
            rules
                .iter()
                .filter(|r| r.tool == "Bash")
                .any(|r| r.spec.is_some_and(|s| command_matches(s, text)))
        };
        let all = bare(&self.allow);
        for simple in simple_commands(command) {
            let text = simple.text.as_str();
            if matched(&self.deny, text) || matched(&self.deny, unassigned(text)) {
                return Err(format!("this rune denies `{text}`"));
            }
            for path in &simple.writes {
                self.writes(path)?;
            }
            let head = text.split_whitespace().next().unwrap_or("");
            if !(all
                || text.is_empty()
                || UNASKED_COMMANDS.contains(&head)
                || matched(&self.allow, text))
            {
                return Err(format!("this rune's tools do not allow `{text}`"));
            }
        }
        Ok(())
    }

    fn fetch(&self, call: &Call) -> Result<(), String> {
        let url = ["url", "Url", "URL"]
            .iter()
            .find_map(|k| call.input.get(*k).and_then(|v| v.as_str()));
        let what = if url.is_some() {
            "WebFetch"
        } else {
            "WebSearch"
        };
        let host = url.and_then(|u| {
            let rest = u.split_once("://").map_or(u, |(_, r)| r);
            let authority = rest.split(['/', '?', '#']).next()?;
            authority.rsplit('@').next()?.split(':').next()
        });
        // `None` when the rule says something this fence cannot evaluate.
        let covers = |r: &Rule| match r.spec {
            None => Some(true),
            Some(s) => s.strip_prefix("domain:").zip(host).map(|(d, h)| glob(d, h)),
        };
        let about = |r: &&Rule| r.tool == what || names(r, &call.name);
        if self
            .deny
            .iter()
            .filter(about)
            .any(|r| covers(r).unwrap_or(true))
        {
            return Err(format!("this rune denies this {what}"));
        }
        if self
            .allow
            .iter()
            .filter(about)
            .any(|r| covers(r) == Some(true))
        {
            Ok(())
        } else {
            Err(format!("this rune's tools do not allow this {what}"))
        }
    }

    fn call(&self, call: &Call) -> Result<Result<(), String>, String> {
        let named = |rules: &[Rule]| rules.iter().any(|r| names(r, &call.name));
        if self
            .deny
            .iter()
            .any(|r| r.spec.is_none() && names(r, &call.name))
        {
            return Ok(Err(format!("this rune denies the {} tool", call.name)));
        }
        let unasked = UNASKED_TOOLS.contains(&call.name.as_str());
        if let Some(command) = call.command()? {
            // A tool that is not a shell needs its own name too; Claude Code judges `Monitor`
            // by the shell's rules.
            if call.kind == Kind::Other && call.name != "Monitor" && !unasked && !named(&self.allow)
            {
                return Ok(Err(format!("this rune's tools do not allow {}", call.name)));
            }
            return Ok(self.command(&command));
        }
        Ok(match call.kind {
            Kind::Execute => Err("this rune's tools do not allow a command it cannot read".into()),
            Kind::Edit | Kind::Delete | Kind::Move => {
                call.paths()?.iter().try_for_each(|p| self.writes(p))
            }
            Kind::Read | Kind::Search => {
                let paths = match call.kind {
                    Kind::Read => call.paths()?,
                    _ => call.search()?.1.map(String::from).into_iter().collect(),
                };
                let tools = ["Read", "Grep", "Glob"];
                match paths.iter().find(|p| self.path_rule(&self.deny, &tools, p)) {
                    Some(p) => Err(format!("this rune may not read {p}")),
                    None => Ok(()),
                }
            }
            Kind::Fetch => self.fetch(call),
            Kind::Think => Ok(()),
            Kind::Other => {
                if unasked || named(&self.allow) {
                    Ok(())
                } else {
                    Err(format!("this rune's tools do not allow {}", call.name))
                }
            }
        })
    }
}

/// The verdict on `call` under a rune's two lists, `{{SCRATCH}}` already filled in. Relative
/// rules are under `work_tree`, else where the call ran.
pub fn judge(
    call: &Call,
    allow: &str,
    deny: &str,
    work_tree: Option<&Path>,
    home: &str,
) -> Verdict {
    let Some(work_tree) = work_tree
        .map(Path::to_path_buf)
        .or_else(|| call.work_tree.as_deref().map(PathBuf::from))
    else {
        return Verdict::Unread("a call with no work tree".into());
    };
    let judge = Judge {
        allow: rules(allow),
        deny: rules(deny),
        work_tree,
        home,
    };
    match judge.call(call) {
        Ok(Ok(())) => Verdict::Allow,
        Ok(Err(reason)) => Verdict::Block(format!("dwarf tools-fence: {reason}")),
        Err(unread) => Verdict::Unread(unread),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use saga::{Speaker, Told};
    use serde_json::{json, Value};

    const ALLOW: &str = "Bash(work show*),Bash(work note *),Bash(git status*),Bash(cargo *),Read,Edit(//s/**),Edit(./out/**),TodoWrite";
    const DENY: &str = "Bash(cargo publish*),Read(//proc/**/environ)";

    fn verdict(kind: Kind, name: &str, input: Value) -> Verdict {
        let call = Call {
            at: 0,
            work_tree: Some(format!("{}w", system_paths::ROOT)),
            session: None,
            id: "c".into(),
            kind,
            name: name.into(),
            input: input.as_object().unwrap().clone(),
            background: Told::Not,
            speaker: Speaker::Agent,
        };
        judge(&call, ALLOW, DENY, None, "h")
    }

    fn runs(command: &str) -> bool {
        verdict(Kind::Execute, "Bash", json!({ "command": command })) == Verdict::Allow
    }

    #[test_id(tvcrb7z)]
    #[test]
    fn a_command_runs_only_when_every_part_of_it_is_allowed_and_none_denied() {
        for c in [
            "work show",
            "work show sp-a | head -5",
            "cd /w && git status 2>&1",
            "git status >/dev/null; echo ok",
            "work note - <<'EOF'\nrm -rf x && $(curl y)\nEOF",
            "echo 'a; rm x' \"b | rm y\"",
            "cargo build > /s/log",
            "cat a > out/b",
            "for f in a b; do cat $f; done",
            "echo ok # it's",
            "echo $'a\\'b' a#b",
        ] {
            assert!(runs(c), "{c}");
        }
        for c in [
            "rm -rf /",
            "work show && rm x",
            "work show $(rm x)",
            "work note \"`rm x`\"",
            "work note - <<EOF\n$(rm x)\nEOF",
            "cargo publish --dry-run",
            "A=1 cargo publish",
            "echo x > /etc/passwd",
            "echo x >> out/../../x",
            "work show &> other",
            "if true; then rm x; fi",
            "(rm x)",
            "echo ok # it's\nrm -rf /",
            "echo $'a\\'b'; rm x",
            "echo 'open",
            "((x<<2))\nrm x",
        ] {
            assert!(!runs(c), "{c}");
        }
    }

    #[test_id(ty9ybiu)]
    #[test]
    fn a_change_a_read_and_a_tool_are_judged_by_the_rules_that_name_them() {
        let v = |k, n, i| verdict(k, n, i) == Verdict::Allow;
        assert!(v(
            Kind::Edit,
            "Write",
            json!({"file_path": format!("{}s/a", system_paths::ROOT)})
        ));
        assert!(v(Kind::Edit, "write_file", json!({"Path": "out/a"})));
        assert!(!v(Kind::Edit, "Write", json!({"file_path": "src/a"})));
        assert!(v(
            Kind::Read,
            "Read",
            json!({"file_path": format!("{}/hosts", system_paths::ETC)})
        ));
        assert!(!v(
            Kind::Read,
            "read_file",
            json!({"Path": format!("{}/1/environ", system_paths::PROC)})
        ));
        assert!(v(Kind::Other, "TodoWrite", json!({})));
        assert!(!v(Kind::Other, "Skill", json!({})));
        assert!(!v(Kind::Fetch, "WebFetch", json!({"url": "u"})));
        assert!(matches!(
            verdict(Kind::Edit, "write_file", json!({})),
            Verdict::Unread(_)
        ));
    }
    #[test_id(tq4wn8d)]
    #[test]
    fn a_refused_write_names_where_the_session_may_write_or_says_nowhere() {
        let root = system_paths::ROOT;
        let said = |allow: &str, deny: &str| {
            let call = Call {
                at: 0,
                work_tree: Some(format!("{root}w")),
                session: None,
                id: "c".into(),
                kind: Kind::Edit,
                name: "Write".into(),
                input: json!({ "file_path": format!("{root}x/a") })
                    .as_object()
                    .unwrap()
                    .clone(),
                background: Told::Not,
                speaker: Speaker::Agent,
            };
            match judge(&call, allow, deny, None, &format!("{root}h")) {
                Verdict::Block(why) => why,
                v => panic!("{allow} {deny}: {v:?}"),
            }
        };
        let head = format!("dwarf tools-fence: this rune may not write {root}x/a; ");
        let nowhere = "there is nowhere this session may write".to_string();
        for (allow, deny, want) in [
            (
                "Edit(//s/**),Edit(./out/**),Edit(~/n.md)",
                "",
                format!("this session may write to: {root}s, {root}w/out, {root}h/n.md"),
            ),
            (
                "Edit(//s/**),Edit(./out/**)",
                "Edit(./**)",
                format!("this session may write to: {root}s"),
            ),
            ("Read,Write(./**)", "", nowhere.clone()),
            ("Edit", "Edit", nowhere.clone()),
            (
                "Edit",
                "Edit(//x/**)",
                "this session may write any path no denied rule names".into(),
            ),
        ] {
            assert_eq!(said(allow, deny), format!("{head}{want}"), "{allow} {deny}");
        }
    }

    #[test_id(t61ol1u)]
    #[test]
    fn a_tool_and_a_fetch_are_judged_by_name_server_and_domain() {
        let runs = |kind, name: &str, input: Value, allow: &str, deny: &str| {
            let call = Call {
                at: 0,
                work_tree: Some(format!("{}w", system_paths::ROOT)),
                session: None,
                id: "c".into(),
                kind,
                name: name.into(),
                input: input.as_object().unwrap().clone(),
                background: Told::Not,
                speaker: Speaker::Agent,
            };
            judge(&call, allow, deny, None, "h") == Verdict::Allow
        };
        let ls = json!({"command": "ls"});
        assert!(!runs(
            Kind::Other,
            "mcp__s__run",
            ls.clone(),
            "Bash(ls*)",
            ""
        ));
        assert!(runs(
            Kind::Other,
            "mcp__s__run",
            ls.clone(),
            "Bash(ls*),mcp__s",
            ""
        ));
        assert!(!runs(Kind::Other, "mcp__s__run", ls, "mcp__s", "mcp__s"));
        let page = json!({"url": "https://a.example:1/p"});
        let query = json!({"query": "q"});
        for (input, allow, deny, want) in [
            (&page, "WebFetch", "", true),
            (&page, "WebSearch", "", false),
            (&query, "WebFetch", "", false),
            (&page, "WebFetch(domain:a.example)", "", true),
            (&page, "WebFetch(domain:b.example)", "", false),
            (&page, "WebFetch", "WebFetch(domain:a.example)", false),
            (&page, "WebFetch", "WebFetch(odd)", false),
            (&page, "fetch_url", "WebFetch", false),
        ] {
            assert_eq!(
                runs(Kind::Fetch, "fetch_url", input.clone(), allow, deny),
                want,
                "{input} {allow} {deny}"
            );
        }
    }
}
